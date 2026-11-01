# Your AI Agent Has Amnesia. We Fixed That.

Every AI coding agent you use today has the memory of a goldfish. It makes the same mistake at 4pm that you corrected at 9am. It suggests `npm install` after you told it three times that your project uses `bun`. It has no idea that `git push --force` to main got you fired from your last job.

This is not a tooling problem. It is an architecture problem. And we just solved it.

## From Failure Capture to Procedural Memory

Terraphim's learning system started where most do: recording failures. A PostToolUse hook captured every crashed command -- the command itself, exit code, stderr, working directory. Useful, but purely defensive. You could query past failures with `terraphim-agent learn query "npm"` and get back a list of things that went wrong. Better than nothing.

But recording failures is like a pilot who only studies crashes. What about the flights that landed safely? What about the multi-step workflows that actually work -- the ones worth repeating?

The Operational Skill Store turns terraphim-agent from a defensive failure log into a procedural memory system. It records successful workflows, replays them, monitors their health over time, and auto-disables procedures that start failing. The agent does not just remember what went wrong. It remembers what went right, and knows when "right" stops working.

## What It Actually Does

**Record multi-step procedures:**

`record` prints a fresh UUID, so capture it into a shell variable and reuse that
variable for the steps. The whole block below is copy/paste runnable.

The block runs inside a subshell, so a failed guard reports the problem
without closing your shell. It captures the id that `record` prints as
`Created procedure: <uuid>`, and it fails loudly if that id does not come
through.

The block deliberately contains no comments. A stock interactive zsh treats a
`#` line as a command name and fails with `command not found: #`, so a block
that contains comments cannot be pasted safely. Keeping the block comment-free
is what makes it paste cleanly in bash and in a stock interactive zsh.

```bash
(
  set -e

  PROCEDURE_ID=$(terraphim-agent learn procedure record "Deploy staging" \
    --description "Full staging deployment workflow" \
    | sed -n 's/^Created procedure: //p')

  [ -n "$PROCEDURE_ID" ] || { echo "could not read the new procedure id" >&2; exit 1; }

  terraphim-agent learn procedure add-step "$PROCEDURE_ID" \
    "cargo test --workspace" \
    --precondition "all code committed" \
    --postcondition "tests pass"

  terraphim-agent learn procedure add-step "$PROCEDURE_ID" \
    "cargo build --release" \
    --postcondition "binary exists at target/release/"
)
```

Each procedure is a sequence of ordered steps with optional preconditions and postconditions. Not a shell script -- a structured, queryable, annotatable artifact.

**Replay with safety guards:**

The replay below is a separate copy/paste block, so it cannot see the
`$PROCEDURE_ID` from the block above. Recover the id by exact title first.
The block runs in a subshell, so a failed guard reports the problem without
closing your shell. It lists with `--recent 1000` because the default listing
shows only the 10 most recent procedures. It previews the steps first with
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

Replay executes steps in order. Destructive commands are blocked
automatically -- for example `rm -rf`, `git reset --hard`, `git push --force`,
and `mkfs`. The list of blocked patterns is not exhaustive; these are the
examples that were verified against the shipped CLI.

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
replay stops. No "continuing past the point where the database got deleted."

**Self-healing through health monitoring:**

```bash
terraphim-agent learn procedure health
```

Every replay records success or failure against the procedure's confidence metrics. The health monitor computes a score from the ratio. Procedures with scores below 0.3 over 5+ executions are auto-disabled. You get a report keyed by procedure id:

```
ID                                     STATUS       RATE     RUNS   DISABLED
-------------------------------------------------------------------------
8a487bbd-6f5e-4829-963e-2d1e5afe0840   Healthy      100     % 8      no
52691f69-868f-4093-a5be-d73596c1429c   Healthy      73      % 11     no
c821d14e-dbfd-482b-95a9-7948f35943f2   Critical     0       % 10     yes
63ed7755-8829-4566-b880-5701871765e9   Insufficient 0       % 0      no

1 procedure(s) auto-disabled due to critical failure rate.
```

The `ID` column holds the same UUID that `record` printed, and `DISABLED`
flips to `yes` once the monitor auto-disables a procedure. `RATE` is the
success percentage; the `RUNS` column is the number of recorded executions.
`STATUS` is `Healthy` at 70% success or better, `Degraded` at 30% or more but
below 70%, and `Critical` below 30%. A `Critical` procedure with 5 or more
recorded runs is auto-disabled. `Insufficient` means there is not yet enough
execution data to score the procedure.

No human intervention required. The system notices when a procedure stops working and takes it out of rotation.

**Capture procedures from session history:**

```bash
terraphim-agent learn procedure from-session ses_abc123 \
  --title "Set up new Rust crate"
```

`ses_abc123` above is a **placeholder**, not a real session -- swap it for an id
from your own machine:

```bash
terraphim-agent sessions list
```

That command shows your session ids.

`from-session` exits non-zero when the session id does not exist, so a failed
lookup is easy to spot.

If you already have a recorded AI coding session (Claude Code, Cursor, Aider), the system extracts successful Bash commands and builds a procedure automatically. Your best sessions become replayable workflows.

## The Knowledge Graph Connection

Every learning and procedure is annotated with entities from Terraphim's knowledge graph via Aho-Corasick automata matching. When you capture a failed `npm install` command, the system matches "npm" against the knowledge graph, finds the synonym mapping to "bun", and surfaces that connection.

The PreToolUse hook uses this same pipeline in real-time. Before a command executes, the hook checks it against known patterns. If you are about to run `npm install` and the knowledge graph has a `bun` synonym mapping, you get a warning before the command fires -- not after it fails.

This is not keyword matching. The Aho-Corasick automaton uses LeftmostLongest matching across the entire thesaurus, built from markdown files in your knowledge graph directory. Adding a new pattern is writing a markdown file:

```markdown
# bun

The preferred JavaScript runtime and package manager.

synonyms:: npm, yarn, pnpm
```

The automaton rebuilds, and every future command gets checked against the new pattern. The thesaurus is loaded once via `OnceLock` and reused across the session -- no repeated filesystem hits.

## The Multi-Hook Pipeline

The system hooks into three points of the AI agent lifecycle:

1. **PreToolUse**: Checks proposed commands against past failures and knowledge graph patterns. "You tried this before and it failed" or "your project uses bun, not npm."
2. **PostToolUse**: Captures failures with full context -- command, exit code, stderr, working directory, timestamp. Automatically redacts secrets before storage.
3. **UserPromptSubmit**: Parses natural language corrections like "use X instead of Y" and stores them as typed corrections (ToolPreference, CodePattern, Naming, WorkflowStep, FactCorrection, StylePreference).

Learnings are ranked by an importance score that weighs severity (how bad was the failure), repetition (how many times has this happened), recency (when did it last occur), and whether a human corrected it (user corrections always rank highest).

## How We Built It

Ten implementation phases, each verified through V-model right-side verification. That means every phase had acceptance criteria defined before coding started, and verification happened against those criteria -- not against "does it compile."

The implementation is about 3,000 lines of new Rust across `terraphim_agent` and `terraphim_types`. Procedures are stored as JSONL for append-friendly persistence. Learnings are individual markdown files with YAML frontmatter for structured metadata.

Feature gating keeps the binary lean. Session auto-capture requires `repl-sessions`. Shared learning (trust-leveled cross-agent knowledge sharing with BM25 deduplication) requires `shared-learning`. The core procedure and learning capture system has zero optional dependencies.

We closed 8 issues and merged 4 PRs across GitHub and Gitea to ship this. Every feature was TDD: test first, implement to pass, verify against the phase's acceptance criteria.

## What Is Next

**Graduated guard patterns.** Right now, destructive commands are binary: blocked or allowed. The next step is confidence-based graduated responses -- warn at medium confidence, block at low confidence, allow at high confidence.

**Agent evolution.** Procedures that consistently succeed should propagate to other agents via shared learning. Procedures that fail should trigger automatic investigation of what changed. The system should not just disable bad procedures -- it should figure out why they went bad.

**Deeper session integration.** Auto-capture from sessions is the start. The goal is continuous procedure refinement: every session that touches a known procedure updates its steps, preconditions, and confidence scores.

## The Bottom Line

AI agents that forget everything between sessions are not agents. They are autocomplete with a chat interface. Real agency requires memory -- not just of what the user said, but of what worked, what failed, and what is currently degrading.

The Operational Skill Store gives terraphim-agent procedural memory. It records, replays, monitors, and self-heals. It is written in Rust, uses zero unsafe code, and the entire learning pipeline adds under 5ms to command execution.

Your AI agent should learn from experience. Now ours does.

---

*The examples in this post were validated against terraphim-agent v1.21.22.*

---

*Terraphim AI is open source. The Operational Skill Store ships with terraphim-agent v1.12. Install with `cargo install terraphim-agent` or build from source at [github.com/terraphim/terraphim-ai](https://github.com/terraphim/terraphim-ai). The v1.12 release is the version that first shipped the feature; the commands shown here were checked against v1.21.22.*
