# Design: Sessions auto-import contract in documentation

**Issue:** terraphim/terraphim-ai#3548
**Date:** 2026-11-01
**Status:** documentation contract alignment — docs-only change, no code
modification in this artifact.
**Scope:** `docs/src/search-architecture.md`,
`docs/src/search-architecture-comparison-openclaw.md`, `docs/src/tui.md`,
`docs/src/claude-code-skills.md`.

## Problem

The published documentation described a manual session-import workflow that no
longer exists in the shipped binary. As of v1.21.22 the `terraphim-agent`
session commands import automatically when the local session cache is empty:

- `sessions list` -- imports on demand when the cache is empty.
- `sessions search` -- imports on demand when the cache is empty.
- `sessions stats` -- imports on demand when the cache is empty.

The dedicated `sessions import` command has been removed. Invoking
`/sessions import` now deliberately errors with a removal message rather than
silently doing nothing, so that muscle memory from the old workflow fails
loudly and points the operator at the automatic path.

Four documentation files still advertised the removed command:

| File | Obsolete content | Kind |
|---|---|---|
| `docs/src/search-architecture.md` | "**Import**: `terraphim-agent sessions import` (manual, batch)" | Prose bullet in the Session Search section |
| `docs/src/search-architecture-comparison-openclaw.md` | "Manual batch import (`sessions import`)" | Table cell (feature comparison) |
| `docs/src/search-architecture-comparison-openclaw.md` | "Terraphim's `sessions import` is manual." | Prose in "What OpenClaw Has That Terraphim Lacks" |
| `docs/src/search-architecture-comparison-openclaw.md` | "Automate `terraphim-agent sessions import` with file watcher" | Table cell (cross-pollination roadmap) |
| `docs/src/tui.md` | "`/sessions import [source] [--limit N]` - Import sessions" | Runnable command list entry |
| `docs/src/tui.md` | "`/sessions import --limit 100   # Import sessions`" | Runnable command example |
| `docs/src/claude-code-skills.md` | "`/sessions import` | Import sessions from all sources" | Runnable command table cell |
| `docs/src/claude-code-skills.md` | "`/sessions import           # Import from Claude Code`" | Runnable command example |

Two failure modes follow from leaving these in place:

1. **Operators are sent to a command that errors.** The runnable-command list
   in `tui.md` and the example workflow both instruct the reader to type
   `/sessions import`, which fails with the removal message. The failure is
   deliberate on the product side, so the documentation is the defect.
2. **The comparison document draws the wrong conclusion.** The OpenClaw
   comparison used "manual vs. automatic" session indexing as a Terraphim
   gap. With auto-import on demand, Terraphim still lacks OpenClaw's
   *continuous* delta indexing, but the gap is no longer "manual batch
   import" -- it is "on-demand import versus a file watcher". Leaving the
   original wording would misrepresent a closed gap as an open one.

## Target contract

The documentation must state, and only state, the following behavior:

- Importing is automatic and happens on demand when the session cache is
  empty.
- The commands that trigger it are `sessions list`, `sessions search`, and
  `sessions stats`.
- There is no user-facing `sessions import` command. `/sessions import`
  errors with a removal message.

Historical mentions of `sessions import` are acceptable only where the
wording makes the removal explicit (for example, a changelog line saying the
command was removed). A doc that lists the command as runnable, or that
describes it as the way to index sessions, does not satisfy this contract.

## Design

### 1. `docs/src/search-architecture.md`

The Session Search section is a bullet list describing the capabilities of the
`terraphim_sessions` subsystem. The "Import" bullet is replaced in place so
that the list keeps its shape and the reader learns the automatic behavior
from the same place they previously learned the manual one.

Replaced:

```markdown
- **Import**: `terraphim-agent sessions import` (manual, batch)
```

With:

```markdown
- **Import**: Automatic -- `sessions list`, `sessions search`, and
  `sessions stats` import sessions on demand when the cache is empty
```

The `**Search**` bullet is unchanged: `sessions search` remains the keyword
search entry point.

### 2. `docs/src/search-architecture-comparison-openclaw.md`

Three edits, each preserving the comparison's analytical intent while
correcting the claim about Terraphim's import behavior.

**Feature table (Session indexing).** The Terraphim cell changes from
"Manual batch import (`sessions import`)" to "Automatic on demand (imports
when cache is empty)". The OpenClaw cell is untouched, so the row still
contrasts on-demand import against OpenClaw's 100 KB / 50 message delta
threshold.

**"What OpenClaw Has That Terraphim Lacks", item 3.** This item is a real
Terraphim gap and is kept, but the reason changes. OpenClaw indexes
continuously; Terraphim indexes when a session command is run against an
empty cache. The rewritten item states both halves so the reader sees that
the gap is about *when* indexing happens, not *whether* it happens.

**"Potential Cross-Pollination" table.** The recommended action was to
"Automate `terraphim-agent sessions import` with file watcher", which is now
impossible -- there is no import command to automate. The recommendation
becomes "Index sessions continuously via file watcher instead of only on
demand when the cache is empty". This keeps the roadmap item valid, with the
same effort and value ratings, and points at the remaining work.

### 3. `docs/src/tui.md`

Two edits, both about the TUI/REPL surface.

**Command list.** The `/sessions import` entry is deleted rather than
rewritten: it is not a runnable command, so listing it would be the defect
this change exists to remove. The adjacent `/sessions list` entry absorbs the
information, becoming "List sessions (imports automatically if the cache is
empty)". The result is that the list describes only commands that work, and
still tells the reader where the data comes from.

**Example workflow.** The example block is a copy-pasteable transcript, so
every line must be runnable. The `/sessions import --limit 100` line is
replaced by `/sessions list --limit 100`, which both satisfies the "list the
sessions" intent of the original example and matches the automatic-import
contract. The remaining lines of the example are unchanged.

### 4. `docs/src/claude-code-skills.md`

Two edits, mirroring the treatment in `tui.md`.

**REPL command table.** The `/sessions import` row is replaced in place by a
`/sessions list` row reading "List sessions (imports automatically if the cache
is empty)". The row is replaced rather than deleted because this table is the
skill's index of available commands: deleting the row would leave a gap in
the table without telling the reader how to reach the sessions. The
neighbouring `/sessions sources` row and all other rows are unchanged.

**Example workflow.** The example block is a copy-pasteable transcript, so
every line must be runnable. The `/sessions import` line is replaced by
`/sessions list --limit 100`, with the comment changed to "List sessions
(imports automatically if the cache is empty)". The remaining lines of the
example are unchanged.

## Out of scope

- No code change. The binary behavior described here already exists in
  v1.21.22; this design aligns the documentation with it.
- No changelog or release-notes entry. The removal of `/sessions import` is
  already documented elsewhere.
- The skill's prose bullet "**Import History**: Load sessions from Claude
  Code, Cursor, Aider, and other assistants" is left unchanged. It describes
  the capability of the `session-search` skill rather than naming a
  runnable command, so it does not present `/sessions import` as usable.

## Verification

The acceptance check is a content scan of the documentation source tree:

```bash
git grep -n "sessions import" -- docs/src
```

Every remaining hit must be either (a) absent, or (b) in wording that
explicitly marks the command as removed/non-runnable. A hit that presents
the command as something a user should type, or as the mechanism that indexes
sessions, fails the check.

Expected result after this change: zero hits across `docs/src`. All four
files named in this design have been aligned with the automatic-import
contract, so no occurrence remains in the documentation source tree:

```bash
$ git grep -n "sessions import" -- docs/src
$ echo $?
1
```

Exit status 1 from `git grep` means no matches were found, which is the
required state. A case-insensitive sweep (`git grep -in "sessions.import"`)
also returns no matches, confirming there are no leftover references in
alternate casing or punctuation.

## Risks

- **Under-documenting the removal.** Readers who remember the old command may
  not learn that it is gone. Mitigation: the comparison document and
  `search-architecture.md` both describe the automatic behavior explicitly,
  so the current workflow is discoverable without ever needing the old
  command. A user who still types `/sessions import` gets an explicit removal
  message from the binary, which is a clearer signal than documentation
  silence.
- **Losing the import path from the `claude-code-skills.md` table.**
  Replacing the row rather than deleting it keeps the table's shape intact
  while still pointing the reader at a command that works. The command it
  now names also carries the automatic-import explanation, so the skill
  documentation describes where the data comes from.
- **Understating the `session-search` capability.** The skill's
  "**Import History**" prose bullet was deliberately left in place. It names
  no command and describes the skill's scope, so removing it would have
  narrowed the skill's stated capabilities beyond what this change requires.
