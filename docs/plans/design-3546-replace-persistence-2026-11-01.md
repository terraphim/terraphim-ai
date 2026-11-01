# Design: correct `replace` / learned-corrections persistence docs (Refs #3546)

Date: 2026-11-01. Status: **Ready for review**.

## Scope

Documentation-only changes to `docs/src/command-rewriting-howto.md`: §1, §3,
§4, §5, the unnumbered Troubleshooting section, and §8.2–8.4. Sections 6 and 7
remain unchanged. This note records the final design and the incident history required to explain its isolation rules.

## Problem

The how-to mixed two supported replacement paths, prescribed an ineffective and
potentially destructive cache refresh, overstated the shipped seed set, and
published a hook whose error handling did not match its fail-open claim.

Terraphim supports two independent paths:

- `kg.knowledge_graph_local`: recursively built Markdown, recommended for
  learned corrections;
- `kg.automata_path`: a compiled local or remote thesaurus, which takes
  precedence when it loads and falls back to Markdown when absent or invalid.

The product defects are tracked separately: terraphim-clients#460 for broken
role-scoped cache flushing and terraphim-service#51 for stale persisted
thesauri. Documentation must describe current behavior without presenting a
live-store workaround as safe.

## Verified behavior

Evidence uses `terraphim-agent 1.21.22`, SHA-256
`0680d81956350eb26ac916c426b7b5e60776e587aba624d36f5fab95f385fb09`.

- Markdown entries carry a `source_hash` over the tree; changed files rebuild
  the entry without a flush.
- Compiled entries are persisted by thesaurus name. Recompiling the same named
  artifact can leave the old value served from persistence.
- `cache flush --role` targets a lowercased role-derived key. It never reaches
  a compiled name-keyed entry and misses normalized multi-word or punctuated
  role keys. The unscoped form removes every cached thesaurus and is unsafe.
- The selected package-manager seed files are exactly:
  - `bun.md`: `pnpm, npm, yarn` → `bun`;
  - `bun install.md`: `pnpm install, npm install, yarn install` → `bun install`;
  - `uv.md`: `pip, pip3, pipx, pyenv, python -m pip, pip install, pip3 install`
    → `uv`;
  - `uv_add.md`: `pip install, pip3 install, pip add, pipx install, uv add`
    → `uv add`.
- `uv.md` and `uv_add.md` overlap on `pip install` and `pip3 install`; readers
  must resolve duplicate explicit synonyms before relying on deterministic
  output.

## Final design

### Seed and output examples

The table describes only committed files and preserves synonym order. The
standard example expects `npm install express` → `bun install express`.
`bun add` is explicitly a reader customization that replaces, rather than
coexists with, the shipped `bun install.md` mapping.

### Cache guidance

§3 is the single canonical explanation. §5 and Troubleshooting link back to it.
The Markdown path needs no flush. There is no supported safe live refresh for a
stale compiled entry pending #460 and #51. No SQL deletion, device-wide flush,
or reboot is recommended.

### OpenCode hook

The hook accepts only simple package-manager commands and an anchored
command-start `git commit` exception. Commands containing shell separators, redirections, or substitutions — newlines, `;`, `&`, `|`, `<`, `>`, backticks, or `$(` — are not rewritten. Guard and replace receive the command on stdin.

Guard infrastructure failures, non-JSON output, unknown decisions, and replace
failures leave the command unchanged. Explicit `block` and `sandbox` decisions
are denied because the hook cannot provide a sandbox. Audit logging uses the
macOS application-data path or the Linux/XDG data path and is best-effort.
`git commit` rewriting remains the documented apply-even-in-suggest exception.

### Real-role workflow

§8.2 is a human-reviewed checklist: inspect the whole `automata_path`; require
it to be null; require an explicit absolute KG root; inspect shared/ancestor
roles and duplicate explicit synonyms; then export to `$KG_ROOT/learned`.
Deleting exported files does not rewrite Git history. The compiled path remains
diagnostic-only until safe refresh exists.

### Isolated verification

§8.4 uses a throwaway role and disposable settings/persistence paths. `HOME` is
exported before `XDG_CONFIG_HOME`; a containment check refuses any settings path
outside the validated scratch directory. The generated role includes required
`haystacks`, `public`, and `publish` fields. Users save the block and invoke it
through `env -i` with only `PATH` and `TMPDIR` supplied.

The exact latest block ran under `env -i` against v1.21.22. It exited 0, produced
`{"result":"bun install x","original":"npm install x","replacements":1,"changed":true}`,
and created the disposable SQLite database. SHA-256 comparisons proved the real
settings file and shared persistence database were byte-identical before and
after. No cache flush or SQL operation was used.

## Validation

- Latest §8.4 block: runtime PASS against v1.21.22 with disposable state.
- All Bash fences: `bash -n` and `zsh -n` PASS.
- Hook: `node --check` plus synthetic branch checks for allow, block, sandbox,
  malformed/infrastructure failure, compound-command rejection, anchored commit
  handling, replace failure, and best-effort audit. These are static branch
  checks, not a binary integration test.
- mdBook: exit 0 with the two pre-existing configuration/linkcheck warnings.
- `git diff --check`: PASS.
- Size budgets: how-to at most 700 lines, net addition at most 300 lines, this
  note at most 160 lines.

## Incident record

Two earlier validator runs used unscoped live cache flush and deleted the
compiled-corrections entry; the parent restored and verified it after each run.
A separate reviewer exported one file into a real KG; the file and resulting
empty directory were removed, and pre-existing content was verified unchanged.
These incidents are why runtime validation requires proven disposable settings
and persistence. Direct SQL repair is not recommended.

## Non-goals and follow-up

No product implementation, cache-key migration, seed-file edit, deployment,
merge, or release is included.

- terraphim-ai#3546 — this documentation fix
- terraphim-clients#460 — role-scoped flush misses persisted entries
- terraphim-service#51 — persisted thesauri can remain stale
