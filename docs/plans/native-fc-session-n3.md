# N3 — persistent interactive execution, isolated kg-agents canary

Extends [N1/N2](design-native-fc-session.md). 2026-12-17. Question: does an existing management API preserve a shell on the warmed image? Inspection at laptop source b3f65fd (not a deployed binary identification):

- `fcctl-web/src/main.rs:259` registers authenticated `/ws/:vm_id`. `websocket/mod.rs:145,262–335` dispatches each command to a new SSH child and even returns simulated success on some transport failures. Not a CI proof.
- `api/routes.rs:77` merges `POST /api/llm/execute`. `api/llm.rs:77–168,261,400` can select another VM and starts a new SSH process. A VM ID or `SessionVmMapper` login mapping is not a persistent shell. `fcctl/src/commands/vm.rs:396` starts an interactive SSH console; our guest has no network or SSH. `fcctl-repl` serial framing is reusable, but its blocking core read is not a watchdog.

## Isolated contract

Keep the installed runner, existing loopback fcctl-compatible route and strict per-task VM validation. Reuse warmed layers and existing lock, storage and shutdown checks. No live server, arbitrary shell input, credential, dependency install, mounted-disk checkpoint or retry. Add a bounded headless serial session in the REPL crate, using the N1 status parser. Start a Firecracker child per task with pipes and fixed command protocol. Validate readiness, monotonically ordered build then test (or deliberate injection), matching completion, in-memory shell state and boot ID, clean shutdown and process exit. Limit time and bytes; uncertain completion aborts and reaps the VMM. Run offline framing and failure tests before the real guest. Reject missing cache. Only use scratch clones.

Compare three alternating pairs of identical successful build/test jobs (fresh VM per command vs persistent VM per task); record first/second step and runner medians including teardown, not polling. Require 11 passes, only member compiled at build, no second compile, distinct boots per task. Separately require real exit 101, no false success. Roll back by omitting the opt-in launcher. Production and N4 remain gated. Existing N2 stopped-disk recovery remains a separate benchmark.

## Run and interpret

Both fx task reviewers approved this isolated gate, quick 4/4/5 and deep 4/4/4 (semantic/pragmatic/syntactic). No approval for live activation. Run `bash run-kg-session.sh` in `terraphim-ai/infrastructure/firecracker-rust-ci/` with sibling `firecracker-rust-github` or set `FCCTL_REPL_DIR` to the crate. The launcher transfers only source files to temporary storage. It compiles the example directly against the std-only `headless.rs` and `serial_frame.rs` modules. No image rebuild or login is needed. `kg_session.py` binds the owned console to the runner's ordered task callbacks. No requests are sent to production fcctl-web. The CLI example expects a trusted `vm.json` in its private working directory; it is not a general shell service.

Each phase uses a new random nonce, a 1 MiB output limit and a 120 s command deadline (12 s readiness, 10 s shutdown, separate parent watchdog). PID 1 keeps `previous` across commands; individual commands run in subshells. No promise of arbitrary exported variables across phases. A fresh control VM uses the same guest and previously built private work disk, but starts with `previous=none`. Persistent tests require `previous=build` and the same kernel boot ID. Clean shutdown requires both unmounts, KG_STOPPED, VMM exit 0 and offline filesystem check. This is a disk-only test workload, not a VM snapshot. A serial transport error terminates the owned child; no fallback or replay.

Execution evidence (local `runner-checkpoints-kg-session.json`) · 3 pairs, seven tasks, ten unique guest boots. Linux infrastructure tests 19/19; Rust framing and headless tests 12/12, including blocked writes, silent guests, overlong output, malformed status and reap. `bash run-kg-session.sh` returned 0. Runner task duration excludes polling between tasks and includes both callbacks; per-phase measurements include applicable startup, shutdown and disk checks. Median seconds:

| Measurement | Fresh | Persistent | Reduction |
|---|---:|---:|---:|
| Build | 3.22271 | 2.94396 | 8.6% |
| Test | 0.76750 | 0.36923 | 51.9% |
| Runner task | 4.03234 | 3.44035 | 14.7% |

Every successful test phase reused the build, with 11 passes and no compilation. Separately the same-boot corruption case failed once with 101 and was not retried. Each pair favoured persistence, but only three pairs: indicative, not an SLA. The saved JSON matched the persistent inode (0600); cached layers, sources, fixture, kernel and runner matched the previous pilot. Base cache 989 MiB, no session scratch left. Existing N2 remains the rollback option when work disk checkpoints are needed. Before combining the modes, require an explicit guest quiescence protocol and verify drive identity on restore; never rename an active backing disk.


## Combined persistent build and stopped recovery drill

Use the matching `task/fc-runner-checkpoints` branches, Firecracker example revision `55a8e9d` or compatible. In `infrastructure/firecracker-rust-ci` run `bash run-kg-session.sh --barrier` (set `FCCTL_CORE_DIR` and `FCCTL_REPL_DIR` if not sibling checkouts). Compare `bash run-kg-recovery.sh --native`. Keep raw JSON local. These are trusted, host-specific, networkless experiments, not a production executor.

1. Use warmed disks under the JSON lock, writeback cache with synchronous I/O on the private work drive, and a private Firecracker API socket. Build once. PID 1 leaves `/work`, syncs, unmounts it, verifies mountinfo and waits. A nonce-qualified result is mandatory.
2. The Rust example pauses via `PATCH /vm`, verifies `Paused` via `GET /` and starts no further work while the host clones. The ten-second deadline includes confirmation, waiting for resume and the resume transition. An error ends the session. Host fsyncs, reflinks without fallback, checks unchanged backing inode, freezes the clone and verifies filesystem, compiled marker and fixture. This isolated capture is separate from the stopped-only Rust disk primitive.
3. Resume must confirm `Running`, remount the same disk, and verify both boot ID and shell state before injecting the expected failure. Never replace an attached disk. Require Cargo 101, changed fixture, clean stop, VMM exit and filesystem check. Only then use the Rust atomic restore and start a test-only task with a distinct boot ID. The harness still schedules the retry.

Each of two runs passed all three injected failures and six total test-only retries passed 11 tests each without compilation. Median seconds by run, excluding inter-task polling:

| Mode | Initial | Retry | Active | Barrier including verification |
|---|---:|---:|---:|---:|
| Persistent A | 4.4443 | 1.2278 | 5.6529 | 0.2379 |
| Stopped restore | 4.7437 | 1.0939 | 5.8703 | n/a |
| Persistent B | 4.0892 | 1.2460 | 5.3352 | 0.2441 |
| Full replay control | 4.5645 | 4.7717 | 9.1264 | n/a |

Persistence traded a shorter initial phase for a slower retry in both samples. These were separate runs with different guest protocols, not a controlled estimate of the cost of pausing. Retain the stopped baseline. No live Gitea, RAM snapshot, cross-job reuse or runner-owned retry is demonstrated.
