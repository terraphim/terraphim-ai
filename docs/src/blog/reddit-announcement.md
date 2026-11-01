# Reddit Announcements

## r/rust

synonyms:: reddit announcements, reddit announcement
checklist:: r/rust, r/localllama


**Title:** We built a procedural memory system for AI coding agents in Rust -- procedures, replay, self-healing, knowledge graph matching

**Body:**

We have been building [terraphim-agent](https://github.com/terraphim/terraphim-ai), a Rust CLI tool that acts as a local-first AI coding assistant. The latest release adds what we call the Operational Skill Store -- a procedural memory system that lets the agent record successful workflows, replay them with safety guards, and auto-disable procedures that start failing.

### What it does

**Record multi-step procedures:**

`record` prints a new UUID, so grab it into a variable and use it for the steps.

The record and replay blocks below open with a subshell and contain no
comments at all. A stock interactive zsh treats a `#` line as a command name
and fails with `command not found: #`, so a block that contains comments
cannot be pasted safely. Keeping the blocks comment-free is what makes them
paste cleanly in bash and in a stock interactive zsh.

```bash
(
  set -e

  PROCEDURE_ID=$(terraphim-agent learn procedure record "Deploy staging" \
    --description "Full staging deployment workflow" \
    | sed -n 's/^Created procedure: //p')

  [ -n "$PROCEDURE_ID" ] || { echo "could not read the new procedure id" >&2; exit 1; }

  terraphim-agent learn procedure add-step "$PROCEDURE_ID" \
    "cargo test --workspace" \
    --precondition "all code committed"

  terraphim-agent learn procedure add-step "$PROCEDURE_ID" \
    "cargo build --release"
)
```

The first block captures the id that `record` prints as
`Created procedure: <uuid>`, and fails loudly if that id does not come
through.

**Replay with destructive command guards:**

The replay is a separate block from the record above, so it cannot see
`$PROCEDURE_ID`. Recover the id by exact title first, listing with
`--recent 1000` because the default listing shows only the 10 most recent
procedures. The block runs in a subshell, so a failed guard reports the
problem without closing your shell. It previews the steps first with
`--dry-run`, which prints them without executing them, and only then runs the
replay for real.

```bash
(
  set -e

  PROCEDURE_ID=$(terraphim-agent learn procedure list --recent 1000 \
    | sed -n 's/.*\[\([0-9a-f-]\{36\}\)\] Deploy staging --.*/\1/p' \
    | head -1)
  [ -n "$PROCEDURE_ID" ] || { echo "could not find procedure 'Deploy staging'" >&2; exit 1; }

  terraphim-agent learn procedure replay "$PROCEDURE_ID" --dry-run
  terraphim-agent learn procedure replay "$PROCEDURE_ID"
)
```

The replay engine blocks destructive commands via a guard pattern system -- for
example `rm -rf`, `git reset --hard`, `git push --force`, and `mkfs`. The
list of blocked patterns is not exhaustive; these are the examples that were
verified against the shipped CLI.

Temporary directories are exempted, but not by a per-path judgement: the
exemption is a raw-text match. If an allowlisted string such as `rm -rf /tmp/`,
`rm -rf /var/tmp/`, or one of the corresponding `rm -fr` forms appears
anywhere in a step's command text, that whole step is exempt and every later
check is short-circuited. The match is purely lexical: it looks at the
characters you typed and never resolves the path on disk.

That lexical rule has consequences worth knowing. `rm -rf /tmp/../etc/x`
counts as a temporary path, because the text contains `rm -rf /tmp/`. A
trailing destructive command in the same step is never examined, so
`rm -rf /tmp/ && git reset --hard` slips through as a whole. And because the
test is on raw text, a mere mention is enough: an `echo` or a comment
containing `rm -rf /tmp/` exempts the entire step. On any step failure,
replay stops immediately.

**Self-healing health monitor:**

```bash
terraphim-agent learn procedure health
```

Every execution records success/failure against confidence metrics. Procedures with scores below 0.3 over 5+ executions are auto-disabled. No manual intervention needed.

**Auto-capture from AI coding sessions:**

```bash
terraphim-agent learn procedure from-session ses_abc123 --title "Setup workflow"
```

`ses_abc123` is a **placeholder** -- get a real id with `terraphim-agent
sessions list`. The command exits non-zero if the session id does not exist.

Extracts successful Bash commands from Claude Code / Cursor / Aider session logs and builds replayable procedures automatically.

### Rust-specific things that might interest you

- **Aho-Corasick automata** for knowledge graph entity matching. Every learning and procedure is annotated with entities from a thesaurus built from markdown files. LeftmostLongest matching, loaded once via `OnceLock`.
- **Guard pattern system** using a `CommandGuard` struct that pattern-matches destructive commands before execution. Binary decision (Block/Allow) with reason strings.
- **JSONL persistence** for procedures (append-friendly), markdown with YAML frontmatter for learnings. No database dependency.
- **Feature gating** keeps the binary lean: `repl-sessions` for session auto-capture, `shared-learning` for cross-agent knowledge sharing with BM25 dedup.
- **Multi-hook pipeline**: PreToolUse (warn on past failures), PostToolUse (capture failures with secret redaction), UserPromptSubmit (parse natural language corrections).
- **Importance scoring** with weighted factors: severity, repetition, recency, user correction. Used to rank which learnings surface first during PreToolUse checks.
- Zero `unsafe` code in the entire learning pipeline.

About 3,000 lines of new code across `terraphim_agent` and `terraphim_types` crates. Ten implementation phases, each with TDD and V-model verification.

The thesaurus/automata system is the same one that powers terraphim's semantic search -- we reuse `terraphim_automata` for both document indexing and learning annotation. Adding a new guard pattern or tool preference is writing a markdown file with synonym mappings.

Full source: [github.com/terraphim/terraphim-ai](https://github.com/terraphim/terraphim-ai)

Happy to answer questions about the Aho-Corasick integration, the guard pattern design, or the V-model verification approach.

---

## r/LocalLLaMA

**Title:** Built a "procedural memory" system for AI coding agents -- records workflows, replays them, auto-disables failing procedures

**Body:**

Every AI coding agent I have used has the same problem: zero memory between sessions. It suggests `npm` after you told it to use `bun`. It runs destructive git commands you explicitly warned against. It makes the same mistake at 4pm that you corrected at 9am.

We built a system called the Operational Skill Store for [terraphim-agent](https://github.com/terraphim/terraphim-ai) that gives AI coding agents actual procedural memory.

### The concept

Instead of just logging failed commands (which is where we started), the system now:

1. **Records successful workflows** as structured procedures with ordered steps, preconditions, and postconditions
2. **Replays procedures** step-by-step with destructive command guards. For example, `rm -rf`, `git reset --hard`, `git push --force`, and `mkfs` are blocked; the list of blocked patterns is not exhaustive. `rm -rf` is exempt when an allowlisted raw string such as `rm -rf /tmp/` or `rm -rf /var/tmp/` (and the corresponding `rm -fr` forms) appears anywhere in a step's command text, which exempts that whole step and short-circuits every later check. It is a lexical raw-text match, not a path resolution and not a per-path judgement: `rm -rf /tmp/../etc/x` counts as a temporary path, a trailing destructive command in the same step is never examined, and even a mention of the string in an `echo` or a comment exempts the whole step
3. **Tracks confidence** -- every execution records success/failure, computes a score
4. **Self-heals** -- procedures with critically low success rates (< 30% over 5+ runs) are auto-disabled
5. **Auto-captures from sessions** -- extracts procedures from Claude Code / Cursor / Aider session logs

### The hook pipeline

Three hooks intercept the agent lifecycle:

- **PreToolUse**: Before a command runs, checks it against past failures AND against a knowledge graph. If "npm" has a synonym mapping to "bun" in your KG, you get warned before the command executes.
- **PostToolUse**: Captures failed commands with full context. Redacts secrets automatically.
- **UserPromptSubmit**: Parses corrections like "use bun instead of npm" and stores them as typed learning entries (ToolPreference, CodePattern, Naming, etc.)

Learnings are ranked by importance: severity * repetition * recency * user-correction-bonus. The most relevant past mistakes surface first.

### CLI examples

The block below runs inside a subshell, so a failed guard reports the problem
without closing your shell. It contains no comments, because a stock
interactive zsh treats a `#` line as a command name and fails with
`command not found: #`; bash ignores comments entirely. A comment-free block
is the one form that pastes cleanly in bash and in a stock interactive zsh.

The block records a procedure and adds two steps, then previews them with
`replay --dry-run` using the id it just captured, checks the health of all
procedures, captures a procedure from a past session (`ses_abc123` is a
placeholder -- get a real id with `terraphim-agent sessions list`), queries
past failures, and adds a correction (`"<id>"` is a placeholder -- use a
learning id from `terraphim-agent learn list`).

```bash
(
  set -e

  PROCEDURE_ID=$(terraphim-agent learn procedure record "Deploy to staging" \
    | sed -n 's/^Created procedure: //p')
  [ -n "$PROCEDURE_ID" ] || { echo "could not read the new procedure id" >&2; exit 1; }

  terraphim-agent learn procedure add-step "$PROCEDURE_ID" "cargo test --workspace"
  terraphim-agent learn procedure add-step "$PROCEDURE_ID" "cargo build --release"

  terraphim-agent learn procedure replay "$PROCEDURE_ID" --dry-run

  terraphim-agent learn procedure health

  terraphim-agent learn procedure from-session ses_abc123 || true

  terraphim-agent learn query "npm"

  terraphim-agent learn correct --correction "use bun instead of npm" "<id>" || true
)
```

If you lost the id (new shell, later session), look it up by title. This
standalone lookup does not need to abort on failure, so it uses `if/else`
rather than a subshell -- it also cannot exit your shell:

```bash
PROCEDURE_ID=$(
  terraphim-agent learn procedure list --recent 1000 \
    | sed -n 's/.*\[\([0-9a-f-]\{36\}\)\] Deploy to staging --.*/\1/p' \
    | head -1
)
if [ -z "$PROCEDURE_ID" ]; then
  echo "procedure not found" >&2
else
  echo "found: $PROCEDURE_ID"
fi
```
Note the `--recent 1000`: `learn procedure list` defaults to the 10 most recent
procedures, so a procedure older than that would not be found.

### Why this matters for local LLM workflows

If you are running Ollama or similar local models for coding assistance, you lose even more context between sessions than cloud-hosted agents. The Operational Skill Store works entirely locally -- JSONL files for procedures, markdown files for learnings. No cloud dependency. No data leaves your machine.

The knowledge graph matching (Aho-Corasick automata over a thesaurus built from local markdown files) runs in-process. Adding new patterns is editing a markdown file with synonym mappings. The whole pipeline adds under 5ms to command execution.

This is the kind of agent memory that should be standard. Your local AI assistant should get smarter over time, not start from zero every morning.

Source: [github.com/terraphim/terraphim-ai](https://github.com/terraphim/terraphim-ai)

*The examples in this post were validated against terraphim-agent v1.21.22.*

Would love to hear from anyone building similar memory systems for local LLM workflows.
