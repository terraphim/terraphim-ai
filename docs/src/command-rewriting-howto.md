# How-To: Learning-Driven Command Rewriting

This guide shows how to use terraphim-agent to rewrite shell commands before
execution -- for example `npm install` -> `bun add` or `pip install` -> `uv
add` -- by plugging a knowledge-graph-backed thesaurus into your AI coding
agent's tool-execution hook.

The mechanism composes three pieces that already exist in terraphim-agent:

1. A Logseq-style knowledge graph of command synonyms under
   `~/.config/terraphim/docs/src/kg/` (or any role-configured path).
2. `terraphim-agent replace` -- Aho-Corasick replacement that rewrites text
   using a role's compiled thesaurus.
3. A plugin hook in your AI agent (OpenCode, Claude Code, etc.) that
   intercepts every Bash tool call, pipes the command through `replace`,
   and writes the result back into the tool's args.

## Prerequisites

- `terraphim-agent` on `PATH` (any recent release; 1.16.33 or later).
- A role whose KG directory you control. The default ships with a
  `Terraphim Engineer` role pointing at `~/.config/terraphim/docs/src/kg/`.
- An AI agent that exposes a `tool.execute.before` style plugin API
  (OpenCode has one; Claude Code exposes equivalent hooks via shell scripts).

## 1. Curate the knowledge graph

Each concept is one markdown file. The filename stem becomes the concept key;
the H1 heading provides the display name used as the replacement; the
`synonyms::` line lists terms that should be rewritten to it.

Example `~/.config/terraphim/docs/src/kg/bun add.md` -- a file **you create
or replace yourself**, not one that ships in this repo:

```markdown
# bun add

Install dependencies using Bun package manager.

synonyms:: npm install, yarn install, pnpm install, npm i, yarn add, pnpm add
```

Because the heading is the replacement text, that file rewrites `npm install
x` to `bun add x` -- check the heading you actually wrote.

> **This example REPLACES a shipped seed file; it does not sit next to it.**
> The shipped `bun install.md` already claims `npm install, yarn install,
> pnpm install`. To get the `bun add` mapping, **replace** the shipped
> `bun install.md` with your own `bun add.md` -- one file per synonym set,
> never two. Keeping both makes the match **undefined** (see below).

Conventions that matter in practice:

- **Filename uses spaces, not underscores** for multi-word concepts; the matcher compares against the filename stem (`bun install`).
- **Multi-word synonyms are supported.** `python -m pip install` is matched as a whole phrase; LeftmostLongest makes the longer phrase win when a shorter one would also match.
- **Do not overlap synonyms across files.** The thesaurus keeps one entry per synonym and the last file processed wins; ripgrep file order is not stable between rebuilds, so the winner can change. Keep single-token synonyms in the short file (`pip` -> `uv`) and multi-token phrases in the specific file (`pip install` -> `uv add`).
- **Keep domain vocabulary separate from command vocabulary**: use a dedicated role with its own KG path.

### Seed files shipped in this repo

These are the package-manager seed files committed under `docs/src/kg/`. File
name, heading, and synonyms are exactly as committed:

| File (as shipped)  | Heading       | Synonyms as shipped                                     |
| ------------------ | ------------- | ------------------------------------------------------- |
| `bun.md`           | `bun`         | pnpm, npm, yarn                                         |
| `bun install.md`   | `bun install` | pnpm install, npm install, yarn install                 |
| `uv.md`            | `uv`          | pip, pip3, pipx, pyenv, python -m pip, pip install, pip3 install |
| `uv_add.md`        | `uv add`      | pip install, pip3 install, pip add, pipx install, uv add |

- **Filename and heading differ.** `uv_add.md` uses an underscore, is titled `uv add`; `bun install.md` uses a space, is titled `bun install`. The **heading** is the replacement text.
- **The shipped set omits `npm i`, `yarn add`, `pnpm add`, `npx`, `pnpx`** (they appear only in the example above, which you create yourself) -- **and it contains a synonym collision:** `uv.md` and `uv_add.md` both list `pip install` (and `pip3 install`), so `pip install` may rewrite to `uv` or to `uv add` depending on the rebuild. Fix it first, e.g. drop `pip install, pip3 install` from `uv.md`; the duplicate explicit-synonym check in §8.2 lists them first.

## 2. Verify with the CLI

```bash
printf "npm install express" \
  | terraphim-agent replace --role "Terraphim Engineer" --fail-open --json
```

Expected output -- **with the shipped seed files, unmodified**:

```json
{"result":"bun install express","original":"npm install express","replacements":1,"changed":true}
```

The shipped `bun install.md` is titled `bun install`, so `npm install` maps to `bun install`. You get `bun add` only if you **replace** that file with your own `bun add.md` (§1), which changes the expected result to `{"result":"bun add express", ...}`.

Flags worth knowing:

- `--fail-open` -- on any error, emits the input unchanged. Mandatory in hooks so a misconfigured terraphim-agent never wedges the agent.
- `--json` -- structured output with `result`, `changed`, `replacements`; use it when the hook branches on whether anything changed.
- `--format plain|markdown|wiki|html` -- how the replacement is wrapped. Hooks want `plain`.

## 3. Cache invalidation after KG edits

Terraphim caches compiled thesauri in its persistent store (a redb file from 3.0; a SQLite database up to 2.x) whose path comes from your device `settings.toml` (`$XDG_CONFIG_HOME/terraphim/` on Linux or `~/Library/Application Support/com.aks.terraphim/` on macOS) plus any `TERRAPHIM_*` environment overrides.

**One canonical rule: the path decides what you have to do.**

- **Markdown path** (recommended, §8.2): the entry carries a `source_hash` over the Markdown tree, so editing or adding a KG file invalidates it automatically. **No flush needed.**
- **Compiled path** (`kg.automata_path`): the entry is keyed by the **thesaurus name**, not by role, and is not refreshed when the compiled file is recompiled, so it **can remain stale** with **no supported safe refresh** today (pending terraphim-clients#460 / terraphim-service#51).

> The scoped `terraphim-agent cache flush --role "<role>"` prints `Flushed cache for role: <role>` and exits `0`, but it deletes only `thesaurus_<role>.json` -- **lowercased, spaces not normalised**. It therefore **never touches the compiled, name-keyed entry** your role actually reads, and it **misses** multi-word or punctuated role keys (the cache normalises non-alphanumerics to `_`, the flush does not). The unscoped `cache flush` removes **every** cached thesaurus on the device, including your real roles'. Neither is a safe refresh -- diagnose or verify a compiled path with an **isolated, disposable store** as in §8.4, never as a repair.

## 4. Wire up the hook (OpenCode example)

OpenCode plugins expose `tool.execute.before(input, output)` where
`output.args.command` is the mutable shell command about to run. The same pattern
works in Claude Code via the `PreToolUse` hook script, just with shell-stdin
instead of a JS closure.

```js
// ~/.config/opencode/plugin/terraphim-hooks.js
const REWRITE_MODE = process.env.TERRAPHIM_REWRITE_MODE || "suggest"
const REWRITE_ROLE = process.env.TERRAPHIM_REWRITE_ROLE || "Terraphim Engineer"

// Audit-log location: macOS Application Support, else the XDG data home.
const AUDIT_DIR = process.platform === "darwin"
  ? `${process.env.HOME}/Library/Application Support/terraphim`
  : `${process.env.XDG_DATA_HOME || `${process.env.HOME}/.local/share`}/terraphim`
const AUDIT_LOG = `${AUDIT_DIR}/rewrites.log`

// Narrow whitelist of commands whose argument grammar survives a synonym swap.
const REWRITEABLE_HEADS =
  /^\s*(npm|yarn|pnpm|npx|pnpx|pip|pip3|pipx|python\s+-m\s+pip|python3\s+-m\s+pip)\b/i

// A git commit, anchored to the START of the command, so `echo git commit` is
// not a commit candidate.
const GIT_COMMIT = /^\s*git\s+(-C\s+\S+\s+)?commit\b/i

// Reject shell separators/substitutions before a whole-string rewrite.
const COMPOUND = /[;&|<>\n\r`]|\$\(/

export const TerraphimHooks = async ({ $ }) => ({
  "tool.execute.before": async (input, output) => {
    if (input.tool !== "Bash" || !output.args?.command) return
    const command = output.args.command

    const agent = `${process.env.HOME}/.cargo/bin/terraphim-agent`

    // Guard first: the command goes to `guard` on stdin (guard reads stdin with
    // no positional argument) and `.nothrow()` keeps a non-zero exit from
    // throwing. The try/catch covers ONLY the call and the JSON parse; the
    // decision checks sit OUTSIDE it, so a successful block is never swallowed.
    let guard
    try {
      const g = await $`echo ${command} | ${agent} guard --json --fail-open`
        .nothrow()
      guard = JSON.parse(String(g.stdout ?? ""))
    } catch {
      return
    }
    if (guard.decision === "block") {
      throw new Error(`BLOCKED: ${guard.reason}`)
    }
    // "sandbox" is denied too: this hook cannot provide a sandbox.
    if (guard.decision === "sandbox") {
      throw new Error(`DENIED (sandbox required): ${guard.reason}`)
    }
    // Any other/unknown decision fails open without rewriting.
    if (guard.decision !== "allow") return
    // Reject compound commands BEFORE the whitelist check: a rewrite applies to
    // the WHOLE command string, so `npm install x && npm publish` would rewrite
    // both segments.
    if (COMPOUND.test(command)) return

    const isGitCommit    = GIT_COMMIT.test(command)
    const isRewriteable = REWRITEABLE_HEADS.test(command)
    if (!isGitCommit && !isRewriteable) return

    // Rewrite step. Fail-open: a failed call or parse returns the original.
    let rewrite = ""
    try {
      const res = await $`echo ${command} | ${agent} replace --role ${REWRITE_ROLE} --fail-open --json`
        .nothrow()
      const parsed = JSON.parse(String(res.stdout ?? ""))
      rewrite = (parsed.result || "").trim()
      if (!parsed.changed || !rewrite || rewrite === command) return
    } catch {
      return
    }

    // Audit log: best-effort, a logging failure must not abort the rewrite.
    try {
      const clean = (t) => t.replace(/[\t\n\r]/g, " ")
      const line = [new Date().toISOString(), REWRITE_MODE,
        isGitCommit ? "git-commit" : "pkg-mgr", clean(command), clean(rewrite)]
        .join("\t") + "\n"
      await $`mkdir -p ${AUDIT_DIR} < /dev/null && printf %s ${line} >> ${AUDIT_LOG}`
    } catch {
      // ignore -- not on the critical path.
    }
    if (REWRITE_MODE === "apply" || isGitCommit) {
      output.args.command = rewrite
    }
  }
})
```

Design notes:

- **Whitelist, not blacklist.** A rewrite candidate is a command whose head matches `REWRITEABLE_HEADS`, or which **starts** with `git commit`.
- **Compound commands are rejected before the rewrite.** Newlines, `;`, `&`, `|`, redirections (`<`/`>`), backticks and `$(` disqualify the command, so only a **single simple whitelisted command** is ever rewritten.
- **Suggest mode by default.** Set `TERRAPHIM_REWRITE_MODE=apply` once you trust the diffs. Git commit rewriting always applies because commit messages are prose, not syntax -- even in `suggest` mode.
- **Audit log.** Every rewrite is logged tab-separated to the platform audit path (see §5); the write is **best-effort**.
- **Fail-open, with one deliberate exception.** An infrastructure failure -- `terraphim-agent` missing, a non-zero exit, or unparseable JSON -- leaves the command **unchanged**. The **exception** is the guard: `decision === "block"` makes the hook **throw**, and that check sits outside the fail-open `try`/`catch` so a *successful* block is never swallowed. A guard that fails *to run at all* lets the command run **unchanged, without a rewrite**.
- **`sandbox` is denied, not allowed.** The guard has three outcomes: `allow`, `block` and `sandbox`. This hook cannot supply a sandbox, so `sandbox` is **denied** (the hook throws). Any **unknown or invalid** decision value fails open, like a missing binary.

## 5. Confirm end-to-end

With the hook installed and the knowledge graph configured for the role, open your agent, ask it to run `npm install express`, and inspect the audit log (macOS path shown; on Linux use `$XDG_DATA_HOME/terraphim/rewrites.log`, defaulting to `~/.local/share/terraphim/rewrites.log`):

```bash
tail -n 5 ~/Library/Application\ Support/terraphim/rewrites.log
```

You should see a line like:

```
2026-04-15T11:32:51.129Z    suggest    pkg-mgr    npm install express    bun install express
```

With the **shipped** seed files, `npm install` maps to `bun install` (§2); you see `bun add express` only if you replaced the shipped file with your own `bun add.md`. In `suggest` mode the command still executes as `npm install express`; in `apply` mode it runs `bun install express`.

> **If the rewrite does not happen.** Do not reach for a cache flush -- see
> §3, and §8.2 for making sure the concept sits under the role's KG root.

## 6. Phase 2: user-prompt-submit wiring

`terraphim-agent learn hook --learn-hook-type user-prompt-submit` scans
the user's prompt for tool-preference patterns and records a
`CorrectionType::ToolPreference` correction under
`~/.local/share/terraphim/learnings/correction-*.md` (or the configured
project fallback). Supported patterns:

| Pattern | Example | Captured |
|---------|---------|----------|
| use X instead of Y | "use uv instead of pip" | (pip -> uv) |
| use X not Y | "use cargo not make" | (make -> cargo) |
| prefer X over Y | "prefer bunx over npx" | (npx -> bunx) |

Patterns that start with a personal pronoun (e.g. "I prefer tea over
coffee") are intentionally ignored so that personal preferences do not
pollute the tool-preference corpus.

### 6.1 Claude Code shell hook

Copy `examples/claude-code-hooks/user-prompt-submit-hook.sh` into your
Claude Code hooks directory and reference it in `claude-settings.json`:

```json
{
  "userPromptSubmit": {
    "command": "/path/to/user-prompt-submit-hook.sh"
  }
}
```

The script pipes the prompt JSON into `terraphim-agent learn hook
--learn-hook-type user-prompt-submit` and always passes the original
input through unchanged (fail-open).

### 6.2 OpenCode plugin

Copy `examples/opencode-plugin/user-prompt-submit.js` into
`~/.config/opencode/plugin/` (or `plugins/`). The plugin normalises the
OpenCode user-prompt payload to `{"user_prompt":"..."}` and invokes the
same CLI entry point.

### 6.3 Verify capture

After running one of the hooks with a tool-preference prompt, check the
learnings directory:

```bash
ls ~/.local/share/terraphim/learnings/correction-*.md
```

Each file is a markdown document with front-matter containing the
original tool, the corrected tool, and the `tool-preference` type tag.
These files feed Phase 3 (`terraphim-agent learn compile`) which
aggregates them into a thesaurus JSON for the `replace` command.

## Troubleshooting

**`replace` returns the original unchanged.**
Run `terraphim-agent search "<synonym>" --role "<role>"` -- if the concept
appears, the KG is loaded but the synonym is not. Confirm the synonym is on
the `synonyms::` line (case-insensitive; commas separate entries), and that
the file really is under the role's KG root.

**`replace` ignores your Markdown edits entirely.**
The role's `kg.automata_path` is probably set and loading; the compiled
thesaurus takes precedence. See "Resolution order" in §8.2.

**`replace` returns the original after a compile.**
A compiled entry can remain stale, with no supported safe refresh (§3). Move
to the Markdown path.

**`Failed to load thesaurus: NotFound("thesaurus_...")` in stderr.**
Cosmetic. The agent looked for a pre-compiled JSON thesaurus first, didn't
find one, and fell back to building from markdown. Expected on first run.

**Hook does nothing in OpenCode.**
Check the plugin loaded: `grep terraphim-hooks
~/.local/share/opencode/log/$(ls -t ~/.local/share/opencode/log/ | head -1)`.
You should see a line like `service=plugin path=...terraphim-hooks.js
loading plugin`. If absent, the plugin file is in the wrong directory --
OpenCode autoloads from `~/.config/opencode/plugin/` and
`~/.config/opencode/plugins/`.

**Commands get double-rewritten on retry.**
The hook only touches `tool.execute.before`; the agent does not loop back
through the hook on its own retries. If you see double rewrites, check
whether `input.tool === "Bash"` is spelt exactly -- OpenCode passes
`"Bash"`, not `"bash"`.

## 7. Multi-client install (Claude Code, OpenCode, pi) — 2026-08-08

**Binary floor:** `terraphim-agent` **≥ 1.21.1** (Gitea private cargo / terraphim-clients).  
1.21.1 adds Claude live envelope aliases (`tool_response` / `exitCode`, clients #90).  
1.8.0 PATH stubs print `(Not yet implemented)` for `learn correct` and miss `learn hook`.

### 7.1 Dual CLI (do not mix)

| Entrypoint | Captures learnings? | Use |
|------------|---------------------|-----|
| `learn hook --format <claude\|codex\|opencode> --learn-hook-type <pre-tool-use\|post-tool-use\|user-prompt-submit>` | **Yes** | Post-tool capture, pre-tool warn, user-prompt corrections |
| `hook --hook-type post-tool-use` | **No** | KG connectivity only |

### 7.2 Claude Code

```bash
# PostToolUse → learn capture (not KG post hook)
# PreToolUse → guard → replace → learn-pre
# UserPromptSubmit → learn hook user-prompt-submit
```

Settings (`~/.claude/settings.local.json`) should call:

- `~/.claude/hooks/pre_tool_use.sh`
- `~/.claude/hooks/post_tool_use.sh`  → **must** invoke `terraphim-agent learn hook`
- `~/.claude/hooks/user_prompt_submit.sh`

Live Claude often sends `tool_response` + `exitCode`; agent ≥1.21.1 accepts aliases (clients #90). Shell hooks may still jq-normalize for older binaries.

### 7.3 OpenCode

`~/.config/opencode/opencode.json` plugins:

- `terraphim-learn` — `tool.execute.before` (guard/replace/learn-pre) + `tool.execute.after` (capture)
- `terraphim-learn-prompt` — listens on OpenCode `chat.message` and runs `learn hook --learn-hook-type user-prompt-submit` when the text matches use/prefer/instead-of patterns

### 7.4 pi (pi_agent_rust)

```bash
pi install /path/to/terraphim-clients/packages/pi-terraphim-learn
terraphim-agent learn install-hook pi   # prints install docs + smoke helper path
```

Extension listens for `onToolResult` and fail-opens if the agent is missing.

## 8. Phase 3 — compile learned corrections into replace KG

### 8.1 Capture

User says e.g. "use bun instead of npm" → `correction-*.md` with `correction_type: tool-preference`
under `~/.local/share/terraphim/learnings/` (run capture from a non-project cwd, or use global).

### 8.2 Export + compile

There are **two independent paths** from a captured correction to a `replace`
rewrite; they differ in what you configure on the role and how they cache.

| | Markdown path (recommended) | Compiled path |
|---|---|---|
| Produce it with | `learn export-kg --output <dir>` → one Markdown file per concept | `learn compile --output <file>.json` → one thesaurus JSON (`compiled_corrections`) |
| Point the role at it with | `kg.knowledge_graph_local: {"input_type": "markdown", "path": "<kg-root>"}` — export into a **sub-directory** of the role's existing KG root; the role's config stays unchanged | `kg.automata_path: {"Local": "/abs/path/<file>.json"}` (or `{"Remote": "<url>"}`) |

**Prefer the Markdown path.** It keeps the role's curated knowledge graph intact and self-invalidates when you edit the Markdown (§3). Use the compiled path only for roles configured around `kg.automata_path`.

#### Resolution order and compiled-path caveats

**Resolution order.** `kg.automata_path` set **and the thesaurus loads** -> that thesaurus is used and the Markdown under `knowledge_graph_local` is *not* consulted (either variant: **local file** `{"Local": "..."}` or **remote URL** `{"Remote": "https://..."}`). Set but **missing or unparseable** -> a stderr warning, then **fall back** to the Markdown. Absent/null -> the Markdown is used, built recursively -- so a broken compiled JSON does not silently disable replacements.

**Export visibility.** With `TARGET = <kg-root>/learned`, a role sees the exported concepts when its KG root **is** `TARGET` or an **ancestor** of it; a sibling-rooted role does not.

- **Merging.** `learn compile` output contains only the learned corrections, so pointing a role at it **replaces** that role's curated content instead of extending it. Keep both with `--merge-with <curated.json>` -- which also **changes the generated thesaurus name** (and so the cache key).
- **Cache sharing and staleness.** The durable cache entry is keyed by the **thesaurus name**, not by role, so all roles using a `compiled_corrections` JSON share the single entry `thesaurus_compiled_corrections.json` -- two roles with different compiled files but the same name read each other's cached thesaurus. A compiled thesaurus is **read once per thesaurus name**, so re-running `learn compile` to the **same output path** without `--merge-with` keeps the cache key unchanged and `replace` keeps serving the **previous** contents. There is **no CLI flag to set the thesaurus name**, so no supported way forces a distinct cache key.
- **No safe live refresh.** See §3. An **isolated, disposable store** (§8.4) can *diagnose* and *verify* the compiled path, but it is **not** a repair.

#### Recommended workflow (human-checked)

Run this as a reviewed checklist, by hand, so you can read each result before the next.

**1. Inspect the live configuration.** `config show` prints every role with its `kg` block (no per-role filter flag exists):

```bash
terraphim-agent config show \
  | jq -r '.roles["Terraphim Engineer"].kg.knowledge_graph_local.path // "NO_KG"'
terraphim-agent config show \
  | jq -r '.roles["Terraphim Engineer"].kg.automata_path // "NO_AUTOMATA"'
```

`config show` prints the configured value **as stored**; it does **not** resolve it to an absolute path. If the path comes back relative, resolve it **yourself** and confirm it points where you expect -- `readlink -f` on Linux, `realpath` on macOS. Note the **whole** `automata_path` object: it has a `Local` (file path) and a `Remote` (URL) variant, so a check that only looked at `.Local` would let a `Remote` role through.

**2. Check the preconditions**: the KG root must be non-empty, non-null and **absolute** (a relative root has no stable base, and we will not guess one); `kg.automata_path` must be **unset** for that role (if set and loading it takes precedence, so exported Markdown alone would silently have no effect); and you must know which **other roles** also see that root (see "Export visibility" above).

**3. Check for duplicate explicit synonyms** in the target root -- two files claiming the same synonym is resolved non-deterministically (§1). This read-only inspection happens before exporting. It detects **duplicate explicit `synonyms::` entries** (case-insensitively), not heading or filename coverage:

```bash
KG_ROOT=/absolute/path/you-reviewed
find "$KG_ROOT" -name '*.md' -exec grep -ih '^[[:space:]]*synonyms::' {} + \
  | tr ',' '\n' | sed -e 's/^[[:space:]]*//' -e 's/[[:space:]]*$//' \
        -e 's/^synonyms::[[:space:]]*//' | grep -v '^$' \
  | tr '[:upper:]' '[:lower:]' | sort | uniq -d
```

Any output is an explicit synonym claimed more than once -- resolve it first.

**4. Export into the existing root.** Set an explicit, absolute `KG_ROOT` and export to a sub-directory of it:

```bash
export KG_ROOT=/absolute/path/you-reviewed
if [ -e "$KG_ROOT/learned" ]; then echo "learned/ already exists; back it out (step 5) or review it first" >&2; else terraphim-agent learn export-kg --output "$KG_ROOT/learned" --correction-type tool-preference; fi
```

**Do not repoint `knowledge_graph_local` at the export directory** -- that destroys the curated content in the original root. Export *into* the existing root instead; repointing is only acceptable for the throwaway demo role in §8.4. `replace` then sees those synonyms **without any config change and without a compile step**.

**5. Backing out.** To undo the export, remove the directory it wrote: `rm -rf -- "${KG_ROOT:?}/learned"`. `${KG_ROOT:?}` refuses to expand to an empty value, so a typo cannot turn the removal into `rm -rf -- /learned`. That removes exactly the learned files and leaves the curated content untouched.

For the optional compiled path, see "Compiled-path caveats" above.

### 8.3 After user-prompt capture

Capture hooks can record a correction best-effort and fail-open, but should not compile or refresh a live role automatically. To pick up new corrections on the Markdown path, back out the previous export (step 5, which discards hand edits under `learned/`), then repeat steps 1–4. The compiled path has no supported safe live refresh (§3).

### 8.4 Verify

Verification must run against a **throwaway role** and a **disposable persistence store**: the durable cache is keyed by the **thesaurus name**, not the role name, and lives in the **device-global** persistence store (*not* a project-local `.terraphim/`, which scopes the learning store only). A unique role name per run plus a disposable persistence directory keeps the run off your real store. **Do not flush the cache to "clean" the run** (§3) -- isolate it instead.

The block exercises the **recommended Markdown path** (§8.2) with a real `terraphim-graph` role: `learn export-kg` writes Markdown, the throwaway role points `kg.knowledge_graph_local` at it, and `replace` rewrites `npm install x` to `bun install x`. **No compile step and no `automata_path` are involved**.

**Save this block as a file and run it explicitly with `bash`** under an **environment-cleared shell**, so a stray variable cannot redirect the run:

```bash
env -i PATH="$PATH" TMPDIR="${TMPDIR:-/tmp}" bash verify-replace-markdown.sh
```

Do not paste it into an interactive shell: stock `zsh` differs from `bash` in comment handling and `pipefail` support. The subshell `( ... )` keeps `set -euo pipefail`, the `cd`, and the `HOME`/`XDG_*` exports from killing or mutating your shell.

Two script details are load-bearing:

- **`HOME` is exported before `XDG_CONFIG_HOME`.** Bash expands every word in `export HOME="$WORK/home" XDG_CONFIG_HOME="$HOME/.config"` *before* `export` runs, so `$HOME` is still the **original** home -- on Linux the settings file would land in your **real** `~/.config/terraphim/settings.toml`. The exports are split below so the second one sees the new `HOME`.
- **The settings dir is OS-specific** (Darwin: `$HOME/Library/Application Support/com.aks.terraphim`; elsewhere `$XDG_CONFIG_HOME/terraphim`, falling back to `$HOME/.config/terraphim`), so the wrong one silently ignores the redirect and the run would use your **real** store. The containment guard below refuses to write outside `$WORK`.

```bash
(
set -euo pipefail

# `readonly` is a builtin, so `readonly WORK="$(mktemp -d ...)"` reports
# readonly's status (0), masking a failed mktemp. Keep them separate.
WORK="$(mktemp -d "${TMPDIR:-/tmp}/terraphim-verify.XXXXXX")"
[ -n "$WORK" ] && [ -d "$WORK" ] || { echo "FAIL: no scratch dir ('$WORK')" >&2; exit 1; }
readonly WORK
cleanup() { rm -rf -- "$WORK"; }
trap cleanup EXIT   # armed last: removes exactly the one validated directory
cd "$WORK"

# Disposable HOME/XDG state. The scratch .terraphim/ scopes the LEARNING store.
export HOME="$WORK/home"
export XDG_CONFIG_HOME="$HOME/.config"
export XDG_DATA_HOME="$HOME/.local/share" XDG_CACHE_HOME="$HOME/.cache"
mkdir -p "$HOME/.config" "$HOME/.local/share" "$HOME/.cache" "$WORK/.terraphim"

case "$(uname -s)" in
  Darwin) SETTINGS_DIR="$HOME/Library/Application Support/com.aks.terraphim" ;;
  *)      SETTINGS_DIR="${XDG_CONFIG_HOME:-$HOME/.config}/terraphim" ;;
esac

# Hard containment guard: refuse to write anything outside the scratch dir.
case "$SETTINGS_DIR" in
  "$WORK"/*) ;;
  *) echo "FAIL: SETTINGS_DIR '$SETTINGS_DIR' is not under WORK '$WORK'" >&2; exit 1 ;;
esac

DATA="$WORK/persistence"   # redirect the durable persistence store into $WORK
mkdir -p "$SETTINGS_DIR" "$DATA/redb"
cat > "$SETTINGS_DIR/settings.toml" <<EOF
server_hostname = "127.0.0.1:8000"
api_endpoint = "http://localhost:8000/api"
initialized = "true"
default_data_path = "$DATA"

[profiles.redb]
type = "redb"
datadir = "$DATA/redb/terraphim.redb"
table = "terraphim"
EOF

# 1. Record a tool-preference correction in the scratch learning store.
terraphim-agent learn correction add \
  --original "npm install" --corrected "bun install" \
  --correction-type tool-preference

# 2. Export reviewable Markdown. The KG root IS $WORK/kg for this role.
terraphim-agent learn export-kg --output "$WORK/kg" \
  --correction-type tool-preference   # -> bun-install.md

# 3. Throwaway config: a real terraphim-graph role on the Markdown path; the
# unique role name keeps the durable cache key unique. `haystacks`, `public`
# and `publish` are REQUIRED fields with no serde default.
ROLE="Learned Replace Verify $(basename "$WORK")-$$"
jq -n --arg r "$ROLE" --arg kg "$WORK/kg" '{
  id: "Embedded", default_role: $r, selected_role: $r,
  roles: { ($r): { name: $r, relevance_function: "terraphim-graph",
    terraphim_it: false, theme: "spacelab", haystacks: [],
    kg: { automata_path: null, public: false, publish: false,
      knowledge_graph_local: { input_type: "markdown", path: $kg } } } }
}' > "$WORK/config.json"

# 4. Run replace and assert the exact JSON.
OUT=$(printf 'npm install x' \
  | terraphim-agent --config "$WORK/config.json" replace --role "$ROLE" --json)
echo "$OUT"
python3 - "$OUT" <<'PYEOF'
import json, sys
d = json.loads(sys.argv[1])
want = {"result": "bun install x", "original": "npm install x", "replacements": 1, "changed": True}
assert d == want, f"unexpected replace output: {d!r}"
print("OK: replace rewrote npm install x -> bun install x")
PYEOF

# 5. Prove the isolation took effect: a wrong settings dir uses the REAL store.
DB="$DATA/redb/terraphim.redb"
[ -s "$DB" ] || { echo "FAIL: $DB missing -- isolation did NOT take effect" >&2; exit 1; }
echo "OK: disposable persistence store used -> $DB"
)
```

**Validation status.** The block passed `bash -n` and a runtime replay under `env -i` against `terraphim-agent` v1.21.22, with the sqlite profile that release used: it exited `0`, produced the exact JSON asserted above, created the disposable SQLite database, and left both the real settings file and the shared persistence database byte-identical by SHA-256 before and after. The JavaScript hook is separately syntax- and branch-checked; that static evidence is not a binary integration test. From 3.0 the only persistent backend is redb (a sqlite profile is a start-up error), so the block now writes the redb profile above; that 3.0 form has not been replayed yet.

**Reading the result.** Assert the exact JSON rather than eyeballing it. **Omitting `--fail-open` does not guarantee a nonzero exit** for a missing or empty thesaurus: an empty thesaurus warns and exits `0` with `{"result":"npm install x","replacements":0,"changed":false}`. Inspect **stderr** as well as stdout -- that distinguishes a real rewrite from a pass-through. The cache entry lands in `$WORK/persistence/redb/terraphim.redb` (the file step 5 checks) and is removed with `$WORK` by the cleanup trap.

**Optional: the compiled path** (`learn compile --output "$WORK/compiled-corrections.json"`, then `"automata_path": { "Local": "$WORK/compiled-corrections.json" }` and `"knowledge_graph_local": null` in the throwaway role) is for diagnosis and verification inside the disposable store only -- **not** a repair for a real role's stale compiled entry (§3). It **must keep** `"haystacks": []`, `"public": false` and `"publish": false` -- required fields with no serde default; dropping them makes the config fail to load.

To inspect captured learnings (from a non-project cwd so project `.terraphim/` does not override global learnings): `cd /tmp && terraphim-agent learn list --global --recent 10`.

## See also

- Multi-client plan: internal CTO note `2026-08-08-learn-hooks-multi-client.md` (not public)
- Issues: terraphim-ai#2704 (closed), #810 (P2/P3), #3546 (this doc fix)
- Clients: terraphim-clients#90 (envelopes), #91 (pi), #92 (fmt), #93 (recursive KG), #460 (`cache flush --role` does not delete the durable entry; the unscoped form flushes every cached thesaurus on the device)
- Service: terraphim-service#51 (thesaurus cache persistence)
- Skill: `terraphim-agent-learn-hooks`
