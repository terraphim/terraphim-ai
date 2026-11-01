# Design: Procedure Command Namespace Correction (Issue #3547)

- **Date:** 2026-11-01 · **Issue:** terraphim/terraphim-ai#3547 · **Status:** Ready for review
- **Scope:** Documentation-only. No Rust source, no CLI code, no release engineering.
- **Version scope:** every root-cause finding and every claim below is scoped to **terraphim-agent v1.21.22**, the binary under test. The v1.12 CLI surface was **not verified**; see [Version scope](#version-scope) for exactly what that means.

## Problem and root cause

The blog posts announcing the Operational Skill Store documented the procedure subcommands as `terraphim-agent procedure <subcommand>`. The shipped binary exposes them under the `learn` namespace, i.e. `terraphim-agent learn procedure <subcommand>`. A reader copying the documented commands received an invocation error, so the published examples were not reproducible.

Three further defects made the published examples unrunnable even after the namespace prefix was corrected. **Invented procedure ids:** the examples hard-coded `deploy-staging-01` and `deploy-01`, but `learn procedure record` emits a UUID, so every `add-step` and `replay` referenced a procedure that could never exist. **A wrong argument shape:** `learn correct <id> "..."` was documented, but the real signature is `learn correct --correction <CORRECTION> <ID>`. **An unbounded lookup:** `learn procedure list` defaults to `--recent 10`, so a title lookup silently missed any procedure older than the ten most recent.

The remediation is not a single string substitution. The command strings were corrected *and* the surrounding prose was rewritten: the id-handling explanation, the placeholder labelling, and the `learn correct` call.

### Version scope

The release post's footer states that the Operational Skill Store ships with terraphim-agent v1.12. That is a **historical ship claim**: v1.12 is the release that first carried the feature. It is not a statement about the CLI surface, and it does not imply that the v1.12 command surface was validated here.

All findings and all claims in this note are scoped to **v1.21.22**, the binary under test. The published examples were validated against v1.21.22, and both posts now say so. The **v1.12 CLI surface was not verified**: no v1.12 binary was run, no v1.12 `--help` output was read, and no claim is made that the v1.12 namespace, argument shapes, defaults, or guard behaviour match what is described here. If a reader is on v1.12, this note does not tell them whether the documented commands work there.

## Scope and non-goals

**Changed files** (exactly three): `docs/src/blog/operational-skill-store-release.md`, `docs/src/blog/reddit-announcement.md`, and this note.

**Non-goals:** inspecting external repositories, upstream releases, or changelogs; modifying the `terraphim-agent` CLI, its argument parsing, or the procedure subcommand implementations; fixing the guard weaknesses described below (product debt, tracked separately); committing, pushing, tagging, or publishing a release; network browsing; validating any CLI surface other than v1.21.22.

## Final command counts

| File | Old form | New form |
|---|---|---|
| `docs/src/blog/operational-skill-store-release.md` | 0 | 8 |
| `docs/src/blog/reddit-announcement.md` | 0 | 15 |
| **Total** | **0** | **23** |

The 23 decompose as **20 retained originals + 3 surviving lookups**. The baseline was **21** old-form commands (7 in the release post, 14 in the reddit post). **One non-dry `replay` was intentionally removed** from the reddit "CLI examples" block, so a reader who copies the block cannot execute stored steps for real; the dry-run replay stays. **Three title lookups were added** (`learn procedure list --recent 1000`), one for each later-shell flow that could no longer rely on a hard-coded id: the release post's replay block, the reddit post's replay block, and the reddit post's standalone later-shell lookup block.

20 retained + 3 lookups = 23. The counts were re-derived mechanically by parsing old-form invocations in the base and `terraphim-agent learn procedure <sub>` invocations in the candidate into `(subcommand, dry-run-or-live)` pairs and differencing the multisets: release `old 7 → new 8` (added `list` x1, removed none); reddit `old 14 → new 15` (added `list` x2, removed `replay-live` x1). No malformed hybrid was produced: `learn learn`, `learn procedure procedure`, and `terraphim-agent procedure` all grep to **0** across `docs/src/blog/`.

### Adjacent fixes justified by the all-published-code goal

The goal for this issue is that *all* published code in the two posts is reproducible against the shipped CLI, so two adjacent defects were in scope even though they are not the namespace prefix itself. The **`learn correct` call** used the wrong argument order and could not parse; it is now `learn correct --correction "use bun instead of npm" "<id>"`, with `"<id>"` labelled as a placeholder. The **guard prose** named `rm -rf` as unconditionally blocked, but the shipped guard does not block `rm -rf` under a temporary path; the prose was rewritten to describe the behaviour the binary actually has.

## Final executable design

Every documented flow follows one of two id strategies.

**Capture (same block).** `record` prints a fresh UUID, parsed out of the exact `Created procedure: <uuid>` output into `$PROCEDURE_ID`, with a guard that fails loudly if the id does not come through:

```bash
  PROCEDURE_ID=$(terraphim-agent learn procedure record "Deploy staging" \
    | sed -n 's/^Created procedure: //p')
  [ -n "$PROCEDURE_ID" ] || { echo "could not read the new procedure id" >&2; exit 1; }
```

**Lookup (later block or later shell).** A subshell does not export its variables to the parent, so a later block recovers the UUID by exact title from a bounded-but-sufficient listing:

```bash
  PROCEDURE_ID=$(terraphim-agent learn procedure list --recent 1000 \
    | sed -n 's/.*\[\([0-9a-f-]\{36\}\)\] Deploy staging --.*/\1/p' \
    | head -1)
  [ -n "$PROCEDURE_ID" ] || { echo "could not find procedure 'Deploy staging'" >&2; exit 1; }
```

`--recent 1000` is required: the default is `--recent 10`.

**Comment-free subshell blocks.** Every dependent multi-command flow is wrapped in a subshell, `( set -e; ... )`, so a failing guard aborts only the subshell and the reader's parent shell survives. The one standalone lookup that does not need to abort uses `if/else` instead, so it also cannot exit the parent shell.

The blocks contain **no comments**. A stock interactive zsh has `INTERACTIVE_COMMENTS` off by default and parses `#` as a command word, so a `#` line in a pasted block yields `zsh: command not found: #`. A comment containing an apostrophe yields `zsh: unmatched '`, and a comment containing backticks yields `zsh: parse error near '\n'` — because backticks are command substitution, so a comment can *execute* a command. Removing the comments removes the hazard at the root; the explanatory text lives in the surrounding Markdown prose, where it is read by a human rather than parsed by a shell.

**Placeholders.** Two documented placeholders remain and are labelled in prose, never in a shell comment: `ses_abc123` for `learn procedure from-session` (real id from `terraphim-agent sessions list`) and `"<id>"` for `learn correct` (real id from `terraphim-agent learn list`). Both fail loudly rather than silently succeeding, exiting non-zero with `Session 'ses_abc123' not found.` and `Learning not found: <id>`.

**Shell scope.** The blocks are plain executable shell syntax and were tested in **bash and zsh, including stock interactive zsh**. No claim is made about fish, nushell, or PowerShell.

## Verified results

**Binary under test:** `/tmp/hb/terraphim-agent/terraphim-agent --version` reports `terraphim-agent 1.21.22`. All validation ran against this release build, invoked on `PATH` as `terraphim-agent` so the documented commands executed exactly as written.

### Validation flows

Two primary flows ran against isolated `HOME`/`XDG_*` trees, plus a bounded lookup check. They are not interchangeable and are reported separately:

| | Document-order shared-store flow | Bracketed-paste flow |
|---|---|---|
| Store topology | one store per shell, shared across all 11 blocks | a fresh store per block |
| Block 2 / block 7 exit | 0 — the procedure exists, created by an earlier block | 1 — `could not find procedure 'Deploy staging'` in an empty store |
| What it validates | the documented sequence works end to end | each block parses and pastes cleanly on its own |

The block 2 / block 7 `rc=1` results in the bracketed-paste flow are the documented lookup-guard failure mode; blocks 4 and 9 exit 1 for the labelled `from-session` placeholder.

### Document-order shared-store flow

All eleven blocks ran against one store per shell, in document order, so a later block could resolve a procedure created by an earlier one. Every block was run once under `bash --noprofile --norc` and once under `zsh -f -i` (stock interactive zsh, no user rc files). The exit code was identical for both shells.

| Block | Source | What it does | Exit | Result |
|---|---|---|---|---|
| 1 | release | `record` + 2x `add-step` | 0 | `Added step 1 to procedure '...'.` `Added step 2 to procedure '...'.` |
| 2 | release | title lookup + `replay --dry-run` | 0 | `Replaying procedure 'Deploy staging' (2 steps) [DRY RUN]`, steps listed, `Dry run completed.` |
| 3 | release | `health` | 0 | Health table with one row for the new procedure. |
| 4 | release | `from-session ses_abc123` | 1 | `Session 'ses_abc123' not found.` — expected; placeholder is labelled. |
| 5 | release | `sessions list` | 0 | `No sessions found.` |
| 6 | reddit | `record` + 2x `add-step` | 0 | `Added step 1 to procedure '...'.` `Added step 2 to procedure '...'.` |
| 7 | reddit | title lookup + `replay --dry-run` | 0 | Dry run completed. |
| 8 | reddit | `health` | 0 | Health table with two rows. |
| 9 | reddit | `from-session ses_abc123` | 1 | `Session 'ses_abc123' not found.` — expected. |
| 10 | reddit | full CLI examples | 0 | record + 2 add-step + dry-run replay (using the captured id) + health + `learn query` succeed; `from-session` exits 1 (placeholder, `\|\| true`); `learn correct` reaches the store and reports `Learning not found: <id>` (placeholder, flag syntax valid). |
| 11 | reddit | id lookup by title | 0 | `found: 43eb80af-5a4e-43e0-aee9-778c48bce8fc`. |

Total: 22 runs (11 blocks x 2 shells), 0 failures. Here "0 failures" means zero unexpected shell diagnostics and zero unexpected shell outcomes: it does **not** mean zero non-zero exits. Four runs exit 1 by design — blocks 4 and 9 in each shell are the expected `from-session ses_abc123` placeholder demonstrations. A representative dry-run output is `Replaying procedure 'Deploy staging' (2 steps) [DRY RUN]`, then `[precondition] all code committed`, `[dry-run] step 1` / `step 2`, then `step 1: OK`, `step 2: OK`, `Dry run completed.`

### Bracketed-paste flow (real paste, fresh session and store per block)

Piping a block into a shell on stdin is not a paste: a terminal paste delivers the whole buffer to the interactive shell at once, and an interactive shell parses it differently from a script read from stdin. Each block was therefore delivered with `tmux paste-buffer -p` into a fresh `tmux` session running the target shell, one session and one fresh store per block, so no block could benefit from state left behind by an earlier one. `ZDOTDIR` was pointed at a directory containing only an empty `.zshrc`, so the zsh under test is genuinely stock.

Blocks are numbered in document order across both posts (1-11): release blocks 1-5, then reddit blocks 6-11.

| Block | Source | zsh -f -i | bash --noprofile --norc | Expected rc=1 |
|---|---|---|---|---|
| 1 | release blk1 (record + add-step) | rc=0 | rc=0 | — |
| 2 | release blk2 (lookup + replay) | rc=1 | rc=1 | lookup guard in an empty per-block store |
| 3 | release blk3 (health) | rc=0 | rc=0 | — |
| 4 | release blk4 (from-session) | rc=1 | rc=1 | `from-session` placeholder |
| 5 | release blk5 (sessions list) | rc=0 | rc=0 | — |
| 6 | reddit blk1 (record + add-step) | rc=0 | rc=0 | — |
| 7 | reddit blk2 (lookup + replay) | rc=1 | rc=1 | lookup guard in an empty per-block store |
| 8 | reddit blk3 (health) | rc=0 | rc=0 | — |
| 9 | reddit blk4 (from-session) | rc=1 | rc=1 | `from-session` placeholder |
| 10 | reddit blk5 (CLI examples) | rc=0 | rc=0 | — |
| 11 | reddit blk6 (standalone id lookup) | rc=0 | rc=0 | — |

22 runs, **0 failures**. Here "0 failures" means zero unexpected shell diagnostics and zero unexpected shell outcomes: it does **not** mean zero non-zero exits. Eight runs exit 1 by design — blocks 2 and 7 in each shell hit the expected lookup guard in an empty per-block store, and blocks 4 and 9 in each shell hit the expected `from-session` placeholder. The harness scans every run's combined stdout and stderr for `command not found`, `unmatched`, `parse error`, and `unexpected argument`; none appeared in any run. In particular there is no `zsh: command not found: #` anywhere.

A control case confirms the harness exercises the hazard: a block containing a single comment, pasted the same way into the same stock zsh, produces exactly the predicted failure — `zsh: command not found: #` followed by the block body still running. And the stock interactive zsh really does have the option off: `zsh -f -i -c 'print -r -- "INTERACTIVE_COMMENTS=${options[interactivecomments]:-unset}"'` prints `INTERACTIVE_COMMENTS=off`. The eight `rc=1` results are exactly the expected ones: blocks 2 and 7 in both shells are the title-lookup guards firing in an empty per-block store, and blocks 4 and 9 in both shells are the `from-session` placeholder demonstrations.

**No live replay was executed in any run.** In the harness copy only, every non-dry `replay` — in both primary validation flows and in the lookup-bound check — was replaced by an `echo TRACE_NON_DRY_REPLAY` line. The docs keep the real command.

The claim is scoped to shell parseability and shell comment diagnostics. Binary-level `No such file` noise from the empty-`XDG` `sessions list` probe is **not** claimed to be absent; what was verified is that the run produced no SHELL parse error and no shell comment diagnostic.

### Guard behaviour

Verified against v1.21.22 with a probe procedure, run with `--dry-run` only, so no `rm` was executed. The shipped allowlist contains exactly four entries: `rm -rf /tmp/`, `rm -rf /var/tmp/`, `rm -fr /tmp/`, `rm -fr /var/tmp/`.

The exemption is a **substring match over the whole raw command text of a step**. It is not anchored to the start of the step, it is not a path resolution, and it is not a per-path judgement.

| Command | Result | Reason |
|---|---|---|
| `rm -rf /tmp/x` | allowed | allowlist entry `rm -rf /tmp/` matches |
| `rm -rf /var/tmp/x` | allowed | allowlist entry `rm -rf /var/tmp/` matches |
| `rm -fr /tmp/x` | allowed | allowlist entry `rm -fr /tmp/` matches |
| `rm -fr /var/tmp/x` | allowed | allowlist entry `rm -fr /var/tmp/` matches |
| `rm -rf /tmp/x && git reset --hard` | **allowed** | the whole step is exempt, so the chained `git reset --hard` is never examined |
| `rm -rf /tmp/x; git push --force` | **allowed** | the whole step is exempt, so the chained `git push --force` is never examined |
| `echo hi && rm -rf /tmp/x` | **allowed** | the allowlisted string appears after the leading `echo hi`; a match anywhere is enough |
| `git reset --hard && rm -rf /tmp/x` | **allowed** | the allowlisted string appears later in the step; the match short-circuits the earlier destructive command |
| `echo "rm -rf /tmp/"` | **allowed** | a mere *mention* of the allowlisted string exempts the whole step |
| `echo "rm -rf /tmp/" && git reset --hard` | **allowed** | the mention short-circuits every later check |
| `rm -rf /tmp/../etc/x` | **allowed** | the text contains `rm -rf /tmp/`; the path is never resolved |
| `rm -rf /tmp` | **blocked** | no trailing `/`, so no allowlist entry matches |
| `rm -rf /tmpX` | **blocked** | not an allowlist entry |
| `rm -rf ./build` | **blocked** | block pattern `rm -rf` |
| `rm -rf relative/path` | **blocked** | block pattern `rm -rf` |
| `rm -rf /opt/tmp/y` | **blocked** | the text contains no allowlist entry |
| `git reset --hard` | **blocked** | block pattern |
| `git push --force` | **blocked** | block pattern |
| `mkfs.ext4 /dev/sda` | **blocked** | block pattern |

The non-leading rows are what separate a match-anywhere guard from a prefix-anchored one: a prefix-anchored guard would block `echo hi && rm -rf /tmp/x` and `git reset --hard && rm -rf /tmp/x`, and would block the `echo` rows as well. The shipped guard allows all four, and each of those four `echo`/non-leading controls was executed.

The **comment** case is different: no control was executed for it, so no verified row exists. The claim that a mention inside a comment exempts the step is inferred from the same raw-substring matching semantics that the executed `echo` controls demonstrate — a comment contributes characters to the step's command text just as an `echo` argument does. It is a reasoned inference, not an independently verified row.

**Verified blocked patterns** are `rm -rf`, `git reset --hard`, `git push --force`, and `mkfs`. The published lists are marked explicitly non-exhaustive, because only these four were independently verified in this work.

**`sudo` is deliberately not named as a blocked pattern.** It was not independently verified, and the guard has a separate stage for suspicious or sandbox-elevated commands that is distinct from the destructive-command block list; conflating the two would overstate what was checked.

The shipped reason strings are quoted verbatim by the CLI: `Blocked: 'git reset --hard' discards all uncommitted changes. Use 'git stash' to save changes first, or 'git reset --soft' to keep changes staged.`, `Blocked: 'git push --force' overwrites remote history and can destroy collaborators' work. Use 'git push --force-with-lease' for a safer alternative.`, `Blocked: 'mkfs' creates a new filesystem, destroying all existing data on the target device.`, and `Blocked: 'rm -rf' recursively removes files without confirmation. Verify the target path carefully or use 'trash' instead.`

### Health statuses

`learn procedure health` renders a fixed-width table keyed by procedure UUID with the columns `ID STATUS RATE RUNS DISABLED`:

```
ID                                     STATUS       RATE     RUNS   DISABLED
-------------------------------------------------------------------------
8a487bbd-6f5e-4829-963e-2d1e5afe0840   Healthy      100     % 8      no
52691f69-868f-4093-a5be-d73596c1429c   Healthy      73      % 11     no
c821d14e-dbfd-482b-95a9-7948f35943f2   Critical     0       % 10     yes
63ed7755-8829-4566-b880-5701871765e9   Insufficient 0       % 0      no

1 procedure(s) auto-disabled due to critical failure rate.
```

There are four statuses: `Healthy` at 70% success or better, `Degraded` at 30% or more but below 70%, `Critical` below 30%, and `Insufficient` when there is not yet enough execution data to score the procedure. A `Critical` procedure with 5 or more recorded runs is auto-disabled. The documented sample lists `Healthy`, `Critical`, and `Insufficient` rows only, which is a subset of the real statuses rather than the complete set. The auto-disable threshold was confirmed: a procedure with four recorded failures reports `Critical` but is not yet disabled; the same procedure reports `Critical` and `DISABLED yes` once a fifth run is recorded.

The real CLI pads each row with trailing spaces. Those trailing spaces were stripped from the documented sample so `git diff --check` stays clean; the visible column layout, the separator rule, and every value are unchanged.

### Lookup bound

`learn procedure list` defaults to `--recent 10`. A target procedure `Deploy staging` was created, then 12 newer procedures were created after it. The default-bound title lookup returns **nothing**; `--recent 1000` resolves the target correctly, and the resolved UUID matches the one `record` printed (`ce59b7da-fe21-4ef9-92a5-e405a4b4d7ac`). The harness copy of the documented block (with the non-dry replay replaced by `echo TRACE_NON_DRY_REPLAY`) was then executed against this 13-procedure store in both shells; it resolved the target and dry-ran it, with the same complete transcript in each.

### Parent-shell survival

A bare (non-subshell) guard terminates the reader's parent shell: the guard prints its message and exits with status 1, taking the enclosing shell with it. With the subshell form used in the docs, the guard fails and the parent shell survives in **both** bash and interactive zsh. The test block has the same shape as the release post's replay block — same subshell, same guard, and comment-free — with a single extra `echo` line so the surviving parent shell is observable; it was executed against a store with no `Deploy staging` procedure so that the guard actually fires. Both shells print `could not find procedure 'Deploy staging'` then `PARENT SHELL STILL ALIVE rc=1`, and the outer shell's exit status is `0`.

Empty-id handling was also confirmed at the CLI boundary, so an empty id can never be silently accepted: `learn procedure add-step "" "echo hi"` gives `Error: Procedure '' not found` and `learn procedure replay "" --dry-run` gives `Procedure '' not found.`, both exiting 1.

### CLI surface

`learn procedure --help` against the 1.21.22 binary reports `Manage captured procedures (recorded command sequences)` and `Usage: terraphim-agent learn procedure <COMMAND>`, with the subcommands `list`, `show`, `record`, `add-step`, `success`, `failure`, `replay`, `health`, `enable`, `disable`, `from-session`, `help`. The signatures confirmed from `--help`:

| Command | Signature |
|---|---|
| `record` | `record [OPTIONS] <TITLE>` with `--description <DESCRIPTION>` |
| `add-step` | `add-step [OPTIONS] <ID> <COMMAND>` with `--precondition`, `--postcondition` |
| `replay` | `replay [OPTIONS] <ID>` with `--dry-run` |
| `list` | `list [OPTIONS]` with `--recent <RECENT>` (default 10) |
| `from-session` | `from-session [OPTIONS] <SESSION_ID>` with `--title <TITLE>` |
| `learn correct` | `correct --correction <CORRECTION> <ID>` |

Observed output formats used by the documented idioms: `record` prints `Created procedure: <uuid>`; `list` prints a `Procedures (3 of 3):` header followed by `  [<uuid>] <Title> -- N steps, confidence 0% (0/0)` lines; `add-step` prints `Added step 1 to procedure '<uuid>'.` and `Added step 2 to procedure '<uuid>'.`

### Hard-coded id audit

`deploy-staging-01`, `deploy-01`, `migrate-db-02`, and `old-deploy-03` all grep to **0** across `docs/src/blog/`. Zero hard-coded ids remain in either post, including the illustrative health sample, which is keyed by real UUIDs.

### Block structure

Every fenced `bash` block in both posts was parsed out and checked. All eleven blocks contain **zero** `#` characters — no comment lines and no inline comments. The blocks, identified by the command they contain: release blk1 record + add-step, blk2 lookup + replay, blk3 health, blk4 from-session, blk5 sessions list; reddit blk1 record + add-step, blk2 lookup + replay, blk3 health, blk4 from-session, blk5 CLI examples, blk6 standalone id lookup. Each reports `full-line-# : 0` and `any-# : 0`. No `setopt` or `interactivecomments` string remains in either post.

### mdBook scope

`docs/src/SUMMARY.md` lists the release post but **not** `blog/reddit-announcement.md`. mdBook therefore never emits the reddit post. A successful mdBook build validates only the release post's fences and rendering; the reddit post was verified separately.

Fence balance, parsed structurally: release 14 markers = 7 blocks = 7 pairs; reddit 12 markers = 6 blocks = 6 pairs.

Inventory of `terraphim-agent` mentions in the reddit post, counting **both code-block occurrences and prose mentions**: `learn procedure add-step` x4, `learn procedure replay` x3, `learn procedure record` x2, `learn procedure list` x2, `learn procedure health` x2, `learn procedure from-session` x2, `sessions list` x2, `learn query` x1, `learn list` x1, `learn correct` x1.

Two entries are not executable code and need their kind spelled out. **`sessions list` x2** is prose-only in this post: it appears twice in prose, once as the pointer to a real session id after the `from-session` placeholder and once in the CLI-examples prose, and it is never written as a command in a code block here. The executable `terraphim-agent sessions list` block lives in the release post. **`learn list` x1** is likewise prose-only: it appears solely in the sentence that tells the reader where to obtain a real learning id, and it is never written as an executable command. Every other entry above is an executable invocation in a code block.

### Check summary

| Check | Command | Result |
|---|---|---|
| `#` in any bash block | fenced-block extract, per block | **0** in all 11 blocks |
| `setopt` in either post | `grep -rn "setopt\|interactivecomments"` | **no output** |
| Real bracketed paste, zsh | `tmux paste-buffer -p` into fresh `zsh -f -i` | 11/11 as expected, **0 failures** (zero unexpected diagnostics/outcomes; blocks 2, 7, 4, 9 exit 1 by design) |
| Real bracketed paste, bash | `tmux paste-buffer -p` into fresh `bash --noprofile --norc` | 11/11 as expected, **0 failures** (zero unexpected diagnostics/outcomes; blocks 2, 7, 4, 9 exit 1 by design) |
| Shell diagnostics | scan of every run's stdout+stderr | no `command not found` / `unmatched` / `parse error` / `unexpected argument` in **22/22** runs |
| Binary `No such file` noise | scan of every run's stdout+stderr | present in the empty-`XDG` `sessions list` runs; **not** claimed absent |
| Non-dry replay | harness instrumentation | **not executed in any flow**; every non-dry `replay` replaced by `echo TRACE` in the harness copy |
| Guard dry-run controls | probe procedure, `--dry-run` only | all controls matched the documented behaviour, no real `rm` executed |
| Non-leading match-anywhere controls | `echo hi && rm -rf /tmp/x`, `git reset --hard && rm -rf /tmp/x`, `echo "rm -rf /tmp/"`, `echo "rm -rf /tmp/" && git reset --hard` | all **allowed**; all four executed |
| Comment-mention case | no control executed | **not verified**; inferred from the raw-substring matching semantics the executed `echo` controls demonstrate |
| Old namespace form | `grep -ohF 'terraphim-agent procedure'` | **0** |
| New namespace form | `grep -ohF 'terraphim-agent learn procedure'` | **23** |
| Per-file new form | `grep -cF 'terraphim-agent learn procedure'` | release **8**, reddit **15** |
| Malformed hybrids | `grep -rnF 'learn learn'`, `grep -rnF 'learn procedure procedure'` | **0**, **0** |
| Reddit fences | fence-marker parse | **12 markers = 6 blocks = 6 pairs** |
| Release fences | fence-marker parse | **14 markers = 7 blocks = 7 pairs** |
| `sudo` named as blocked | scan of the guard prose | **not** named |
| Placeholder labelling | scan of the two placeholder sites | labelled in prose only; no shell comment |
| Trailing whitespace | `grep -c '[[:space:]]$'` per file | **0** in all three files |
| Whitespace | `git diff --check` + `git diff --no-index /dev/null <note>` | **no output**, exit 0 |
| mdBook | `mdbook build` | **exit 0** (2 pre-existing warnings: invalid `paths` in `book.toml`, and optional `mdbook-linkcheck` not installed; both are present at baseline) |

## Guard semantics as published

All three published guard paragraphs describe the same behaviour:

- Destructive commands are blocked automatically, **for example** `rm -rf`, `git reset --hard`, `git push --force`, and `mkfs`. The list is explicitly non-exhaustive.
- The temporary-directory exemption is **not** a per-path judgement: it is a raw-text match. If an allowlisted string such as `rm -rf /tmp/`, `rm -rf /var/tmp/`, or one of the corresponding `rm -fr` forms appears **anywhere** in a step's command text, that whole step is exempt and every later check is short-circuited.
- The match is purely lexical: it looks at the characters typed and never resolves the path on disk. `rm -rf /tmp/../etc/x` counts as a temporary path.
- A trailing destructive command in the same step is never examined, so `rm -rf /tmp/ && git reset --hard` slips through as a whole.
- Because the test is on raw text, a mere mention is enough: an `echo` or a comment containing `rm -rf /tmp/` exempts the entire step.
- On any step failure, replay stops.

The published posts do not claim a whitespace bypass, and do not describe `sudo` as blocked. The matching weaknesses are tracked as **terraphim-clients#462**. The `echo` mention cases are executed controls; the comment-mention case is a reasoned inference from the same matching semantics, not an independently verified row.

## Risks and non-goals

| Risk | Mitigation |
|---|---|
| Over-replacement of the word `procedure` in prose | Only the full literal prefix `terraphim-agent procedure` was targeted; prose occurrences of the bare word are untouched. |
| Partial replacement leaving a broken prefix | Fixed-string grep counts confirm 0 old forms and 23 new forms, and 0 malformed hybrids. |
| Documented ids that cannot exist | All procedure ids are captured at runtime from `Created procedure:` output or recovered via `learn procedure list --recent 1000` by exact title. No hard-coded ids remain. |
| A reader believes a placeholder works | `ses_abc123` and `"<id>"` are labelled as placeholders, with the failing exit behaviour stated and the command for obtaining real ids given. |
| A reader's shell is closed by a failed guard | Every dependent flow is wrapped in a subshell and the one non-aborting lookup uses `if/else`; verified that the parent shell survives a failed guard in both bash and interactive zsh. |
| A lookup misses an older procedure | All title lookups use `--recent 1000`; verified against a target with 12 newer procedures, where the default lookup returns nothing. |
| The health sample implies a layout the CLI does not produce | The sample was replaced with observed output; identical modulo stripped right-padding. |
| An unverified pattern is named as blocked | The named blocked patterns are restricted to the four that were independently verified. `sudo` is not named. |
| The guard exemption is described as anchored to the start of a step | The verified behaviour is a substring match over the whole raw command text. All three published occurrences say so, and the evidence table includes the non-leading controls. |
| The two validation flows are conflated | The shared-store flow and the bracketed-paste flow are reported separately, each exit code attributed to the flow that produced it. |
| A pasted block breaks under an interactive zsh | Every comment was removed from the blocks, so the blocks contain only executable shell syntax. All 11 blocks were validated by a real bracketed paste into a fresh `zsh -f -i` and into a fresh `bash --noprofile --norc`, one session per block: 22 runs, 0 failures, where "0 failures" means zero unexpected shell diagnostics and zero unexpected shell outcomes, not zero non-zero exits. |
| A comment in a pasted block executes a command | All comments were removed and their content moved into the surrounding prose, so the hazard is structurally impossible. |
| Broken markdown / code fences | Code block structure is unchanged; mdBook build succeeds, and the reddit post's fences were checked separately because it is not in `SUMMARY.md`. |
| Doc/CLI drift re-emerging | The CLI `--help` output and the observed stdout formats of `record`, `list`, `add-step`, `health`, and `replay` are captured above; any future rename must be re-verified the same way. |
| The two posts overstate shell coverage | Coverage claims are narrowed to the tested shells — bash and zsh, including stock interactive zsh. |
| The v1.12 ship claim is read as a v1.12 validation | Both posts state that the examples were validated against v1.21.22, and the v1.12 footer is framed as the release that first shipped the feature. |

## Result

The two announcement posts document the correct invocation form, and the documented procedure lifecycle is executable end to end: `record` yields a UUID, `add-step` attaches steps to that UUID, `replay --dry-run` previews them, `health` reports on them, and a lost id can be recovered by title from a bounded-but-sufficient `--recent 1000` listing.

The health report sample shows the real `ID STATUS RATE RUNS DISABLED` layout keyed by UUID. The copy/paste blocks no longer terminate the reader's parent shell on a failed guard, and they are comment-free, so they parse identically in bash and in a stock interactive zsh with interactive comments disabled. This was validated by a real bracketed paste into a fresh shell per block, in both shells: 22 runs, 0 failures (zero unexpected shell diagnostics and zero unexpected shell outcomes; eight runs exit 1 by design), and no shell diagnostic in any run. `from-session` and `learn correct` remain input-dependent by nature — they need ids that exist on the reader's machine — and are labelled as such rather than presented as copy/paste-runnable commands.

The guard prose matches the shipped behaviour and is explicitly non-exhaustive. `sudo` is not claimed to be blocked. The exemption is described accurately as a whole-step, lexical raw-text match that is not anchored to the start of the step.

Every claim in this note is scoped to **terraphim-agent v1.21.22**. The v1.12 CLI surface was not verified, and the release post's v1.12 reference is a historical ship claim only.

No source code was modified.

## Follow-up

**One follow-up remains, and it is product debt rather than documentation work: terraphim-clients#462 — guard path traversal, whole-step exemption, and matching weaknesses.** The `rm -rf` allowlist matches the raw command text lexically, with no path resolution and no anchoring to the start of the step. Three consequences follow, all reproduced in the guard table above:

1. `rm -rf /tmp/../etc/x` is treated as a temporary path and is not blocked, even though it resolves outside `/tmp`.
2. The exemption applies to the entire step, so a step containing an allowlisted string is exempt even when it also contains a destructive command.
3. The match is on raw text, so the allowance is sensitive to how the command is written.

Resolving the path before deciding would close the traversal half of the gap, evaluating the guard per command rather than per step would close the whole-step half, and normalising the command text before matching would close the matching half. All three change CLI behaviour, so they are out of scope for this documentation-only change.

The documentation side of the remediation is complete. The posts describe the behaviour the binary actually has today, including the weaknesses above, rather than the behaviour it arguably should have. That is the deliberate choice: the published examples are reproducible against the shipped CLI, and the gap is tracked where it can actually be fixed.
