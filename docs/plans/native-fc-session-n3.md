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
