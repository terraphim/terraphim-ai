# Native checkpoint sessions · phased design and test contract

2026-12-17 · fx · input: research-native-fc-session.md, design-runner-checkpoints.md. Goal: one reliable command outcome and one reusable stopped-disk checkpoint primitive. CI owners decide eligible retries; fcctl supplies mechanics. No new daemon. First two increments independently reversible. General trace markers below refer to user goals, not an external ticket.

## N1 — serial correctness (Firecracker REPL)

- First write shell regressions. Add private std-only framing module under fcctl-repl/src. Unique UUID v4 per invocation, POSIX single-quoted eval in current shell (preserve cd/export and comments), printf with original `$?` in the same submission. Newline before anchored completion line, strip only framing delimiter; retain merged output including numeric lines and command prefixes. Exclude exact wire echo. Parse only canonical decimal 0..255 for this nonce, complete LF/CRLF line, reject malformed/missing. No second status command. End-of-shell/exec without completion cannot succeed. No authentication guarantee for hostile shell.
- Add SerialExecutor::execute_with_status returning exact code plus merged output on completion; retain existing execute tuple for Session, only zero succeeds. Unknown completion maps to failure, not transport retry. Do not change SSH, snapshot defaults or historical schema. Existing blocking read limits timeout; externally bound tests, do not activate for CI until asynchronous bounded reads and no implicit retries on transport errors are proven.
- Tests: real sh/bash exit 0, 1, 101, quote, multiline, comments, state, no final newline, echoed wire, stale/malformed/partial line, shell exit. std rustc tests plus offline Cargo where possible. Rollback: disable serial use if regression; never rely on old success classification.

## N2 — stopped disk primitive (fcctl-core + isolated test driver)

- Linux only, std Rust module `snapshot/disk.rs`. Caller holds existing JSON inode lock (user requirement, swapping inode would defeat exclusion); exclusive private scratch dir, no concurrent writers or guest. Capture regular non-link live disk only after clean guest shutdown, verified build exit 0 and filesystem check. Reject stale destinations. Use GNU cp --reflink=always (no fallback), freeze 0400; never write seed. Restore from verified immutable checkpoint to fresh adjacent clone 0600 then atomic rename over private failed disk only after success. Reject links, aliases, bad modes, missing files, wrong size. Fail closed, no resume after error. Private temporary directory owns cleanup. Not crash-durable or cross-job.
- Test CLI driver compiled directly from same module via rustc inside lock, only fixed filenames under pilot temp. Add opt-in launcher mode; keep Python baseline. Harness verifies checkpoint identity before restore; eligible only observed injected test failure exit 101 + changed fixture + expected retry order. No other code, unknown outcome or second failure qualifies. Driver supplies disk mechanics, Python still schedules retry. No claim of runner-owned recovery.
- Tests before integration: synthetic Btrfs isolation, stale target, immutable source, invalid restore leaves failed disk intact. Then `bash run-kg-recovery.sh --native` three alternating pairs, same label and networkless warmed layers. Require cache hits, clean guest, 101 then 11 passes, no recompile on restore, base identities unchanged, lock evidence matches and scratch removed. Compare median retry, active, polling, capture and reset with current replay and prior Python, flag >10% regression vs historical retry; three pairs indicative only. Preserve 8 GiB peak, 128 GiB post-peak free, 8 GiB unallocated, 3 GiB metadata free, reserve unused, metadata growth <256 MiB. Rollback: omit flag. No production edits.

## Runner and storage decisions

Use the existing native Gitea and GitHub Actions runners for job delivery. No webhook integration or new event listener is required. The [N4 synthetic GitHub proof](native-fc-session-n4.md) verifies the shared executor, not delivery through the installed runner. Next, exercise the same checkpoint lifecycle from a job on each native runner using the N5 CLI.

The 8 GiB peak scratch budget is a pilot default, not a Btrfs or Firecracker limit. Keep it while workloads fit. If a workload needs more, estimate peak allocation, check the host under the local JSON lock, then amend the budget in `kg_base.py`, `checkpoint_preflight.py` and the admission tests together. Raising that budget does not lower the separate 8 GiB unallocated-space floor, the post-peak free-space floor or metadata and reserve safeguards.

## Follow-on gates (not activated by N1/N2)

1. N3 headless session: separate structured exit/unknown from transport errors for SSH and bounded serial, no implicit replay; opt-in persistent networkless /kg-step guest with watchdog and command allowlist. Compare two commands on same VM; on stop, flush and unmount before disk capture. A running ext4 clone alone is not a checkpoint.
2. N4 runner owner: add versioned capability on fcctl-web tied to exact VM/session lease; reject fallback VM, missing ID, environment mismatch or expired lease. Shared WorkflowExecutor checkpoints only explicit successful run steps; at most one opt-in idempotent retry, preserve failure logs. Dedicated terraphim-fc-canary only; test same task, no duplicate build or host path, GitHub and Gitea defaults unchanged. Pilot first with kg-agents, never production by default.
3. N5 CLI: reconcile task/10 JSON branch, machine-readable exec and checkpoint operations over same API, distinguish CLI transport error from guest exit. Require CLI parity test and interactive rollback history. Only then consider terraphim-build dispatch.
4. N6 optional memory: pause/quiesce, save all disk generations and RAM/state together, resume source on abort, load into fresh VMM with matching kernel and devices. Require RAM-only sentinel, disk sentinel, failure injection and storage admission before comparing persistent and RAM arms. Otherwise stay disk-only.

## Avoid at all cost / traceability

- False success or splitting a workflow script into unsafe shell-line retries [N1, N4].
- Reinstalling dependencies or fallback full copies [N2].
- Treating a mock protocol as live Gitea, or automatic retry as safe by default [N4].
- Renaming JSON lock, remote storage, live service changes or unrelated workloads [General/out of scope].

Open: laptop blocking serial behavior, real lease API and live canary approval belong to N3–N6; owner runner maintainers. Optional augmentation skipped: unavailable JSM. Review scope N1/N2 only.

## Execution record · 2026-12-17

[Acceptance contract](../specs/ops/native-fc-session.spec.md) · raw results (local `runner-checkpoints-kg-native.json`) · Python reference (local `runner-checkpoints-kg-recovery.json`)

N1 implemented `SerialOutcome::{Completed,Unknown}` and retained legacy tuple adapter. Real sh/bash, echo and malformed status tests passed; not exercised through a running guest console. N2 exports `fcctl_core::snapshot::disk` on Linux. The opt-in test binary compiles the module directly, not the entire crate. Only capture and restore use this Rust driver. The runner fixture, guest launch, guard, identity checks, task selection and injected failure remain Python/shell. No new network path.

Three alternating pairs on linux-laptop-gpu, medians in seconds:

| Path | Initial | Retry | Active | Incl. polling | Capture | Reset |
|---|---:|---:|---:|---:|---:|---:|
| Replay | 4.2375 | 4.5588 | 8.7963 | 11.8027 | — | 0.0183 |
| Rust disk restore | 2.4987 | 1.0016 | 3.5003 | 6.5055 | 0.0050 | 0.0201 |

Retry reduction 78.0% comparing medians (individual pairs 55.1%, 86.7%, 73.9%). Reset was 1.8 ms slower. Prior Python restore 1.2099 s; current retry 17.2% lower, **not** an isolated Rust effect: initial execution also varied 41%, no matched Python-vs-Rust trial. No regression threshold crossed. All six trials reported the intended 101 then success. Both cached layer manifests, source digests, init, kernel and installed runner match prior evidence. Same 0600 lock inode before/after, report matched laptop JSON, only rust and deps retained (989 MiB).

Linux `python3 -B -m unittest test_kg_recovery test_kg_base test_checkpoint_preflight`: 17 passed. `rustc --edition=2021 --test -Cinstrument-coverage` with `--include-ignored` under lock: disk 5 passed and serial frame 3 passed. LLVM line coverage including inline tests: 94.82% disk and 97.35% serial frame, not whole-crate coverage. Standalone driver compiled with `-Dwarnings`. Ruff, rustfmt and shell syntax passed. Local main 8cda251 offline cargo check blocked by unavailable redis 0.26.1 on Mac and in laptop's configured offline mirror. No dependency installation or manifest edits. On linux-laptop-gpu, an isolated archive of b3f65fd with its existing Cargo.lock and all five changed Rust files overlaid passed `cargo check --offline --locked -q -p fcctl-repl --lib --bins` (exit 0, existing dead-code and unused-dependency warnings). This verifies that revision, not the older local main dependency graph.