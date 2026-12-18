# N5–N7: native KG workspace CI on linux-laptop-gpu

This is a second repository runner, not a replacement for the [failure-injection canary](native-fc-gitea-deployment.md). Runner 49 (`linux-laptop-gpu-kg-workspace`) accepts only label `terraphim-fc-workspace`, repository `terraphim/terraphim-kg-agents`, the pilot branch `task/kg-workspace-ci` (or the opt-in shadow below), an operator-pinned local commit and the four ordered `native-ci.yml` commands. The branch changes only workflow routing and timeout. Main, the `terraphim-native` workers and GitHub are unchanged. This is not an arbitrary shell executor or an automatic checkout of unreviewed pushes.

## Lifecycle and failure policy

- `Declare` and `FetchTask` use at most four attempts on transport failures, 408, 429 and selected 5xx, with delays of 1, 2 and 4 seconds. A poll never retries the handler. IDs are deduplicated within a process, not across service restarts. Credentials and RPC bodies stay out of diagnostics. Exhausted polling falls back to systemd restart; no claim of exactly-once delivery.
- Admission checks authenticated Gitea context and bounded YAML. The runner drops the task, including credentials. Only the configured SHA goes to the operator-installed helper. Git object reads are local only. The VM has no NIC and no host home or credentials. A reviewed commit is required; serial output is evidence from a trusted guest, not remote attestation.
- The guest executes `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo build --workspace`, then `cargo test --workspace --lib --no-fail-fast`. It syncs and unmounts the work disk between build and test. The Rust driver pauses Firecracker, takes a Btrfs reflink, resumes and verifies the saved disk before remounting.
- Only a lost test transport permits one stopped-disk restore and a new guest starting directly at test. A completed failure, timeout, partial result marker or invalid response is terminal. A torn progress line requires a confirmed killed child. The driver does not replay the build. A real negative fixture and a killed test VM are separate operator tests, not part of normal jobs.
- A successful task requires the ordered phases, all three member builds, no dependency compilation, three passing library summaries, clean stop, filesystem checks, verified immutable bases, cleanup and acknowledged Gitea logging. The status file is `~/.terraphim-checkpoint-probe.json`; keep it local and never replace the inode. Lock contention fails closed. Schedule warm-up and heavy operator checks outside the CI window.

## Image boundaries and warm-path rule

**A self-contained build is a requirement independent of speed.** Bake the toolchain, runtime tools, pinned dependency sources and reusable compiler outputs before admitting a job. A faster run that fetches dependencies, silently uses host tools, recompiles missing third-party crates or skips tests does not qualify. Track offline readiness separately from the provider latency gate. A reliable but slower image remains available for opt-in isolated CI; it does not automatically replace native routing.

**Verify once, reuse many times. Revalidate expensive artifacts only when their identity changes. Keep lightweight checks on the execution path.**

| Guest mount | Contents | Ownership and invalidation |
|---|---|---|
| `/` (`vda`, 1.5 GiB) | Linux userspace, Rust and C toolchains, headers, guest scripts | Immutable root, served read-only. The host supplies the pinned kernel separately. Operator provisioning selects the toolchain, not whichever compiler happens to be installed on the host during a later job. |
| `/work` (`vdb`, 4 GiB) | Vendored crates, Cargo configuration, dependency artifacts and project skeleton | Each job gets a writable Btrfs reflink of an immutable seed. Build outputs and marker live here. Quiesce, capture and restore this disk only. |
| `/source` (`vdc`, 32 MiB) | Approved Git tree and operator-pinned lock | New read-only input per job. Copy into `/work/project` for the build. Never publish the job's modified workspace as a dependency seed. |

Sizes are logical. Source-only changes can reuse the pair after revision admission. Manifest/lock or vendor changes require operator provisioning of compatible dependencies; the root can remain. A changed root digest invalidates the dependency key too. The separate Firecracker disk pilot reuses the root toolchain via a derived read-only clone without mounting KG dependencies.

`warm` checks the host toolchain inventory, kernel and full images under the shared lock. It atomically publishes one private `verified-<inputs>.json` in the cache for the matched pair. `run` never calls provisioning or hashes the images. It checks the pinned source and lock, manifests, member binary layout, vendor helper, guest scripts and driver, then checks the receipt, small manifest hashes, owner/modes, link counts and device/inode/size/ctime identities. Kernel and layer identities are rechecked before boot and after cleanup. `validation_ms` measures initial input and receipt validation, not checkout or later guards; `vm_seconds` measures the driver lifecycle. Storage admission and mutable checkpoint checks remain mandatory.

Missing, changed or unsafe state stops execution. Inspect drift before running `warm` again. Host compiler upgrades take effect only through operator provisioning. Do not edit a receipt or auto-adopt replacement disks. This relies on trusted local storage and the operator account, not adversarial same-UID isolation or protection from silent media corruption. The cached receipt is separate from the persistent JSON lock. Keep both local.

## Operator setup

1. Build `cargo build --locked -p terraphim_gitea_runner --bin kg-canary-runner` and test the same target. Build `cargo build -p fcctl-repl --example kg_workspace` in `firecracker-rust` at `b6962d54b9a8512f75f97a9e668fa99ba3aad098`. The laptop trial used reduced offline Cargo manifests containing the same `headless`, `serial_frame`, `kg_api`, disk and example sources.
2. Use mode 0700 directories `~/.local/share/terraphim-kg-workspace` and `~/.local/state/terraphim-kg-workspace`. Install binaries `kg-canary-runner` and `kg_workspace` into the share directory with `kg_workspace.py`, `kg_vendor.py`, `kg_base.py`, `kg_recovery.py`, `kg_runner.py`, `checkpoint_preflight.py`, `kg-session.sh` and `kg-workspace.sh` from `infrastructure/firecracker-rust-ci`. The Linux host needs KVM, Firecracker, the pinned kernel, Arch GCC and header packages, rustup with rustfmt and Clippy, Btrfs and ext4 tools.
3. Provision a local Git object store at `revision/.git` containing the reviewed commit/tree/blobs **without a remote credential**. Set `KG_PINNED_SHA=5735a37c872b93e4075f790e9699e076b7ea54b0` in `pin.env`. The KG checkout ignores `Cargo.lock`; install the reviewed KG lock beside the helper, not Terraphim AI's lock. SHA-256 must match `kg_workspace.LOCK`. No automatic lock regeneration. Review and stage any new revision before moving the pin while the unit is stopped.
4. In the share directory run `python3 -B -s kg_workspace.py warm "$KG_PINNED_SHA"` with the pin exported. This is the only provisioning path: verify cached archives by lock checksum, fetch missing public archives only, archive the exact local webpki Git object, then compile placeholder targets in the offline guest and remove them. The separate `~/.terraphim-kg-workspace` cache keys include toolchain, headers, guest scripts, kernel, manifests, lock and vendor helper. A changed key requires explicit warm-up. The 1.5 GiB root and 4 GiB work disk are sparse. The existing 8 GiB budget and independent headroom checks remain in effect.
5. Run `KG_WORKSPACE=1 ./kg-canary-runner self-test`. Register once from the private state directory using `umask 077` and `KG_WORKSPACE=1` with the repository registration token on stdin. Keep `.runner` private. Install `terraphim-kg-workspace.service` under `~/.config/systemd/user`, then `systemctl --user daemon-reload` and `systemctl --user enable --now terraphim-kg-workspace.service`. Verify runner ID, label and job conclusion via Gitea, not just the systemd state.
6. To stop accepting jobs, wait until idle then `systemctl --user disable --now terraphim-kg-workspace.service`. Retain the private identity for restart. Do not remove the shared JSON lock, stop other runners or overwrite an immutable cache layer.

## Acceptance checklist

Operator: compare each job ID, runner, SHA and timestamps against its own local status before dispatching another job. Require ten consecutive successful jobs, both cache hits, 14 tests, zero restores under normal operation and cleanup. For the separate loss trial, terminate only the trial's verified VMM after `KG_DONE resume 0`; require one restore and 14 tests. For the negative trial use a private, unpushed fixture revision with invalid TOML; require exit 101, one build and no restore. Preserve the original canary as a separate regression check. Do not publish raw reports or identity files.

## Live results (2026-12-17)

[Push 57516](https://git.terraphim.cloud/terraphim/terraphim-kg-agents/actions/runs/57516) and nine independent dispatches through [57525](https://git.terraphim.cloud/terraphim/terraphim-kg-agents/actions/runs/57525) succeeded on runner 49 at the pin above. Jobs 103995–104004 each passed 14 library tests with one shared dependency key, no restore and verified cleanup. Median Gitea duration was 45 s (24–85 s); median helper duration was 42.319 s. The initial cold build took 259.831 s. The isolated VM-loss trial restored once and passed in 54.609 s. Invalid fixture TOML produced exit 101 without retry. These are single-host measurements, not a speedup claim.

## Warm identity verification (2026-12-17)

At the same KG pin, baseline run 57541 took 55.290 s inside the helper. Operator verification reused the existing disks in 23.187 s. Gitea runs 57542–57544 took 42.763, 16.285 and 23.250 s respectively, including 11.786, 12.668 and 4.001 ms of initial cache validation. All three passed 14 tests with both hits, no dependency compilations and clean release. Host load varied: one baseline and three trials do not establish a fixed speedup. Both provider installations retain the previous helper as `kg_workspace.py.pre-identity` for rollback under the shared lock.

## Replacement plan: move jobs before removing listeners (2026-12-17 UTC)

**Decision:** keep disk checkpoints. Start with the ordinary KG `native-ci / build` workload, not an entire host runner. Keep native GitHub/Gitea polling; no webhooks. The replacement target is execution on the host OS, not the laptop itself. This plan does not change registrations, labels, required statuses, deployment credentials or production routing.

### Where the time goes

Five sequential, networkless runs on `linux-laptop-gpu`, KG `5735a37c872b93e4075f790e9699e076b7ea54b0`, helper at `388b30cb8`. All reused both layers, built just the three members, passed 14 tests each, restored zero times and cleaned up. One earlier collector failure had no usable timing and was excluded. Host load average at launch ranged from 14.48 to 27.53 on 16 logical CPUs. Do not infer an unloaded machine's latency from these samples.

| Interval | Median seconds | Min–max seconds |
|---|---:|---:|
| Launch through build request, excluding timed commands (residual, not pure boot) | 0.828 | 0.716–2.560 |
| Copy source | 0.034 | 0.025–0.578 |
| Cargo fmt | 0.532 | 0.495–2.100 |
| Cargo Clippy | 5.206 | 4.832–5.362 |
| Cargo build | 5.721 | 4.952–6.072 |
| Sync/unmount, pause, reflink, resume VMM and check saved disk | 0.565 | 0.532–0.909 |
| Remount work | 0.019 | 0.013–0.046 |
| Cargo test, including test compilation/linking | 4.137 | 3.671–5.583 |
| Stop and final live disk check | 0.538 | 0.507–4.594 |
| Driver total | 19.431 | 17.360–23.240 |
| Helper including setup, instrumentation and cleanup | 20.121 | 17.965–23.825 |

Clippy + build + test consumed **78.1% of aggregate driver wall time**; checkpointing before remount was 3.3%. Initial receipt validation was 9.79 ms median outside the driver. Medians are independent, not additive. The slowest run spent 4.59 s stopping/checking disks; monitor I/O and CPU pressure before increasing concurrency. No RAM restore timings were measured.

Method: use the installed helper in private scratch under the original JSON lock. Reflink the verified root, replace only `/kg-workspace` on the clone, verify readback and ext4, then mount read-only. Emit Bash `EPOCHREALTIME` pairs around the existing copy and four Cargo commands. Timestamp the driver's flushed `KG_DONE` records and exit using host monotonic time. Subtract command durations, not absolute guest timestamps, from the host build window. The residual includes boot, initialization, serial and scheduling delays. Preserve driver phase and test checks. Exclude setup of the instrumented root from driver time. These are operator profiles, not five provider assignments; raw series and the instrumented helper remain local under `.docs/runner-checkpoints-kg-{phase-profile.jsonl,timed.py}`.

Next experiment: compare matched 4-vCPU runs at similar load, measuring Cargo test compile/link separately from test execution and checking Clippy/build feature and profile overlap. Evaluate a project-artifact seed keyed by source, toolchain, lock, flags and target only if the timings justify it. Never skip required checks or reuse mutable job output across trust boundaries. Require at least ten matched pairs with unchanged results and improved end-to-end p95 before adopting. Revisit RAM only if startup or measured recovery dominates and a separate experiment beats disk-only including capture, validation and storage costs.

### Runner inventory and constraints

Snapshot around 16:41–16:47 UTC. Matched running processes and cgroups to provider registrations by name/ID, not by shared label. All below were online. Busy flags are instantaneous. Journal counts cover the 24 hours ending 16:45:17 UTC; they are not queue depth. No GitHub journal completions is not proof of unused capacity.

| Provider / ID | Local listener or scope | Disposition |
|---|---|---|
| Gitea 31 | `terraphim-gitea-runner.service`: `terraphim-native`, `ubuntu-latest`, `terraphim-desktop` | Busy. 40 fetches, 37 successful and one failed completion logged. Keep pool and desktop capacity. |
| Gitea 37 | `terraphim-gitea-runner-4.service`: `terraphim-mcp-isolated` | Idle, no fetches seen. Keep MCP isolation; not fungible capacity. |
| Gitea 38 | `terraphim-gitea-runner-5.service`: `terraphim-native` | Idle at check. 16 successful task completions but 32 HTTP 403 commit-status post failures. Reconcile required status on the exact ref before moving any of its workload. |
| Gitea 44 | `gitea-services-laptop`, `terraphim-gitea-services` | Idle. A separate UID runs `gitea325-runner.service`; scope consistent but identity not independently matched. Exclude from changes. |
| Gitea 48 / 49 | `terraphim-kg-canary` / `terraphim-kg-workspace` | Idle. Preserve 48 for failure injection. 49 is the first replacement candidate for **KG jobs only**. |
| GitHub 32 | `terraphim-ai-laptop-1` | Idle; four successes in journal. Retain as pilot controller and preserve release capacity. #33 was offline, not standby capacity. |
| GitHub 23 | `terraphim-clients-laptop-1` | Idle. Keep `release-linux` publishing on its existing route. |
| GitHub 21 | `linux-laptop-gpu-gh1`, `terraphim-llm-proxy` | Idle. Keep `tailnet`, `musl`, `xwin` workloads separate. |
| GitHub 950 | `terraphim-skills-laptop-1`, organization scope | Idle, transient `skills-runner-resumed.service`. Confirm restart ownership; keep Cloudflare deployment off the guest. |

Gitea queue sample: 1/30 KG, 4/30 clients, 16/30 AI and 28/30 LLM proxy recent runs were queued. These are latest-run samples, not a full backlog or evidence that any single laptop runner owns the queue. KG run 57509 remained unassigned on `terraphim-native`; do not count it as a guest failure. Audit eligible repositories, labels, polling and status delivery before draining capacity. Eight unrelated Firecracker processes were visible outside these pilot units, four with deleted working directories. Confirm owners and resource use before parallel rollout; do not kill by process name.

### Staged handover and rollback

1. **KG first, shadow only.** KG main `b8adbe08842e0e936c23618b239326d1a8408ac7` and the pilot differ only in workflow routing, trigger and timeout. The existing four Cargo commands match. Add a separate non-required shadow workflow/context on a reviewed branch, explicitly admit its branch, SHA and fixed workflow in the runner and controller, seed the local object/lock, and compare the same source revision against native. Current #49 and `terraphim-build checkpoint` are pinned to the pilot; relabeling main alone will not work. Keep the native gate and heartbeat. Schedule sequentially under the shared lock; defer on contention, never run an unapproved host fallback.
2. **Prove status parity before cutover.** Require ten consecutive matched results on at least two approved revisions, both cache hits on unchanged inputs, no dependency rebuild, comparable queue-to-finish p95, one genuine failing test without retry, one lost test VM with a single restore, clean disks and no leaked process. Check provider job ID, runner, SHA, event, conclusion and the exact required status target for push and PR where applicable. KG dispatch 57544 passed on 49, but the visible push status on its SHA points to **57516**, not that dispatch. Do not treat stale green or a successful task as proof of current status delivery. Resolve #38's 403s independently without widening job credentials.
3. **First cutover, after operator approval.** Change only KG's build routing, preserve workflow/job name and required context, and keep the previous native route ready. Monitor ten jobs and at least 24 hours. On mismatched verdict/status, queue regression, missing receipt, storage pressure or duplicate execution, stop new guest assignments, let in-flight work finish, revert routing to the previous label and verify a fresh native status. Never automatically retry ambiguous assignments. Do not remove or deregister a pool listener for a single job migration.
4. **Expand one job at a time.** Review clients and proxy queue composition and their target/toolchain requirements first. Next low-risk AI experiment: non-gating format-only comparison on a reviewed revision with a dedicated label. Do not route the whole AI workflow to KG. At AI Gitea main `59ba8ab689b79badccac1586c91bbd279cc9d75e`, `.gitea/workflows/native-ci.yml` includes health, fetch, release-train and integration checks. `native-firecracker.yml` builds the registry-backed RLM executor on `terraphim-native`; it is not the disk guest pilot. Provision compatible offline layers before moving builds. Keep releases, signing, registry access, desktop, service and deployment tasks separate. Per `docs-internal/decisions/0001-gitea-actions-authoritative-ci.md` at that revision, Gitea remains merge-authoritative; GitHub pilot evidence is not a substitute.
5. **Listener retirement is last.** Inventory all consumers of each label, verify replacement capacity and rollback coverage over a full release cycle, then obtain explicit approval to drain one idle listener at a time. Preserve registration/state until rollback is tested. No whole listener is currently cleared for removal.

### R1 routing and R2 historical replay (2026-12-17)

The latest 30 runs sampled near 16:58 UTC had 1 queued KG, 17 AI, 4 clients and 28 proxy runs. The oldest sampled queued job in each repository was unassigned (runner ID zero); clients required both `terraphim-native` and `ubuntu-latest`. Proxy included 15 desktop, 10 native and 3 Azure workflow runs. In the retained 12:33–16:45 UTC journal, 29 of 32 checkouts on #31 were proxy. This shows shared capacity pressure, not why Gitea chose each job. The repository runner endpoint showed #48/#49 for KG and #47 for proxy; the organization endpoint showed #37. These lists alone do not establish eligibility of instance runners. Audit server scope and label matching before adding capacity. In the feature poller `RUNNER_ACTIVE_REPOS` filters **after** assignment and can terminally skip the wrong job. Prefer unique labels over sharing the native label with a restricted worker.

The narrower retained #38 journal showed eight successful tasks for a separate private repository and 16 dedicated status-writer 403s, not FetchTask failures. This is a subset of the earlier 24-hour sample. The code tries a per-job writer next; absence of a second warning does not prove delivery. Confirm the exact context and target with that repository's operator. Review `SingleStatusWriter` recording a transition before HTTP success, and KG's cached polling cursor versus the general poller's zero-version fetch, separately. Neither is established as the cause of the current queue. No credential, listener or protection changes. Eight unrelated processes held no visible KVM or VM disk descriptors; four had sockets. Leave cleanup to their owners.

| Native push / job | Guest SHA | Guest total | Validation | Tests (each side) |
|---|---|---:|---:|---:|
| 19040 / 44823 (main) | `b8adbe088` | 16.884 s | 6.141 ms | 14 |
| 19039 / 44822 (publish branch) | `654e707b3` | 9.059 s | 6.892 ms | 14 |

Operator-only replays, not workflow assignments. Both commits have tree `ff38d6760f056f942f62f9d58376d2e1c247c233`. Copy only the trusted helper modules, driver, scripts and reviewed Cargo.lock into owner-only scratch. Supply an independent bare `revision` containing the reviewed commit, trees and blobs, no remotes or alternates. Run `python3 -B -s kg_workspace.py run FULL_SHA` there once, saving stdout privately. This uses the same JSON lock and overwrites its last report in place. Do not provision on a miss. For example, from `infrastructure/firecracker-rust-ci` run `python3 -B kg_shadow.py 19040 /private/path/main.json` with `GITEA_TOKEN`. The verifier reads the archived job, push status and logs without dispatching or posting. Only use trusted operator reports; the verifier does not authenticate local files. Old Gitea links use run numbers 13 and 12, job index 0. The old API's step states were queued despite terminal jobs, so check actual exit records. Keep raw reports local. Both used the verified image pair, compiled only workspace members and cleaned up with zero restores. The native dependency resolution is unknown; do not infer speedup or identical lockfiles.

**Cutover credit: 0/10.** Next implement distinct non-required shadow admission for an explicitly reviewed branch alongside the existing pin. Require fresh matched provider jobs on two distinct source trees. Do not reuse the older registry-backed parent as a warm match: its manifests differ. Preserve the native gate and the rollback criteria above.


### R2: paired branch trial, not a cutover

`task/kg-workspace-shadow` is based on KG main, **not** the pilot branch. It preserves the native push job unchanged and adds `kg-fc-shadow.yml`, a dispatch-only `shadow` job with the same four commands and the existing #49 label. Never register a competing listener for this label. Set the optional `KG_SHADOW_SHA` in the workspace service's private `pin.env` alongside, not instead of, `KG_PINNED_SHA`. A missing shadow pin disables shadow admission. Never load it in the recovery canary. Only the selected operator pin reaches the helper.

1. Review the diff and exact remote SHA; seed that commit, recursive trees and blobs in the local object store. Confirm the manifests, reviewed lock and toolchain still match the warm receipt. Refuse on drift. Retain the previous binary and `pin.env` privately. With #49 idle and the shared lock free, acquire the lock, stop only that unit, install the tested binary and pin pair and start it. Verify `Declare` and provider identity before dispatch. For rollback, drain #49, restore the previous pair under the lock, start and verify the original pilot. Leave the registration, lock inode, base images and native route untouched.
2. Verify the native push is on the reviewed commit. Check the shadow file through the contents API at that SHA (workflow metadata may return 404 for branch-only files). POST once to `actions/workflows/kg-fc-shadow.yml/dispatches?return_run_details=true` with ref `task/kg-workspace-shadow` and empty inputs. Record the global `workflow_run_id`; never retry an uncertain POST. Check the exact branch, SHA, event, workflow, attempt, single job, ID, label, runner 49, conclusion, log and local helper report within the job window. Preserve that report before another job takes the lock. No shadow result may write or replace the native required context.
3. Check the independent `native-ci / build (push)` target, native logs and conclusion for the same SHA. A queued native job, a stale green, or a guest success alone is **not a pair**. Do not flood the native queue to obtain samples.

KG now requests `tasksVersion=0` every five seconds while idle, matching the general poller (#2185), and suppresses duplicate task IDs within the running process. The separate general-runner REST writer retains HTTP transport but starts each assignment with empty status history. Only a 2xx response confirms a transition. Neither this change nor a successful KG job fixes missing permissions on another runner; deployment to the shared pool requires its own review against current main.

Live trial: `KG_SHADOW_SHA=d6b33982d683186916a601bf6dc13aa34939b350` on #49. Native push 57551/job 104037 was pending when shadow dispatch 57552/job 104038 passed 14 tests (25.928 s helper, both cache hits, no restores, cleanup verified). This establishes shadow execution only. The native push target remained separate.

Pilot dispatch 57553/job 104039 reached 14 passing tests in 30.616 s with cleanup, but Gitea recorded failure and only the initial log line was visible. The 25 s gap from guest completion to the terminal update is consistent with an unacknowledged log close during provider stalls, not proof of root cause. Keep this result failed. Give only the final log close a 60 s request budget and report elapsed time and execution verification on failure. Other RPCs retain 25 s deadlines. Never retry an ambiguous log close, replay a task or report success without the acknowledgement.

### R3: first live pair observer and queue diagnosis (2026-12-17)

The final #49 binary completed pilot 57556 (11.703 s helper) and shadow 57557 (14.402 s helper, 1 s provider queue, 24 s job, 25 s submission to completion). Each ran the four checks, passed 14 tests and reused both layers. Do not pair the earlier 57552 or the other-branch 57556 with the same native push. The one candidate is push 57551/job 104037 and dispatch 57557/job 104043, both on `d6b33982d683186916a601bf6dc13aa34939b350`.

From `infrastructure/firecracker-rust-ci`, with `GITEA_TOKEN` available, run `python3 -B kg_pair.py /private/path/runner-checkpoints-kg-final-57557.json`. This GET-only observer expects the saved local envelope (`run`, `job`, `runner`, `path`, `started_at`, `completed_at`, `guest`), not the shared lock's latest contents. Use only the original trusted report. Exit 2 means still queued/running with the exact pending target; 1 means invalid, failed or unavailable evidence; 0 requires completed successful assignments on #50 and #49, exact status target, ordered commands, native test summaries, shadow log and correlated guest evidence. An unexpected native runner requires review, not an automatic allowlist change. Never count repeated observations as multiple pairs. No latency or cutover claim from a single pair.

The server version endpoint reported `1.27.3+fork-3-481-gebdd8a93cf`. In the matching Gitea checkout, `models/actions/task.go:263–315` filters waiting jobs by runner scope, pages oldest-first by `(updated, id)`, and checks every requested label. `routers/api/v1/shared/runners.go:45–67` does not request inherited runners, so the repository listing alone cannot prove exclusion. #31 admits KG locally but was executing older proxy desktop job 103818 and then native job 103819. #47 is proxy-scoped. #38's local allowlist excludes KG and runs after assignment. Do not infer spare KG capacity from its busy flag.

At 17:54 UTC, `actions/runs?status=queued&limit=50` reported 45 proxy, 19 AI, 5 clients and 2 KG runs. These are repository run counts, **not** KG's position in the job queue. Native 57551 still had runner ID zero and a pending push status. Monitor the existing run; don't resubmit. If dedicated capacity is approved, review every older matching job (including 57509) before attaching another repository listener. A shared-label listener can claim work before local policy can reject it. Prefer a separate approved route for future comparisons over broadening #38 or changing the native gate.

### R3: dedicated native comparison, 2026-12-17

Repository runner **#50**, `linux-laptop-gpu-kg-compare`, label `terraphim-native`, is deliberately **one-shot**, not another shared daemon. Both approved pins have been consumed. Keep it stopped. Never enable automatic restarts. Existing #48, #49, shared listeners and required workflows are unchanged.

- Install the Python helpers from `infrastructure/firecracker-rust-ci` in private `~/.local/share/terraphim-kg-compare` with PyYAML, Bubblewrap and the 1.100.1 host toolchain. Seed `revision` with only reviewed Git objects and `Cargo.lock` matching `kg_workspace.LOCK`. Use `status_lock` on the persistent JSON and the Btrfs `admit` guard for provisioning and execution. Verify the approved dependency image once (`2dc6343a…`, SHA-256 `3e439cd43829415cfd5c7876ed04fbd4c8b1fb686c31e5b36676253450629ad1`). Read-only `debugfs rdump` of `/vendor`, `/project/target` and `/cargo` into `cache/` used 1.5 GiB. Unprivileged ownership warnings were the only extraction diagnostics. Reprovision on identity changes. Per job, reflink only target and Cargo home; mount vendor, source and compiler read-only. No host home, job credentials, shell input or network. Require 14 tests and only the three members compiled. Test each pin with `python3 -B -s kg_compare.py test RUN` before registration.
- For the original installation only, pipe the KG repository registration token to `kg_compare.py register` via stdin with umask 077. Verify the returned ID, name, scope and label in Gitea. Keep `.runner` and exclusive run receipts private in `~/.local/state/terraphim-kg-compare/`. No REST status writes: the server publishes the native push status from `UpdateTask`.
- Before **each** claim, confirm the entire KG queue equals the remaining approved push runs, with exactly one matching job each, attempt 1, expected ID, ref, SHA, path, label and no assignment. Require idle listeners. Use a transient `systemd-run --user --same-dir --wait --pipe --collect` with `UMask=0077`, `MemoryMax=6G`, `CPUQuota=400%`, `TasksMax=256` and `RuntimeMaxSec=1000`. Pass `once` and **all** remaining run IDs. One FetchTask can return either pin; it cannot select a run. A concurrent queue change can still cause a non-approved claim, which fails closed. Stop on ambiguity, never replay or remove a receipt. Future trials need a separately reviewed route rather than keeping this shared label polling.

Native push 57509/job 103986 passed (11.499 s helper), but its smoke canary is not a workspace comparison. Native 57551/job 104037 passed (5.364 s helper, 3,503 s queue, 6 s provider job). Both completed all four steps, 11+3+0 tests, zero dependency builds, exact successful push targets. KG queue after both: zero. `kg_pair.py` verified 57551 against 57557 on the identical commit: **1/10**. Shadow had a shorter queue but longer execution (24 s provider job vs 6 s). Native capacity was provisioned during the wait. This is not a steady-state speed comparison. Nine more independent pairs, a second distinct source tree and the existing recovery/status gates are still required before any cutover decision.

### R3 correction: full-suite qualification (2026-12-17)

The previous 14-test pair is historical library-only evidence. Restart the ten-pair performance qualification at **0/10** on the corrected workload. Do not count functional controls, replays or reruns as independent performance pairs. No cutover. `task/kg-full-ci` in KG, `704564dcc55a27fc0bd717aae8c4d35fcd69173e`, updates the native push and GitHub CI commands and replaces the branch's old shadow definition with `kg-full-suite.yml`. This does not change main, the original pilot branch or the existing #48/#49 services. The new validation job uses #50 one-shot for **both** backends, not a measurement of #49. Dedicated `terraphim-kg-suite` is its sole validation label; never leave it polling the shared native queue.

The plan is `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo build --workspace`, `cargo test --workspace --no-fail-fast`. `--lib` skipped both `terraphim_kg_linter/tests/basic.rs` and the evaluation crate's compile doctest. Cargo still excludes the commented-out planning, coordination and worker modules. The job does not claim coverage of those disabled modules.

**Provisioning.** Under `~/.local/share/terraphim-kg-full` (0700) install the workspace helper set, `kg-full.sh`, `kg_compare.py`, `kg_shadow.py`, `kg_full.py` and `kg_suite.py`. Reuse the reviewed `kg_workspace` driver, lockfile and native dependency cache (`cache` points to the private #50 cache); seed `revision` from checked Git objects. Use PyYAML, Btrfs and the original persistent lock. The identity remains in the private #50 state directory. Do not pass provider secrets to either workload.

- R10 upgrade gate: stage `kg_baked.py` with the updated full-suite helpers. Before enabling new full-suite callers on an existing pair, run `python3 -B -s kg_workspace.py audit-full SHA` in the staged installation. A missing or mismatched audit blocks full jobs before VM boot. Do not swap helpers mid-job. The library-only path is unchanged.
- Run `python3 -B -s kg_workspace.py warm-full SHA` only for provisioning. The root includes the toolchain's `rustdoc` and `/usr/bin/rg` plus shared libraries. `terraphim_automata` 1.20.4 spawns `rg`; without it the linter test failed with `AutomataBuilder("IO error")` even though the doctest passed. Both executables are part of the root fingerprint. `kg-full.sh` is separately keyed; the legacy script and receipt remain valid for library-only jobs. Root `ceee6483…`, dependency layer `7e0920d6…`. Source-only changes reuse these layers. Changes to manifests or warm inputs require a matching verified receipt. Reprovision after toolchain changes, not on every job.
- For offline checks use `python3 -B -s kg_full.py test 1 BACKEND CONTROL`, with `native` or `firecracker` and `clean`, `compile` or `assertion`. Faults are fixed operator code applied only to disposable exports. The compile case passes formatting and Clippy, then fails the actual build. The assertion case fails the linter integration test. The offline harness accepts only the intended diagnostic and exit 101. On Gitea these jobs must **fail**, never be relabelled as passes. No fault is permitted on the push route.
- Before any claim verify exact SHA, branch, sole job and label, runner identity and idleness, repository queue, scratch capacity and receipts. Dispatch `kg-full-suite.yml` once at `task/kg-full-ci` with explicit `backend` and `control` inputs. Keep the provider run ID. Never repeat an uncertain request. In the private directory run `systemd-run --user --same-dir --wait --pipe --collect -p UMask=0077 -p MemoryMax=7G -p TasksMax=256 -p CPUQuota=400% -p RuntimeMaxSec=540 /usr/bin/python3 -B -s kg_full.py dispatch RUN BACKEND CONTROL`. A single claim is made. The one-off native push exception was limited to run 57561 and is consumed. Preserve the exclusive claim receipts. The suite label remains declared while stopped. Check provider busy state before another run; it can lag terminal status.
- Verify via `python3 -B kg_full_verify.py RUN BACKEND CONTROL` with `GITEA_TOKEN` in the operator environment. Compare the sorted `cases` arrays between green runs, not just totals. The observer requires exact assignment, command exits, provider steps and outcome. Guest step results come from serial confirmations, not estimated per-step timestamps. Only the push must have the matching commit status; dispatch outcomes are checked on the job itself. Keep reports private and separate from the lock. Do not translate an infrastructure failure into proof of a negative control.

**Live Gitea validation on #50.** Native push 57561/job 104048 and Firecracker dispatch 57563/job 104050 passed all four steps with identical 16-case inventories. Deliberate compiler failures 57564 (native) and 57565 (guest) failed at build, exit 101, with no test step execution. Deliberate linter assertions 57566 (native) and 57567 (guest) failed at test, exit 101. All four failures were confirmed from provider evidence, not merely launcher exit codes. Afterward 57568 (native) and 57569 (guest) passed with the original case inventory. The independent native push context still pointed at 104048. In a separate offline test, adding `kg_scratch_discovery` to a disposable integration target yielded the same 17 named cases on each backend. A changed manifest could not acquire a warm receipt and was refused before boot. No synthetic source was pushed. This validates correctness, not comparative latency.

### R4: matched full-suite measurements, not a routing change

1. Freeze the full-suite command list, #50 identity, label, reviewed lock and verified base receipts. Use two successive pins of `task/kg-full-ci`: A is `704564d`; B adds only a real linter assertion for unknown denied commands. Review and test B offline before advancing the branch. Finish all five A pairs before advancing. Verify B's separate push independently; do not count that push as a dispatch. Do not change main, #48, #49, shared runner policies or branch protection.
2. On `linux-laptop-gpu` run ten consecutive pairs (20 distinct first-attempt `clean` dispatches), native first on odd pairs, guest first on even pairs. Limit both transient units to four CPU equivalents, seven GiB and 256 tasks, four Cargo jobs. Both engines use separate disposable project trees and warmed dependency-only layers on the same Btrfs host. Keep the persistent JSON lock. No concurrent test legs, resubmission on uncertainty, discarding failures or substitution of earlier functional checks.
3. Verify each run against its exact operator pin, provider timestamps, command exits, ordered steps, cache proof and sorted qualified cases. Compare within each revision. Record queue, job, end-to-end and monotonic workload times separately. Report median and nearest-rank p95 (maximum for ten samples); host contention and manual launch latency are confounders. Use `bigbox` for independent portable verifier tests and `linux-small-box` for a second calculation on sanitized timing records only. Neither ext4 machine receives a runner identity, a raw task, a lock file or VM disks.
4. Profile commands separately on disposable scratch, excluding instrumentation setup and operator replays from the series. Hold cutover until the latency, recovery, cleanup, required-status and explicit approval gates above are met. No RAM snapshot or listener retirement in this experiment.

#### R4 results, 2026-12-17: keep native routing

Gitea #50 ran both engines. [A](https://git.terraphim.cloud/terraphim/terraphim-kg-agents/commit/704564dcc55a27fc0bd717aae8c4d35fcd69173e) dispatches 57573–57582 matched native push 57561/job 104048 (16 cases). [B](https://git.terraphim.cloud/terraphim/terraphim-kg-agents/commit/0226cb7a94190c8071d2e4ad207545111f13d98b) dispatches 57584–57593 matched native push 57583/job 104071 (17). The latter push exception is consumed; #50 returned to `terraphim-kg-suite`. Each push status pointed to its own job. A local readback interruption at 57584 was resolved by reading the same completed assignment, not retrying it. All 20 dispatches were first attempts, compiled all three members and reused external dependencies. Guest jobs required both layer hits and zero restores.

B adds a regression test for the linter's existing unknown-command diagnostic; it changes neither policy nor the runner. It checks that a new integration case appears by name, not that this error occurred in production. These are **ten matched backend comparisons, not ten production migrations**. Neither dispatch proves push/PR status delivery from a guest. The two trees differ only in test code. Do not count artificial faults, generated fixtures, offline replays or reducer unit tests as production cases.

| Seconds, median / nearest-rank p95 | Native | Firecracker |
|---|---:|---:|
| Queue | 1 / 3 | 1 / 4 |
| Provider job | 6 / 9 | 15 / 25 |
| Queue to finish | 7.5 / 11 | 16 / 27 |
| Workload | 5.810 / 8.233 | 14.459 / 22.727 |

Firecracker lost every workload pair. Paired median extra time 7.207 s (3.224–16.116 s); p95 is the maximum at n=10. This is not a controlled estimate of virtualization overhead: host load varied, launch was operator-driven and the two disk paths differ. Do not trade correctness for throughput or change routing on these numbers.

**Reproduction.** From `infrastructure/firecracker-rust-ci` with read access, run `umask 077; python3 -B kg_series_live.py > /private/new-ledger.json` using a new private path. This GET-only command reads both independent native push statuses and all 20 dispatch jobs/logs against the fixed receipt IDs and pins. It emits nothing usable if evidence is missing. Compare with the original local records. `python3 -B kg_series.py /private/new-ledger.json 704564dcc55a27fc0bd717aae8c4d35fcd69173e 0226cb7a94190c8071d2e4ad207545111f13d98b` computes the statistics; the portable reducer alone does **not** authenticate provider history. Both extra hosts reproduced the summary from sanitized observations via stdin. Never upload the provider token or persistent JSON lock.

**Where time went.** Two separate instrumented replays of A used read-only disposable guest roots. The first measured guest/native Clippy 2.283/0.935 s, build 2.081/1.463 s and full test 2.355/2.006 s. Guest quiesce/resume took 0.241/0.005 s and receipt validation 3.67 ms. A second replay inserted `cargo test --workspace --no-run` before the unchanged final command: guest/native test compilation and linking 2.620/1.904 s, subsequent tests including doctest compilation 0.770/0.609 s. Both returned the same 16 names. These are individual diagnostic samples, not a decomposition of the live median. Investigate Clippy, Rust compilation, linking and guest disk/scheduling stalls before RAM snapshots.

#### Production evidence and next decision

Use provider history, not constructed scenarios, to choose migration targets. Job logs, rather than legacy step metadata stuck at `queued`, identify these concrete cases:

| Original run / job | Observed behavior | Exact source replay |
|---|---|---|
| Gitea 27209 / 58590 and 27234 / 58641 | Clippy failed via `sccache`; both logs identify S3 `.sccache_check` | `feb3eb4`, `b460075` |
| Gitea 42060 / 79185 | Clippy could not resolve `terraphim_task_decomposition` in `terraphim-mirror` | `8616c83` |
| [GitHub KG 27200113301](https://github.com/terraphim/terraphim-kg-agents/actions/runs/27200113301) / 80301685703 | Successful hosted `ubuntu-latest` build with checkout, stable Rust and Rust cache | `654e707` |

Replayed each original commit's four Cargo commands, including the historical `--lib`, in both networkless environments with the reviewed local lock. Eight runs passed, each compiling three members, reusing external dependencies and passing all 14 original cases. They share one `crates` tree (`d8b89e79`), so they are not four independent source changes. No historical registry, wrapper, checkout action or exact historical dependency resolution was recreated. The evidence supports isolating the cache and toolchain on **either** backend. This does not establish that the VM fixed the original failures. Keep the corrected full suite for new CI.

1. **Gitea:** use the next genuine KG product change, not another benchmark-only edit. Record existing native push and eligible PR results, exact workflow, compiler, resolved dependency identity, test names, queue, CPU throttling, disk stalls and provider status. With approval, run the same source and checks on the isolated route. First compare guest compilation and IO changes against today's warm native control. Require lower queue-to-finish p95 without skipping any commands. Recheck the recovery and status gates above on the current full suite; the historical fault controls alone are not production evidence.
2. **GitHub:** [AI pilot 50092708032](https://github.com/terraphim/terraphim-ai/actions/runs/50092708032) ran on `terraphim-ai-laptop-1`, but executes a pinned KG checkout, not the AI repository's own build. The KG hosted workflow is not that self-hosted listener. Match a real build-only workflow on its actual runner, including checkout, toolchain, cache, logs and conclusion. Keep the native listener for provider communication. No release credentials or publishing inside the guest. Do not count hosted minutes, skipped jobs or invalid workflow YAML as self-hosted speed gains.
3. **No cutover:** require measured provider-specific benefit, equivalent failure and cancellation behavior, verified cleanup, rollback capacity and operator approval. Until then keep the existing Gitea and GitHub routes. No listener retirement or RAM snapshot work.

### R5: scheduling under contention (offline, no migration credit)

**Question.** Does halving guest vCPUs reduce scheduling delays enough to beat the existing four-vCPU guest or native control? No newer KG product revision was available. Use Gitea push 57561 (`704564d`), whose `crates` tree and manifests match main `b8adbe0`. The existing Gitea push and GitHub KG pilot are not interchangeable. The trial deliberately does not introduce another test, workflow dispatch, job label or permanent listener.

**Reproduction.** Use an isolated 0700 installation of the full workspace helpers on `linux-laptop-gpu` alongside `kg_cpu_trial.py` and `kg_pressure.py`, with the same reviewed `revision`, `Cargo.lock`, native dependency cache and verified `kg_workspace` executable. Do not copy provider credentials. The existing Btrfs and JSON guards still apply. Each run clones disposable work, checks all three members compile without dependency compilation, and runs the unchanged full suite including integration and doctests. Dev and test profiles use debug=0, incremental off, four Cargo jobs. Guests retain 4096 MiB and Sync/Writeback. Only the offline caller selects two vCPUs; provider code still defaults to four.

From that directory run a fresh transient unit for each ARM (`native fc2 fc4`, `fc2 fc4 native`, `fc4 native fc2` in that order). Set `umask 077` and save stdout to a new local file per invocation. Abort on failure. Do not flush host caches, discard slow samples or run legs concurrently.

```sh
systemd-run --user --same-dir --wait --pipe --collect -p CPUQuota=400% \
  -p MemoryMax=7G -p TasksMax=256 -p RuntimeMaxSec=300 -p UMask=0077 \
  /usr/bin/python3 -B -s kg_cpu_trial.py "$ARM"
```

Compare `sha`, `lock` and `result.cases` with `python3 -B kg_full_verify.py 57561 native clean` on the operator side. Check both guest layer keys against R4. `elapsed_us` bounds the replay, excluding lock wait and systemd startup. `usage_usec` is aggregate CPU, not wall time. PSI `some` tracks intervals with at least one stalled task; CPU and I/O stalls can overlap useful work and are not additive. The host sees VMM threads, not the guest's internal scheduler. Missing `io.stat` means unknown bytes, not zero. Peak memory is for the entire transient unit. No performance data is sent to the provider.

**Result (2026-12-17, 8 physical cores / 16 logical CPUs).** All nine completed in separate transient units with identical named cases to push 57561, unchanged lock and guest R4 keys, no guest restores and no extra dependency builds. No provider assignments, no code mutations and no cache provisioning. All samples retained.

| Replay | Block 1 s | Block 2 s | Block 3 s | Median s | Median CPU s | Peak GiB |
|---|---:|---:|---:|---:|---:|---:|
| Native | 16.230 | 7.733 | 6.261 | 7.733 | 14.848 | 1.27 |
| Guest 2 vCPUs | 28.062 | 21.288 | 12.341 | 21.288 | 25.051 | 2.18 |
| Guest 4 vCPUs | 22.983 | 18.509 | 47.780 | 22.983 | 25.310 | 2.23 |

Native won each block. Four vCPUs beat two in the first two blocks. The median reversal is not sufficient reason to change defaults: two vCPUs still had four Cargo workers and load changed sharply. No guest unit reported CPU throttling; the final native unit had six throttled periods. Host contention is distinct from quota enforcement. In block 3 the four-vCPU replay spent 47.150 s in the VM driver interval, with 13.501 s host I/O PSI some and 2.883 s unit I/O PSI some, versus 0.506/0.213 s and 0.513/0.178 s for the first two four-vCPU runs. The live transcript had already reached `KG_DONE test 0` before completion. This is correlation, not proof that the stop phase caused the delay. Block-device bytes were unavailable.

**Decision:** retain four vCPUs and native provider routing. Neither increasing the CPU quota nor switching to two vCPUs is supported by these data. Next capture monotonic boundaries for build, guest sync/unmount, paused disk clone and fsync, resume, test and clean stop together with per-phase pressure on the next actual KG change. Preserve sync, unmount, disk integrity and recovery checks. Do not infer a provider latency improvement from this offline study.

### R6: separate checkpoint timings — offline measurements complete

2026-12-18: no new KG product change on either provider. The next diagnostic is an **offline** replay of 57561 only, never a cutover sample. The Firecracker Rust example at `cbf20afd550cfd0a06c7498e765bd1f72cd83d2a` adds `profile` as an alternative to normal or warm mode. Build it separately on Linux, e.g. `cargo build --locked --release -p fcctl-repl --example kg_workspace` from the Firecracker checkout, or compile the same std-only source modules with rustc. Install the reviewed executable as `kg_workspace_profile` (0700, single link) in a private diagnostic directory beside the R5 helpers. Keep the receipt-bound `kg_workspace`, session scripts, lock, revision store, cache and original installations unchanged. A rebuilt executable needs its own independently approved SHA-256. Never replace the receipt driver to make a trial pass.

Use the R5 bounded systemd command with `kg_cpu_trial.py fc4 --profile-sha256 "$APPROVED_SHA256"`. The argument is local operator input only. The runner still verifies the original layer receipt, checks the separate executable, and requires the same full suite and clean shutdown with no restore. Verify against push 57561 and R4 layer keys before interpreting `result.phase_us`. The driver buffers monotonic microseconds and emits them only after the final disk check. Boot, build, guest sync/unmount (`quiesce`), API pause, live fsync, FICLONE, saved fsync, unpause, checkpoint filesystem check, guest remount, tests, shutdown and live filesystem check are distinct. Shutdown includes guest sync, unmount and VMM exit. Capture still has a ten-second deadline. Phase times exclude some setup and reporting; do not assume their sum equals elapsed time. `metrics.process_tree_bytes` is Linux `/proc/self/io` accounting over the replay including waited-for children, not per-phase I/O, exclusive Btrfs allocation or durable device traffic. Keep cancellation counts separate. Pressure is measured across the whole replay.

**Initial admission blocked before launch.** `/home` had 4,128,243,712 bytes of unallocated device space, below 8,589,934,592 required. `df` showed 155 GiB available, largely in already allocated block groups. Global reserve usage was zero. This is not an 8 GiB workload-size failure; lowering the workload estimate cannot fix it. All users of the shared guard are affected. The initial attempt stopped before boot.

**Approved maintenance, 2026-12-18.** With the KG queue idle, no scrub or balance running, zero device errors and the original JSON lock held, a data-only Btrfs balance on `/home` found no empty groups. `-dusage=5` relocated 13 sparsely occupied groups in batches limited to 4, 4, 4 and 1. Unallocated space rose from 3.845 to 16.845 GiB; `df` still showed 155 GiB available. This reclaimed allocation flexibility, not 13 GiB of additional free filespace. Post-trial admission passed with zero reserve usage, no device errors and no scratch left. No cache eviction, metadata balance, automatic maintenance or threshold changes.

**Three paired diagnostic replays of push 57561.** Order `fc4/native`, `native/fc4`, `fc4/native`. All six matched the provider’s 16 named tests and lock. All guests reused both R4 layers, reported 13 phases and cleaned up without restore. Median wall time: native 4.838 s, guest 8.439 s. Guest timings in milliseconds:

| Phase | Pair 1 | Pair 2 | Pair 3 |
|---|---:|---:|---:|
| Boot | 458 | 427 | 434 |
| Build including fmt and Clippy | 4942 | 4560 | 4087 |
| Guest sync and unmount | 89 | 165 | 390 |
| Btrfs FICLONE | 6.0 | 5.6 | 5.9 |
| Saved disk fsync | 4.2 | 3.3 | 22.9 |
| Checkpoint filesystem check | 151 | 151 | 151 |
| Test | 2113 | 2090 | 2099 |
| Shutdown | 225 | 743 | 2896 |
| Final filesystem check | 111 | 111 | 111 |

Live disk fsync took 1–2 microseconds. API pause and unpause each took under 1 ms; remount took 4–23 ms. The slowest guest had the fastest build but longest shutdown. Median process-tree reads/writes were 928.64/69.54 MiB for guests versus 0.09/9.12 MiB native; the counters include filesystem helpers and cannot identify the responsible phase. Do not extrapolate this small offline sample to a provider speedup or the earlier 47.78 s outlier. Keep native routing. Next isolate guest shutdown sync/unmount versus VMM exit and attribute repeated reads to the driver, filesystem checks or guest before changing disk settings. Preserve all integrity checks.

### R7–R8: native compiler cache and separate guest binary layer (2026-12-18)

**Decision:** qualify neither provider yet. Keep the existing native listeners, immutable root and dependency receipts and the persistent local JSON lock. For a genuinely changed SHA compare warm native `mbx` against Firecracker with unchanged dependencies; account for creating any new binary layer. For a retry of the *same* inputs compare warm `mbx` against a pre-test snapshot. Do not mix retries into first-build statistics or trade fresh tests for cached success.

**Production evidence.** Checking systemd definitions alone missed the Cargo shim. All three ordinary Gitea listener processes on `linux-laptop-gpu` resolved Cargo through mbx 1.32.0, with hardlink restores disabled; two also had distinct per-runner targets. Host-mode shell steps inherit that environment unless overridden; RCH is available and can route selected commands. The LLM proxy and skills GitHub listeners resolved the shim; AI and clients resolved rustup. None of these facts proves per-job hits. No KG workload appeared in the sampled main listener's seven-day journal. GitHub hosted KG run 27200113301 took 161 s (Clippy 59 s, build 56 s, test 18 s); the 16 s AI laptop pilot for pinned KG was not the same workflow. Neither is a matched provider baseline.

**Reproduction.** Offline only, Gitea 57561 (`704564d`), fixed lock and toolchain, the same 16 named cases including integration and rustdoc, four Cargo jobs. Use a private staging directory with the verified full workspace helpers and read-only inputs, R6 unit limits (400% CPU, 7 GiB, 256 tasks, 300 s, umask 0077), idle queue and one unit at a time. Build the independent profile driver from `firecracker-rust` `c2f7cd2`, approve its SHA separately from the receipt-bound normal driver. Never replace that driver. In `infrastructure/firecracker-rust-ci` the operator entry points are:

```sh
python3 -B -s kg_cpu_trial.py native
python3 -B -s kg_cpu_trial.py fc4 --profile-sha256 "$PROFILE_SHA" --require-reads
python3 -B -s kg_mbx_trial.py
python3 -B -s kg_binary_trial.py --profile-sha256 "$PROFILE_SHA"
```

**Read attribution.** Six alternating offline legs (FC/N/N/FC/FC/N) passed. Median elapsed was 4.451 s native and 7.743 s guest. The guest driver recorded 890.44 MiB median at VMM reap (95.24–95.29% of the process tree per trial), 30.79 MiB at saved-disk e2fsck, 13.30 MiB at live e2fsck, zero driver residual and 0.09 MiB outside the driver interval. Shutdown median was 214 ms. Linux credits waited-for children on reap: this is lifetime storage accounting plus driver activity in the bracket, **not** shutdown traffic, physical device traffic, or proof of a page-cache cause. Restores invalidate the split. R6 timing-only profiles remain readable without `--require-reads`.

**Artifact check.** The existing dependency disk contains 371 vendor entries and, in Cargo's per-package `target/debug/build/<package>/<hash>/out` layout, 299 rlibs, 520 metadata files and 18 shared objects. These are file counts, not unique crates. The trial modifies only a private root reflink. It runs the normal checks plus `cargo test --workspace --no-run` before quiescing and checkpointing the workspace. Each new VM gets a writable Btrfs clone of that same read-only pre-test disk, never the post-test disk. Within this single locked trial only, it preserves the identical source and timestamps. Require distinct boots, the same five harness names, no Cargo compile/check lines on replay, all four command confirmations and identical test inventories. Doctests still run. Discard every trial disk. This is a source-specific workspace snapshot, not a portable binary-only cache or a RAM snapshot.

**Results.** Four stats-confirmed native/cold/warm blocks, each with a new sandbox home shared only by its two mbx legs and a fresh dependency clone per leg. The three earlier pilot blocks passed tests but their stats command ran in shim mode (exit 101); excluded from the table. Invoke mbx directly in shim mode for Cargo commands only. Cold means empty mbx store, **not** cold dependencies. The isolated store reported 0 hits after cold and 14 cumulative compiler hits after warm in every block. Cargo still printed `Compiling` for all three members in build and test: text alone does not prove compiler execution. Fixed order, one revision, no production hit-rate inference.

| Offline arm | Legs | Median Cargo commands | Median measured leg |
|---|---:|---:|---:|
| Native dependency clone | 4 | 4.197 s | 4.748 s |
| Native cold mbx | 4 | 4.910 s | 5.465 s |
| Native warm mbx | 4 | 2.986 s | 3.549 s |
| Guest binary seed including tests | 3 | — | 8.128 s |
| Guest same-input binary replay | 9 | — | 4.241 s |

Three independent seed groups (one prototype, two packaged) used the identical diagnostic script SHA and fixed inputs. All 12 boots passed the original named suite. VMM reap median fell from 1267.08 MiB on seed to 240.35 MiB on replay. Replays include cloning, boot, all checks, checkpoint and shutdown; exclude common source preparation, root instrumentation, inventory, seed creation and outer cleanup. Native elapsed includes checkout, clone, sandbox steps, optional stats and cleanup. These windows are not interchangeable with each other or provider end-to-end time. `bigbox` and `linux-small-box` independently reduced the numeric samples. No CI dispatch, shared cache writes, listener changes or RAM snapshots.

**Next gate.** Preserve a separate binary-layer arm alongside warm mbx. Before any persistence bind provenance to repository/trust scope, exact source tree, lock, manifests, toolchain/root, flags/features, architecture, command plan and dependencies. Verify once on creation, check identity cheaply on reuse, reject mismatches, never reuse completed job state. Count real same-input retries before budgeting storage. On the next real change, measure matched outer timings including cold misses and investigate guest per-drive reads plus compiler-cache reuse across revisions. Keep production native until the provider-specific parity, failure, recovery and p95 gates pass.

### R9: interactive API measurements and guest compiler cache (2026-12-18)

Operator-only extension of the 57561 replay, no live provider assignment. Use the R7–R8 private staging, pinned input receipts, JSON lock, idle queue and unit limits. The separately approved `kg_workspace_profile` is built from `firecracker-rust` `cb0f66c` (this Linux build SHA-256 `50ddc573746ec7cdef6437d1b868b0440792ff9693dbe074e725c6759ec8a1ba`). Do not replace the receipt-bound normal driver. `--mode binary` remains the R8 default.

```sh
python3 -B -s kg_binary_trial.py --profile-sha256 "$PROFILE_SHA" --mode metrics
python3 -B -s kg_binary_trial.py --profile-sha256 "$PROFILE_SHA" --mode mbx
```

Firecracker 1.7.0: keep one interactive, nonce-framed serial session per boot. The driver sends bounded `PUT /actions` `FlushMetrics` over the private Unix socket at ready, build complete, remounted and test complete. Require HTTP 204 and advancing file offsets. Between build and remount the guest quiesces, unmounts, the host pauses via `PATCH /vm`, confirms state, reflinks, resumes and confirms again. Never flush during pause. No arbitrary shell, TCP API or guest networking. Reject restores for these measurements. Sum all records between offsets including automatic flushes, reconcile per-drive totals against `block`, never add aggregate twice. These are **guest virtual block bytes** through test completion, not host disk traffic or R8 process counters. The resume interval includes quiesce/writeback; shutdown and host filesystem checks are outside these windows.

- `metrics`: dependency-only seed followed by three independent pre-test binary reflinks.
- `mbx`: SHA-checked mbx 1.32.0, shim and missing libutil added only to a throwaway root clone. Cold seed, cache-only, combined, cache-only. Each cache-only boot uses a new dependency clone and fresh source. Attach the seed's immutable pre-test checkpoint as read-only d3, mount `ro,noload`, copy only the private mbx home, then unmount before Cargo. No old project target or test outcome copied. Combined reuses the whole pre-test workspace. All arms still run fmt, Clippy, build, test compilation and all 16 named tests including rustdoc. No reuse outside this locked experiment.
- The first mbx attempt adopted the existing target (1 GiB logical); the dependency compilation gate rejected it. Pin `CARGO_TARGET_DIR=/work/project/target` and reject managed targets. With that fix, automatic free-space GC still evicted two action results: both cache-only boots showed 12 hits and 2 misses. Set `MBX_GC_AUTO=false` **only** on the disposable 4 GiB guest work disk and reject pruning; no change to host storage policy or admission. Counters are cumulative from the copied home, so compare to the seed's pre-test counts. Hits are not test results.

**Measured results.** Three groups per mode, 24 distinct boots across six trials, all passed the 57561 inventory. Exclude the failed adoption attempt and the four-boot pruning investigation above. Include the busy first metrics group (23.592 s seed, 11.485/9.735/6.664 s replays); concurrent unrelated host compilation makes small differences inconclusive. Numeric samples reduced independently on `bigbox` and `linux-small-box`. Medians below; virtual read totals include every drive from boot through the final test flush, excluding shutdown. Per-phase medians need not sum to the median total.

| Arm | Boots | Leg seconds | Virtual reads MiB | Build interval MiB | Test interval MiB |
|---|---:|---:|---:|---:|---:|
| Dependency seed | 3 | 9.735 | 940.8 | 793.7 | 141.2 |
| Pre-test binaries | 9 | 4.747 | 372.6 | 111.9 | 254.8 |
| Cold mbx seed | 3 | 10.586 | 983.3 | 835.6 | 141.8 |
| Imported mbx only | 6 | 7.250 | 779.3 | 600.3 | 173.0 |
| Binaries plus mbx | 3 | 4.999 | 385.3 | 123.3 | 256.1 |

All six imports recorded 14 hits and zero misses above the cold seed's zero hits, unchanged after testing. The read-only import drive contributed 38.2 MiB median. Combined boots recorded no new hits because Cargo already had the binaries. One contemporaneous native control block took 4.865 s plain, 5.610 s cold mbx, 3.653 s warm mbx (14 hits); use R8 timing caveats. These are neither provider end-to-end measurements nor a balanced speed comparison. No claim of faster replacement.

**Decision.** Prefer the pre-test disk alone for exact-input retry experiments; skip the extra mbx invocation when Cargo has fresh binaries. The remaining binary replay read volume is concentrated in the test interval. Investigate executable and rustdoc/toolchain reads there before adding RAM snapshots. For changed inputs, measure compiler reuse on the next genuine source change, not just repeated A. A future cross-job cache must expose only validated cache artifacts, not the entire read-only pre-test volume used here within one locked trust scope. No production deployment, persistent cross-job binary store, or routing change.

### R10: baked dependency acceptance, independent of speed (2026-12-18)

**Provisioning.** `warm-full` now requires a successful audit before publishing its verified receipt. `audit-full` upgrades an existing verified pair without booting a VM, accessing the network, recompiling, touching the runner's last status or changing either image. Both hold the persistent local JSON lock. Do not use the audit to bless changed disk identities: the original receipt, kernel and manifests must still match. The operator-only audit checks:

- The embedded lock and exact set of all 371 external package directories, 370 registry checksums in Cargo metadata and the lock's single pinned webpki Git source. Cargo's offline configuration must redirect both sources to `/work/vendor`.
- Rust, Cargo, Clippy, rustfmt, rustdoc, C compiler/linker tools and ripgrep in the root; no job marker, project sources or member build outputs in the dependency seed. The pinned Linux build contains 299 rlibs, 520 metadata files and 18 shared objects. These are artifact counts, **not** 371 compiled crates. Require the actual precompiled `terraphim_task_decomposition` library missing from the registry in historical run 42060.
- Integrity relies on the archive verification, pinned Git export and whole-image hashes already established during provisioning. This is an inventory and checksum-metadata audit, not a second rehash of every source file or remote attestation. A changed lock or legitimate artifact layout change requires reviewing the baseline in `kg_baked.py`, never silently accepting new counts.

`baked-<binding>.json` is a private sidecar bound to the complete trusted image receipt, pinned lock and audit code digest. Only operator paths may create it. Warm jobs read that small record, use the existing before/after disk identity checks and require fresh test results; no debugfs inventory on the warm path. A new verifier gets a different binding. A failed or missing audit never triggers a job-time installation. Existing library-only helpers and live listeners were not upgraded by this experiment.

**Test loading.** Run `python3 -B -s kg_binary_trial.py --mode reads --profile-sha256 "$PROFILE_SHA"` under the R9 limits with `kg_test_reads.py` installed. This modifies only a disposable root. During the test phase only, Cargo's runner wraps the five executables and `RUSTDOC` wraps the three `--test` invocations, preserving arguments and failure status. The full test command and named inventory remain mandatory. Count `/proc/diskstats` sectors (512 bytes) across each window and the enclosing Cargo command, and compare with Firecracker drive metrics. Never add Cargo's inclusive count to its children. These are whole-device reads during the windows, not per-process physical I/O or time saved.

**Verified on linux-laptop-gpu.** The final verifier rejected an absent binding before source image creation. One `audit-full` of the existing full image pair took 115.196 ms in the validation interval. With the disk inspection function disabled, both pins rechecked the same 269-byte mode-0600 sidecar in 3.780/3.691 ms. Ordinary offline replays of pushes 57561 (`704564d`) and 57583 (`0226cb7`, test-only change) passed the provider's exact 16/17 cases, respectively. Both compiled only the same three workspace members with unchanged root and dependencies, zero restores and clean teardown. Their initial validation intervals were 12.272/5.694 ms. No job-time dependency fetching, provisioning or host Cargo cache required. This is evidence for these inputs, not proof of arbitrary project support.

Three measured groups with ordered, non-overlapping windows (excluding the first instrument development group), each with one seed and three binary replays, passed all 16 tests per boot. `bigbox` and `linux-small-box` independently reduced the same numeric records. Median virtual reads in MiB:

| Test interval | Cargo inclusive | Three rustdoc windows | Five harness windows | Outside child windows |
|---|---:|---:|---:|---:|
| Seed | 141.19 | 104.12 | 13.84 | 23.23 |
| Pre-test binary replay | 254.84 | 217.77 | 13.84 | 23.23 |

The API's test interval exceeded the Cargo window by 4 KiB at the median. Rustdoc windows accounted for 85.45% of replay Cargo reads, not 85.45% of elapsed time. Keep rustdoc and the entire doctest suite. Next measure whether preparing toolchain pages before the job helps after charging preparation and restore costs. Keep memory state optional: the baked root and dependency disks must remain sufficient for disconnected cold boot and recovery even if no performance cache exists. Neither provider's production routing changed.

### R11: pre-source memory restore (operator diagnostic only)

**Question.** Can the same source-free, toolchain-warm guest accept two different real revisions, and is it worth the cost? R10 measured reads during **binary retries**. This trial starts from the verified **dependency** disk, not a pre-test binary disk. It measures a different workload: the three members compile on every leg. It does not claim to eliminate R10's 217.77 MiB or replace the binary-retry path.

**Procedure.** After confirming no queued or running KG jobs and matching the native inventories of pushes 57561 and 57583, run from the private R10-compatible helper directory on `linux-laptop-gpu`:

```sh
systemd-run --user --same-dir --wait --pipe --collect -p KillMode=control-group \
  -p CPUQuota=400% -p MemoryMax=7G -p TasksMax=256 -p RuntimeMaxSec=300 \
  -p UMask=0077 /usr/bin/python3 -B -s kg_ram_trial.py --jobs
```

Omit `--jobs` for just the two independent restore-and-echo checks. Alternate with `--jobs --reverse` to reverse the order within each pair. Keep reports owner-only. The transient service owns the VMM processes. Hold the existing local JSON inode lock throughout, without writing provider status. No listener, workflow, credentials or shared image changes. No network device. Keep the original admission thresholds: 2,048 MiB RAM file + 1,536 MiB diagnostic root + 4,096 MiB work + 32 MiB source + 256 MiB allowance = 7,968 MiB. Only one work/source pair exists at a time. Storage admission is also sampled throughout VM execution. Normal guests use 4 GiB RAM; both diagnostic arms use 2 GiB and four vCPUs.

1. Require the existing root/dependency receipt, kernel identity and R10 baked audit for both pinned inputs. Add the serial gate and R10 read wrappers only to an ephemeral root reflink. Capture no job data: fixed-geometry work and source devices are empty sparse placeholders, not mounted. Read rustdoc, librustc_driver and LLVM from the read-only root into the guest page cache. No Cargo invocation before capture.
2. On pinned Firecracker 1.7.0, pause and confirm state, `PUT /snapshot/create` (Full), resume, challenge and stop the seed. Remove its private drive directory. In fresh API-only VMMs use `PUT /snapshot/load` with a file memory backend, still paused. Confirm `GET /` state and the VMM's actual open paths for all three drives before resuming. Relative work/source paths must resolve inside each new private directory. Require a unique host challenge echoed in an exact guest response, then clean stop and reap for both empty restores. The console can echo LF as literal `^J`; frame acknowledgements on a fresh line rather than accepting substring matches.
3. Only after both checks pass, compare fresh boots and restores with independent dependency reflinks and pinned source images. Each leg runs fmt, Clippy, build, quiesce/remount, full Cargo tests including doctests, unmount, clean shutdown and offline disk check. Require the native case-list digest, not just totals. This diagnostic does not create the normal recovery checkpoint at quiesce. A fresh challenge proves live transport, **not** unique guest entropy, boot identity or time. Restrict to public, secret-free fixtures. Never import/export the memory pair or retry an ambiguous command. On a failed pre-job gate, abort the experiment; the ordinary disk-only path remains independent. Do not count fallback as a restore.

**Result: keep RAM off by default.** Four alternating groups on `linux-laptop-gpu` (exclude the development group) produced eight empty restore checks and eight cold/restored job pairs. Every job passed the exact native 16 or 17 cases, with only workspace compilation, zero dependency builds and no cached test outcomes. `bigbox` and `linux-small-box` reproduced the numeric medians. Cold means a new guest, not a flushed host page cache.

| Median per job | Fresh boot | Memory restore |
|---|---:|---:|
| Launch to serial acknowledgement | 349.51 ms | 32.24 ms |
| Build phase | 4.688 s | 4.709 s |
| Test phase | 2.377 s | 2.426 s |
| Cargo test virtual reads | 413.55 MiB | 405.08 MiB |
| Within rustdoc windows | 10.43 MiB | 2.05 MiB |
| Disk preparation through cleanup | 7.963 s | 7.908 s |

Median load API + paused confirmation was 5.22 ms, **not** time to usable guest. Median prewarm to readiness was 681 ms, pause/create/confirmation 1.236 s, seed including teardown 2.070 s. The full RAM/state pair occupied 2,147,532,800 bytes by allocated blocks. Diagnostic root preparation, seed and two smoke checks together cost 2.434 s per group outside the per-leg interval. Per-leg time excludes common checkout and receipt verification. Restores won only 4/8 pairs; paired savings ranged from -299 to +1,458 ms. A roughly 55 ms difference of arm medians before setup is not reliable evidence for amortization, provider speedup or cutover. Do not persist the template. Prioritize the verified dependency disk and measure exact-input pre-test binaries separately before revisiting memory. No routing changes.

After removing the templates, the ordinary 4 GiB offline disk driver independently passed 57561 and 57583 (16/17 respective cases, 7.732/7.783 s VM intervals) with the same baked audit, only three members compiled and no retry. This verifies independence from RAM, not a new fault-injection test.

### R12: exact-input retries versus genuine changes

**Keep the two paths distinct.** Same private staging, JSON lock, offline network policy, queue checks and transient unit limits as R11. `kg_ram_trial.py --binary` uses push 57561 only. Create the source-free RAM template and verify two restores. Then fresh-boot a separate seed, run checks and `cargo test --workspace --no-run`, unmount work with a nonce-confirmed quiesce, API pause, sync and reflink. Seal and verify the pre-test disk before remounting and running all tests. Require native case digest and the same five harness names. Only replay this seed in the same invocation. Never use that disk as the target of a changed revision. Each new guest runs checks and tests again and rejects any Cargo `Checking` or `Compiling` records. The original disk driver still requires all workspace compilations on first builds.

Budget before copying: charge a full 4 GiB writable divergence, 2 GiB RAM file, 32 MiB source, 256 MiB allowance, allocated read-only diagnostic root and exclusive live bytes measured with Btrfs after sync, **before** creating any sibling. This is an incremental admission estimate, not a quota. Assumes no external deduplication/snapshotting of trial writes and retention of the immutable dependency base. Fail closed above 8 GiB; still sample filesystem headroom. Both trials estimated about 7,396 MiB.

**Retries under concurrent host compilation.** In the first group the seed took 15.57 s; two fresh binary replays had median 6.82 s vs 6.99 s with RAM. After shortening the pause and syncing the saved disk, `--binary --reverse` measured 16.36 s seed, 9.16 s fresh vs 9.37 s restored. RAM template seed overhead was an additional 8.63/7.46 s respectively. All eight retries passed 16 cases without recompilation. In every pair RAM reduced rustdoc-window virtual reads from 217.77 to 156.17 MiB and inclusive Cargo test reads from 254.84 to 193.24 MiB. No consistent elapsed-time benefit; do not promote RAM. These small, contended groups are not provider benchmarks.

**Invalidation.** Regression checks cover source-only reuse versus manifest, lock pin, root, driver, guest script, vendor helper and binary-layout changes, same-inode disk mutation and stale audit rejection. The receipt lookup selects an already verified dependency pair or refuses admission; there is no job-time repair or download. Only the approved A/B pins are exercised on the laptop.

**Changed-source path.** Use `kg_mbx_trial.py --changed` for native B control, A cache seed and B reuse, with a new work tree, Cargo home and target every leg. Only the private `.cache/mbx` survives A to B. Accept missing compiler breakdown only on a demonstrably unused empty initial store, never after a build. For the VM use `kg_binary_trial.py --mode changed --profile-sha256 50ddc573746ec7cdef6437d1b868b0440792ff9693dbe074e725c6759ec8a1ba`. Require both pins to resolve to the same baked proof. Boot B from a fresh dependency reflink and a real B source image. Import `mbx-home` from A's **read-only pre-test** disk; never reuse A's target. The whole disk is visible to this trusted diagnostic, not suitable across trust scopes. Subtract the A capture counters, not counters after tests. Compare exact target-qualified cases to both provider inventories. This tests the real 57561 → 57583 test-only edit, not dependency churn or general production cache hit rates.

Three native blocks and two independent guest blocks all passed 16 cases on A and 17 on B. Every B reuse recorded 13 hits, one miss, seven bypasses and zero unconsulted; A had zero hits and 14 unconsulted. Native B controls took 8.456/8.417/4.979 s, B with mbx 6.805/5.256/3.850 s. Guest A seeds took 9.986/9.784 s and guest B imports 8.172/7.466 s. Host load varied and the guest includes an extra no-run step and recovery checkpoint. Do not treat these as matched speedup evidence.

**Provider decision:** retain native routing. R4 failed latency parity. A binary retry cannot qualify as a first attempt. For Gitea, require a new reviewed pair ledger and ten matched first attempts against a native mbx control, not R4's wrapper-free sandbox. For GitHub, KG's hosted workflow and the laptop AI pilot still lack a common pinned full-suite control. No dispatch, credential changes or new registrations in R12.

### R13: persistent KG shared-artifact runner, 2026-12-18

**Live:** Gitea repository runner #51 `linux-laptop-gpu-kg-shared`, sole label `terraphim-kg-shared`, user unit `terraphim-kg-shared.service`. `kg-shared.yml` on `task/kg-full-ci` runs alongside `native-ci.yml` on push, or by input-free dispatch. Native routing and main are unchanged. Push 57636/job 104192 verified `de3f8a14910b49631fed8dbba5852847e8ed04e9` with 13 compiler hits and one miss against the 57561 seed, exact 17 cases, all four steps and the push status targeting this job. Dispatch 57638/job 104194 on the same SHA reused the five binaries, with no recompilation and all 17 cases freshly executed. Job durations 12 and 5 seconds (15 and 6 seconds from creation); different cache states, not a matched latency comparison. The initial 16-case seed and separate binary replay were offline. After publication Btrfs reported 111,906,816 exclusive checkpoint bytes and 16,515,072 exclusive extension-root bytes.

**Installation.** Keep the R12 helper set, approved Git objects in `revision`, pinned `Cargo.lock`, both Linux drivers, shared helpers and PyYAML in `~/.local/share/terraphim-kg-shared` (0700). The original verified full disks and R10 receipt are prerequisites. Only once, under the R11 transient limits, run `python3 -B -s kg_shared_job.py provision 704564dcc55a27fc0bd717aae8c4d35fcd69173e`. This seals a root with mbx and a pre-test binary layer. `test` instead of `provision` runs an existing A or B fixture and can advance the cache. The active service never provisions. Registration is once per new repository identity via stdin to `kg_shared_runner.py register`; do not re-register #51. State and exclusive run receipts live in `~/.local/state/terraphim-kg-shared`. Keep `pin.json` private (0600; `sha` full approved SHA, `runner_id` numeric). Before advancing this pilot branch, drain the dedicated service, stage the reviewed Git object and matching pin, restart this unit and verify online before pushing. The live job expects the 17-case B inventory; new test inventories need an updated checked digest. No unattended fetch of arbitrary commits or credentials inside guests.

**Reuse.** Under the persistent checkpoint JSON lock, verify the baked pair, recipe and extended-root identity. Reuse the last good pre-test image in `~/.terraphim-kg-workspace/shared-v1` via Btrfs reflink on exact SHA; otherwise use baked dependencies and copy the mbx home from the prior read-only image. Keep this within trusted KG jobs. The driver captures after `--no-run` and unmount, before test execution. Publish only after successful tests and identity checks. Sync and rotate the small `current.json` pointer before retiring the old slot. Missing or inconsistent proof fails closed. An idle poll holds no checkpoint lock. Ambiguous delivery stops the runner for inspection; check its receipt and provider assignment, never blindly resubmit. `python3 -B kg_shared_verify.py RUN SHA 51` checks provider steps, case list and push status. Stop only the dedicated service after draining to suspend this lane; the native workflow remains independent.

### R14: automatic source intake and shared provider execution, 2026-12-18

**Supersedes R13 manual staging for source-only pilot pushes.** The same #51 service now uses `serve-pilot`. `pin.json` remains the reviewed Gitea ancestry anchor (`de3f8a14910b49631fed8dbba5852847e8ed04e9`), not the incoming SHA. Only the baseline operator (`root` on Gitea), exact pilot ref and fixed four-command plan are admitted. The laptop uses its existing noninteractive Git configuration for one fixed HTTPS branch, never a task URL. Check exact membership, linear history up to 128 commits and every intervening change. Only ordinary Rust files under the three members' `src` and `tests` are accepted; no build scripts or seed layout changes. The exclusive receipt names the actual assignment SHA. The original `serve` mode still requires an exact pin.

Manifest, lock, Cargo config or seed target drift blocks execution. A detected dependency change writes a private `refresh-request.json` in the installation; `python3 -B kg_shared_refresh.py revision BASE_SHA CANDIDATE_SHA` compares local objects. A reverted edit still blocks ancestry. This is detection, not automatic rebaking. A graph change needs a compatible operator lock, reviewed vendor and artifact inventory, and a fresh verified generation. Never install missing dependencies during CI.

**Deployment and recovery.** Provision a new `shared-v2` extension using the R13 provision command; changing the bound job recipe invalidates v1. Drain #51 and switch the installation and user unit together. Keep the previous installation (`~/.local/share/kg-r13-rollback` on the laptop), v1 store, registration and receipts for rollback. The JSON lock remains exclusive during work. `current.json` now commits the active disk and its history index, retaining two prior distinct SHAs. Validate cheap identities, reuse exact binaries or import the current compiler cache, always rerun tests. Linux Btrfs tests covered rotation, eviction, corruption and preservation of the last good generation. The unit restarts on exit 75 only (connection refused before Declare or FetchTask submission), never after uncertain delivery. Do not replay a claim after an ambiguous response. The refusal path was unit-tested, not induced against the live server.

**Live push.** New linter integration target `type_references.rs` at `997df7e55cebec223d860eebf6d768ce9e693f73` was absent from the live object store before the push. Runner #51 fetched it and verified dynamically paired built/run harnesses, mandatory cases, integration and rustdoc. Run `python3 -B kg_shared_verify.py 57641 997df7e55cebec223d860eebf6d768ce9e693f73 51 --native-run 57642`: 18 identical qualified cases and both current status links, guest job 104197 (8 s, 13 hits and 1 miss), native #31 job 104198 (14 s). Native steps had queued placeholders; require all four real success exits and reconstruct separate stdout/stderr streams. Dispatch 57644/job 104200 (5 s) ran the same 18 cases with retained binaries and zero compiler lookups. These are job timestamps, not a performance guarantee.

**GitHub.** `kg-shared-firecracker.yml` on the AI feature branch uses the existing `terraphim-ai-laptop-1` listener, no checkout, and the local helper under a transient unit. Initial controller run 50276455289 verified a retained 17-case pilot image. The follow-up separates the workload from the Gitea anchor: stage the reviewed KG GitHub main object and a 0600 `github-pin.json` with `repository` = `terraphim/terraphim-kg-agents`, `ref` = `refs/heads/main`, `sha` = `654e707b33d57c0af76002f28cb21ea3e44a02ef`. The workflow checks this SHA independently of the controller commit. Gitea main `b8adbe08842e0e936c23618b239326d1a8408ac7` and GitHub main have identical trees. Both exact commits passed separate offline laptop runs with 16 matching cases and 14 compiler hits each. Hosted KG run 27200113301 tested only `--lib`; not a matched full-suite control. Neither provider's main routing changed. No native listener retired.

### R15: KG dependency promotion and parallel provider qualification, 2026-12-18

**Gitea #51.** `serve-both` retains the operator-only pilot and enables admission for the exact protected main tip anchored at `b8adbe08842e0e936c23618b239326d1a8408ac7`. The only workflow addition allowed on that chain is the reviewed blob from `task/kg-main-firecracker` (`7ad251f`). The branch passed native CI (57646); it is not merged. Check landed first-parent deltas, not just the merge commit's combined diff. Main still rejects manifest edits. After an approved merge verify with `python3 -B kg_shared_verify.py RUN SHA 51 --main`; the current library-only native main workflow cannot establish full-suite parity.

**Rebuild only on input change.** The trusted pilot now permits edits to existing member manifests with the existing operator lock, targets and locally available archives. `47ce33286fd720854ddb13d9eb6784d042ac8e53` replaced redundant serde feature declarations with equivalent workspace inheritance. Gitea 57647/104203 fetched it automatically, rebuilt offline, audited, promoted and ran 18 tests (159 s cold versus native 57648/104204 at 9 s). Verify with `python3 -B kg_shared_verify.py 57647 47ce33286fd720854ddb13d9eb6784d042ac8e53 51 --native-run 57648`. Both have case digest `79c7b72a5c6c17825f43071dc7c80bda19713a7e46fa21f040cbcf1426bf6ab9`. An empty native success URL must have a matching explicit successful job target behind it.

The initial push ran a redundant replay. The hardened path releases the parent lock before starting a bounded sibling unit (`kg_supervise.py`, 360 s runtime, 7G RAM, control-group cleanup). Its `kg_generation.py --provider BASE SHA` acquires the persistent JSON lock itself, enforces cumulative storage admission, syncs the generation and atomically publishes `generations/current.json`. Reacquire and verify the operator pin, pointer, test inventory and four exits before acknowledgment. A separate empty-cache rehearsal of this path took 217 s and returned all 18 cases. No second suite, no downloads and no automatic retry after an uncertain outcome. Two generation slots including rollback and interrupted staging are now occupied; a third requires operator review. Never remove a possibly published generation. An incompatible lock, missing archive or changed layout is not automatically resolved. Keep R14 shared-v2 for unchanged input families. Generation mode uses baked dependencies, not the shared binary cache.

**Direct GitHub.** Runner #952, `terraphim-kg-direct.service`, is restricted to KG via selected organization group 5 and the exact reusable worker `efdefffaed3e2df4886b7d327c3bcfcc3eb7a730`. No checkout, inputs or inherited secrets. `kg_shared_direct.py` executes only the staged caller `3d196fd780ef778f080dbcb26bc2315e1f65a21d`, not arbitrary pushes. Run 50279573820 attempt 1 hit a 30 s lock wait during provisioning; attempt 2 passed 16 cases in 8 s. GitHub adapters now wait up to 420 s for acquisition only. Do not retry a workload exception.

**Parallel retained binaries.** From the private live installation arm one pair with `systemd-run --user --same-dir --wait --pipe --collect -p NoNewPrivileges=yes -p UMask=0077 -p CPUQuota=600% -p MemoryMax=11G -p TasksMax=256 -p RuntimeMaxSec=275 /usr/bin/python3 -B -s kg_batch.py`. Within 240 s start the direct KG and AI controller runs. Their private socket checks peer UID, service run/attempt names and exact pins. One coordinator owns the JSON lock, budgets 8000 MiB scratch, validates two retained proofs, uses separate writable clones and witnesses two simultaneous Firecracker processes. No publication or fallback after joining. Without the socket use normal serial execution. GitHub 50279573820 attempt 3 (job 155088227811) and 50277072316 attempt 2 (155088250786) passed 16 cases each in 14 and 13 s, with 5,233,733 microseconds of confirmed overlap and distinct boots. Both logs matched the coordinator's reports. This proves concurrency, not a throughput win or automatic arbitrary-job scheduling.

**Interruption.** `python3 -B -s kg_shared_recover.py RETAINED_SHA` tests a disposable root. A real guest reset after resume on `997df7e` restored once on a fresh boot, ran all 18 cases and needed no compiler lookup. This covers guest transport loss before tests, not listener death. Never re-post an ambiguous claim or infer a retry from a failing test.

**Warm replay.** Gitea 57650/104207 on the hardened #51 used the promoted generation for `47ce332` in 8 s, four successful commands and the same 18 cases. This is one warm observation, not a performance distribution.

**Local SeaweedFS.** Run `python3 -B -s kg_distribution_trial.py root` and `python3 -B -s kg_distribution_trial.py deps` separately from the private staging installation with the pinned Weed 3.97 binary. The Filer runs on loopback in a new network and PID namespace, with no connection to Gitea storage. Root (1.5 GiB): 4.21 s publish, 4.50 s import. The initial single-stream dependency import truncated and was rejected. Strict 64 MiB ranges with sparse staging then verified all 4 GiB (15.49 s publish, 16.19 s import, sampled peak 2,581,950,464 bytes). Each trial verified SHA-256 and cleaned up. Transfer disks only, never receipts. This is an on-demand transport qualification, not an always-on mirror; Btrfs remains the warm path.

**Cutover boundary.** Retain the native workflow while qualifying a real main push. The shared #31 listener also serves non-KG projects and must not be decommissioned for a KG-only migration. Coordinate native workflow changes with existing KG PR #5. Keep the #51 identity, durable receipts, checkpoint JSON inode and previous installation for rollback. Do not change protection, make a public runner unrestricted or delete shared caches as part of cutover.

### R15.1: protected Gitea main qualified, 2026-12-18

Supersedes the R15 pre-merge state. Workflow-only KG PR #11 merged as `0f42255985bd41f519b4e078d014a1412b68bbba` with branch protection unchanged. `python3 -B kg_shared_verify.py 57652 0f42255985bd41f519b4e078d014a1412b68bbba 51 --main` verified job 104209, all four commands, 16 cases, 14 compiler hits and zero misses in 12 s. Native 57653/104210 passed in 27 s but used `--lib`; do not claim matched speedup.

KG draft PR #12 (`c9676f0`) removes only native `push`. Runner admission recognises only the exact original-to-manual blob transition on main, never an arbitrary workflow edit. The proposed manual fallback passed on #31 in dispatch 57654/104211 with all four command exits. Keep #12 unmerged: removing the trigger also drops native topic-branch checks; Firecracker currently covers reviewed main history and operator pushes, not every change. Coordinate with #5 before cutover. Do not stop the shared listener.

### R16: native main cutover, automatic pairing and job handoff, 2026-12-18

**Supersedes the R15.1 draft.** KG PR #12 landed as `315c006b9d43df4bd692e5cd5aa35a39a33a2d49`. Only `branches-ignore: [main]` was added to the native trigger. The intermediate proposal dropping all native pushes was never merged and is not admitted. Verify the landed tree delta against its first parent; no fast-forward through the intermediate draft. No branch protection changes. The shared native fleet, topic checks, PR #5 and manual fallback remain intact.

* Topic push 57657/104214 ran on native #31. The only automatic merge push was 57660/104217 on Firecracker #51: 11 s, 14 compiler hits, zero misses, four checks and 16 tests. Verify with `python3 -B kg_shared_verify.py 57660 315c006b9d43df4bd692e5cd5aa35a39a33a2d49 51 --main`.
* Native manual dispatch 57661/104218 on the same main commit passed four checks and 14 library tests. Dispatch `native-ci.yml` manually on the required ref for unsupported changes. It does not replace the full-suite result. Main still requires the operator actor, exact current tip and admitted history; a new workflow, lock, layout or manifest must be reviewed before advancing the anchor. No blanket permission for arbitrary public source.

**Gitea handoff.** `terraphim-kg-shared.service` has an `OnFailure` gate, not unconditional retry. For ordinary source and binary jobs, after running acknowledgement and source admission, persist `.handoff-executing` and launch one independently bounded `terraphim-kg-active-RUN.service`. It owns the work lock and writes `active-RUN/complete.json` after verified cleanup. Recovery checks the same receipt, attempt, pin and revision before reserving the first delivery via a durable rename. Never replay an uncertain log or terminal RPC. A missing worker outcome, damaged record or `.handoff-delivering` requires reconciliation; do not remove receipts to force a retry. A lost worker, host power loss, or a generation bake is not covered by this listener handoff.

On controlled main dispatch 57659/104216 the listener was killed after the worker started. The worker continued; `terraphim-kg-recover.service` restarted the listener and the same task (40816) completed with 16 cases, one worker, zero recompilations. `python3 -B -s kg_active.py recover RUN SHA` reads evidence only. Preserve the original state directory when rolling back; the previous helper set is `~/.local/share/kg-r15-rollback`.

**Automatic GitHub scheduling.** Install the matching user service and socket, then `systemctl --user enable --now terraphim-kg-batch.socket`. It activates on demand and waits up to five seconds for the second eligible client. Only a verified prelaunch miss or no peer authorizes serial execution with the socket present. Ambiguous errors are terminal. For rollback disable the socket when idle. GitHub direct job 155103674223 and controller job 155103698307 returned matching batch IDs, distinct boots, 16 cases each and 3,596,839 microseconds of overlap. This schedules the two reviewed GitHub workloads, not arbitrary jobs. The single-job wait trades latency for pairing; Btrfs is still the execution path.

**Generation retention.** `kg_generation.py --adopt-previous PRIVATE_POINTER_JSON` verified the original R15 evidence before attaching `gen-yvkhr0hs` behind active `gen-uxiid5rc`. New bakes can now stage a candidate without deleting rollback first. A single durable index publishes the new pair and records the precise retirement intent. Refuse unexplained files or partially removed generations. `--finish-retirement` only reconciles intact or already removed inventory. `--rollback ACTIVE_SHA PREVIOUS_SHA` swaps the verified pair and blocks new promotion until `--resume ACTIVE_SHA PREVIOUS_SHA` with the resulting pair. No live rollback was needed. Never infer an eviction candidate from timestamps.

**Durable local SeaweedFS recovery.** From the private installation with pinned Weed 3.97, run each command separately on first publication and qualification. Do not repeat publication or retained restores over existing data. The Filer starts in a private namespace per operation; only its local disk state persists. Never copy validation receipts or replace an active generation with a restored disk.

```sh
run_kg() {
  systemd-run --user --same-dir --wait --pipe --collect -p NoNewPrivileges=yes \
    -p UMask=0077 -p CPUQuota=400% -p MemoryMax=7G -p TasksMax=256 \
    -p RuntimeMaxSec=360 /usr/bin/python3 -B -s "$@"
}
run_kg kg_mirror.py publish root
run_kg kg_mirror.py publish deps
run_kg kg_mirror.py restore root --retain
run_kg kg_mirror.py restore deps --retain
run_kg kg_mirror_replay.py
```

Both restored SHA-256 values matched publication. Transfer time excluding startup was 5.65 s for the 1.5 GiB root and 19.96 s for the 4 GiB dependency disk. Stores plus retained disks accounted for 4,916,563,968 bytes. Independent replay on qualified main `0f42255` (before the workflow-only cutover) hit both restored layers, verified the baked audit and passed 16 cases including integration and rustdoc. VM time 26.089 s, service runtime 59.302 s, memory peak 2.4G, cleanup verified. This is recovery qualification, not warm CI latency. Btrfs remains primary; no remote replica or always-running Filer.

**Verification.** `python3 -B -m unittest discover`: 278 passed, 10 skipped locally. `KG_ROTATION_LINUX=1 KG_SUPERVISE_SYSTEMD=1 python3 -B -s -m unittest discover`: 167 passed, two skipped in Linux staging. All nine runtime modules and four installed units matched the checkout by SHA-256. Live previous-generation adoption was verified; rollback and retirement were tested without rotating production data.

### R17: agent-communication-protocol offline qualification, 2026-12-18

The second pilot is ACP, not FlashMap. Gitea `terraphim/agent-communication-protocol` main `a71a9d0077538b14c3161ad97608fdfdc43e00dd` has eight workspace members, 206 locked crates.io dependencies and one Terraphim registry dependency. Follow `.gitea/workflows/ci.yml`, not Cargo's default members. This is an operator benchmark, not a registered ACP runner or permission to change the merge gate.

Stage in a new private directory on `linux-laptop-gpu` alongside the existing KG installation. Supply `src` from `git archive a71a9d0077538b14c3161ad97608fdfdc43e00dd` (no `.git` or local targets). Stage `acp-guest.sh`, `acp_trial.py` and `acp_suite.py` there. Use the same native host toolchain and a separate native target; do not put a registry credential, Cargo home or native target into the VM.

```bash
set -euo pipefail
umask 077
base=$PWD
mkdir train
git clone -q https://git.terraphim.cloud/terraphim/terraphim-release-train.git train-repo
git -C train-repo archive 9b1b567d395db82beba84fc71d254e99b37c5d86 train-check release-train.toml | tar xf - -C train
(
  cd src
  export CARGO_TARGET_DIR="$base/native-target" CARGO_BUILD_JOBS=4 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
  bash scripts/train-check.sh --release >../native-1.log 2>&1
  cargo fmt --all -- --check >../native-2.log 2>&1
  cargo clippy --workspace --all-targets --locked -- -W clippy::pedantic -W clippy::nursery >../native-3.log 2>&1
  cargo test --workspace --locked >../native-4.log 2>&1
  cargo vendor --locked --respect-source-config --sync "$base/train/train-check/Cargo.toml" ../vendor >../vendor.toml
)
run_acp() {
  systemd-run --user --same-dir --wait --pipe --collect -p UMask=0077 -p MemoryMax=7G -p RuntimeMaxSec=720 \
    /usr/bin/env PYTHONPATH="$HOME/.local/share/terraphim-kg-shared" /usr/bin/python3 -B -s acp_trial.py
}
run_acp # bake
run_acp # warm qualification
```

The VM uses the existing verified full Rust root read-only. Its release gate substitutes the pre-staged pinned checker and train manifest for the script's clone step, preserving `--release` and Cargo metadata validation. No guest NIC. Bake with the real workspace, then remove all eight member outputs and project sources before sealing the dependency disk. Warm runs require the same source, checker, guest, root and disk identities, reflink the disk, rebuild workspace members and execute the full suite. Keep receipts, disk and transcripts local. A failed check requires investigation, not deleting the receipt to force a rebuild.

**Measured results.** The first bake rejected a busy source mount; exec the final unmount in a new shell to release the script descriptor. The first warm test run exposed two real `protocol_knowledge` doctest link failures (`rust-lld: -plugin-opt=`). The test boot now explicitly supplies `RUSTDOCFLAGS=-Clink-arg=-fno-use-linker-plugin`, without changing the baked dependencies. Do not drop those executable doctests.

* Native host with an empty target directory took approximately 22/1/77/98 s for train/fmt/Clippy/tests. Host mbx reported zero Clippy and test hits. Its optimized profile differs from the unoptimized guest; initial provisioning overlapped other work. Do not infer a cold speedup.
* The successful 3 GiB bake used 1.1 GiB allocated, 86.631 s VM time, 104.974 s total service time. Two fresh warm boots took 9.683 and 9.831 s (10.075 and 10.297 s service time, each 1.6G peak). Both checked and compiled all eight local members, no registry builds. All 137 tests across 22 targets matched the native case inventory, zero ignored, SHA-256 `981dd00155e1ced06624f086a8a6abc7ca021128a48f545401c12d8a409e1602`. The second VM spent 0.39 s in train, 0.11 s in fmt, 2.16 s in Clippy and 6.56 s in the test phase including compilation.
* The same native commands with the complete existing target took 2.198 s, no crate rebuilds. This is a stronger cache than the guest dependency-only disk. Keep native CI authoritative. Next compare a pre-test artifact layer against this warm control and measure changed-source runs before proposing a shadow lane.
* Linux `python3 -B -s -m unittest discover` passed 289 with four skips. Four mutations of the real transcript (registry rebuild, missing member check, failed case, wrong doctest target) were rejected. Local focused tests passed; full macOS discovery encountered ENOSPC. No provider registrations, workflows or KG caches changed.

### R18: ACP pre-test disk and changed-source replay, 2026-12-18

Retain R17 as the dependency-only control. The new private Btrfs layer includes the exact release sources and 15 test executables after `cargo test --workspace --locked --no-run`, before any tests. Preparation took 18.239 s including one full disk hash. The 3 GiB logical disk used only 62.41 MiB exclusive space (`btrfs filesystem du`); 1.04 GiB was shared with the parent. Never publish a writable clone or treat preparation as a test result. The same local JSON lock covers each invocation. Require the original verified dependency receipt, root, kernel, guest script, exact pre-test recipe and read-only disk identity. The fixed `same` command means replay the sealed revision, not check an incoming arbitrary ref.

**Real delta.** On the R17 release replay the five Rust files under `crates/protocol-core` from Gitea task #41 (`9c1be81f72330ce549f3f648edc058d88e85a339`), changing only the integration test import to the released crate name. This is a pinned overlay, not the historical branch build. It adds 13 tests including `dedup_conflict`. The full native tree and guest delta are independently pinned. No manifest or dependency changes. Explicitly clean `terraphim-protocol-core` before applying the additive/modifying overlay; this does not implement general deletion handling or automatic change classification.

From an ACP checkout containing that object, after staging the updated ACP scripts alongside the R17 installation (including `acp-guest.sh` unchanged), run once in a fresh R18 directory:

```bash
set -eo pipefail
git archive 9c1be81f72330ce549f3f648edc058d88e85a339 crates/protocol-core/src/{dedup,envelope,error,lib}.rs crates/protocol-core/tests/dedup_conflict.rs | ssh linux-laptop-gpu 'set -e; umask 077; cd ~/.local/share/acp-r17; mkdir r18; mkdir r18/delta; tar xf - -C r18/delta; sed -i "s/^use protocol_core::/use terraphim_protocol_core::/" r18/delta/crates/protocol-core/tests/dedup_conflict.rs'
```

Then on the laptop:

```bash
set -e
cd ~/.local/share/acp-r17
export PYTHONPATH="$HOME/.local/share/terraphim-kg-shared"
python3 -B -s acp_native.py
for mode in prepare same changed control; do
  systemd-run --user --same-dir --wait --pipe --collect -p UMask=0077 -p MemoryMax=7G -p RuntimeMaxSec=180 \
    /usr/bin/env PYTHONPATH="$PYTHONPATH" /usr/bin/python3 -B -s acp_pretest.py "$mode"
done
ACP_R18_LOGS="$PWD/r18" python3 -B -s -m unittest test_acp_pretest
```

Repeat only `same`, `changed` and `control`; archive each JSON and log separately, away from native numbered logs. Eleven distinct VM boots passed. Times below are harness wall seconds, including disk setup and cleanup but excluding service startup. Median receipt validation was 7.495 ms. No external crate rebuilds. All Cargo tests and executable doctests ran on every replay.

| Guest input | Runs | Median | Range | Member builds | Matching native cases |
|---|---:|---:|---:|---:|---:|
| Exact release, pre-test | 5 | 5.650 | 5.594–34.307 | 0 | 137 |
| #41 overlay, pre-test | 3 | 9.802 | 9.781–10.142 | 7 | 150 |
| #41 overlay, dependency-only | 3 | 10.385 | 10.362–10.839 | 8 | 150 |

First exact replay coincided with elevated host I/O pressure and remains in the results. Native warm command totals were 1.911/2.049 s unchanged and 14.651/14.362 s changed; the host uses an optimized profile and mbx, the guest an unoptimized profile. Do not infer a provider speedup. The release dependency-only regression took 9.882 s in the VM (10.239 s service). The changed suite digest was `31b06f70c26b633fc2fe01cf65720a97e5aa0e9f82daccff1b6023efedcd7bc9` in both guest modes and native runs. The retained layer saves limited time on a core change because seven of eight members rebuild. Keep native CI authoritative. Compare matched compiler profiles before considering provider cutover.

Local discovery passed 284 tests with 13 skips; Linux discovery with real R18 logs passed 293 with four skips. Negative checks rejected incorrect build inventories, a missing test, an old suite, stale recipe and repeated preparation. No change to ACP upstream or the KG listeners.

### R19: ACP optimized Gitea shadow and disk admission, 2026-12-18

**Scope.** Gitea runner #52 is a repository-only dispatch listener, not a main gate. `task/acp-fc-shadow` at `d3b50fa8ccedf735d5a2516efcb36d5bc9fef66a` adds only `.gitea/workflows/acp-shadow.yml`; removing it from the archive reproduced the R17 release digest. Require the pinned actor, branch, revision, first attempt, no inputs, exact label and four commands. No task-provided shell or checkout in the VM. The sealed source is correct only for this pin. Native ACP push CI remains authoritative.

**Rebuild and replay.** In a separate private `~/.local/share/acp-r19` stage the R17 source, checker, vendor inputs, native logs and R18 `r18/` delta, control and native reference transcripts. Install `acp*.py` and `acp-*.sh`; use the same KG helpers via `PYTHONPATH` as R18. Create `matched-profile` before baking; do not copy disk receipts between profiles. Repeat R17 bake and R18 preparation in this directory. DEV and TEST use opt-level 1, debug 0 and debuginfo stripping; keep the rustdoc linker workaround. The profile is part of the recipe. Pre-test preparation took 20.640 s. One optimized observation per mode:

| Input | Harness seconds | Workspace builds | Tests |
|---|---:|---:|---:|
| Exact release | 3.183 | 0 | 137 |
| #41 overlay | 13.623 | 7 | 150 |
| #41 dependency-only control | 15.081 | 8 | 150 |

No external compilations. On the exact boot, guest uptime at train, format, Clippy, test and done was 0.36, 0.65, 0.78, 1.23 and 2.89 s. Test execution took 1.66 s; receipt validation took 7.566 ms. The #41 overlay is still offline only. Neither these single observations nor native push vs precompiled dispatch establish a general speedup.

**Deployment.** Register once using `python3 -B -s acp_listener.py register` with repository registration token on stdin only. Keep `.runner` under private `~/.local/state/terraphim-acp-shadow` and the exclusive `pin.json` (`runner_id`, `sha`) in the installation. Check `acp_job.binding()` against the sealed checkpoint before enabling `terraphim-acp-shadow.service` via user systemd. Do not re-register the installed runner. Each assignment starts a separate 180 s worker without provider credentials. The worker claims the attempt before admission; a known lock timeout or capacity refusal fails without reporting any successful steps. Unknown execution, failed postflight, interrupted claim or ambiguous delivery requires reconciliation, never automatic resubmission. A listener restart can consume the original worker receipt; this does not cover worker or host loss. To withdraw, drain the queue and worker, check claim and handoff state, then `systemctl --user disable --now terraphim-acp-shadow.service`. Preserve receipts and native CI.

**Live checks.** Native #31 run 57669/job 104227 (32 s) and shadow #52 runs 57670/job 104228 (4 s) and 57671/job 104229 (5 s) produced the same 137 cases, zero ignored, including executable doctests. Both shadow VMs rebuilt zero crates. The latter completed after a controlled listener SIGKILL during execution: one worker, one boot, one terminal delivery. Recheck with:

```bash
for run in 57670 57671; do
  python3 -B acp_verify.py 57669 "$run" d3b50fa8ccedf735d5a2516efcb36d5bc9fef66a 52
done
```

**Capacity.** `checkpoint_preflight.admit` inherited a 128 GiB free-space floor from the original host pilot, not a VM allocation. It uses the lower of Btrfs minimum estimated free space and statfs. KG charges up to 8 GiB (the two-VM path budgets 8,000 MiB), so needs 136 GiB. Keep that policy. Only ACP exact replay uses a 4 GiB allowance: complete divergence of a 3 GiB reflink, 32 MiB input, 16 MiB log and 976 MiB margin. Require 132 GiB at admission and retain unallocated, metadata, global reserve and growth checks under the persistent local JSON lock. This is not permission to bake or run concurrent VMs at that threshold. The optimized pre-test disk used 45.37 MiB exclusive. A smoke measurement after VM exit but before cleanup found 4.70 MiB exclusive scratch including 352 KiB on the writable clone; this is not a peak bound.

**Maintenance and final replay.** Initial conservative free space was 128.15 GiB. Under the same lock, removed only approved inactive clients `target/debug` and `target/release` outputs and the two R16 quarantined restore copies after checking identities and hashes. Kept proofs privately, revalidated the live receipt and both local SeaweedFS stores. Recreate the quarantined copies before repeating R16 independent replay. Free space fluctuated across the 136 GiB threshold, so previewed and ran the approved `mbx gc --max-size 50GiB --json`. It removed 8,862,806,672 logical action-store bytes and no target, incremental or generated bytes. Conservative free rose by 1.75 GiB during GC; logical accounting is not physical recovery. Both guards passed afterwards, with 137.58 GiB conservative free at follow-up versus `df` reporting 144 GiB. Monitor this margin; GC is not automatic and the reserve was not lowered.

After adding definite pre-launch refusal handling, dispatch 57674/job 104233 matched 57669 again (137 tests, 0 rebuilds, 6.750 s harness under sampling). The maximum of 62 Btrfs exclusive scratch observations was 4,931,584 bytes, not a guaranteed upper bound. All 12 installed ACP files matched. `python3 -B -m unittest discover` passed 309 with 13 skipped; Linux `ACP_R18_LOGS=$HOME/.local/share/acp-r17/r18 python3 -B -s -m unittest discover` passed 318 with four skipped. Ruff and ShellCheck passed; UBS found zero critical findings and 20 warnings. No ACP main cutover or GitHub registration.

### R20: automatic ACP source qualification and proposed main handoff, 2026-12-18

**P0: keep R19, add a separate source route.** The listener accepts pushes only from the reviewed actor (`root`) on the exact configured ref, first attempt, no inputs and the same four command payload. Preserve the dispatch pin and `~/.terraphim-checkpoint-probe.json`. After draining #52 and checking all handoff markers, install the ACP runtime together in `~/.local/share/acp-r19` (including `acp_source.py`). The private mode-0600 `auto.json` must contain exactly `{"runner_id":52,"branch":"task/acp-fc-auto"}`. Restart only the ACP user service. Each assignment now records the route before launch. Recheck the local policy before recovery, log delivery and terminal acknowledgement. Do not recover an in-flight pre-upgrade job with a newer listener.

**P1: actual source intake and offline execution.** Only Git on the host uses the existing noninteractive helper to fetch the fixed Gitea repository and ref. A fresh bare object store lives in per-run scratch. Require the assigned tip, reviewed ancestor in the bounded history, and standard regular files only. Compare the full Git trees, not just the last diff. Only non-executable Rust source additions, edits and deletions under the eight compiled members' `src` and `tests` directories are variable. Reject changes to the train checker, registry settings, dependency graph, lockfile, build scripts and workflows; native fallback and a separately verified bake/policy update are required for those changes. Limit materialization to 512 files, 1 MiB each and 8 MiB total. No Git metadata, task credentials or network in the VM.

Every automatic push uses a fresh 3 GiB Btrfs clone of the optimized **dependency-only** image. Copy the complete selected tree, including the active workflow. Require all eight workspace checks and compiles and no external builds. Never overlay a general change onto stale workspace binaries. Only the original R19 exact dispatch may reuse the compiled workspace and 4 GiB allowance. New source runs use the full shared 8 GiB budget, including host fetch, plus the unchanged 128 GiB reserve. Verify train, formatting, Clippy, tests, executable doctests and cleanup. Require all original targets and at least 137 passing tests with none ignored, allowing extra integration targets. Compare complete target-qualified case digests with native logs, not just totals.

**P2: proposed retirement, not activated.** `task/acp-fc-main` at `d037b813a3b07f95ea134968afd16be3ce90f3cc` starts from `a71a9d0`, never from the qualification branch or the #41 overlay. It changes only the two Gitea workflows. The proposed tree passed a separate offline boot from Git objects (15.357 s VM, 137 cases, 8 workspace and 0 dependency builds). This was not a main push. The runner independently requires the reviewed two workflow blob IDs, release ancestry and a separate private `main.json` containing exactly `{"runner_id":52,"branch":"main"}`. **Leave it absent until cutover approval.** Ensure operator-only trusted main pushes, unchanged reviewed workflows and sufficient disk headroom before enabling. Missing policy or unexpected actors can halt this dedicated listener for reconciliation. Native pull requests, topic pushes and manual dispatch stay available. For an unsupported change use native `ci.yml` dispatch on the exact ref and verify the resulting SHA; this is manual, not automatic fallback. If reverting after a future cutover, restore the original native workflow and remove the main-only workflow via a reviewed change, drain #52, then withdraw only the main policy. Do not delete pending receipts.

**Evidence.** Push `9ccfe0704af3733a237abb54cfc7eae478eff5fd` ran on #52 as 57676/104235 in 14.734 s harness (137 tests). Push `19e901d4bd183bec32440ea371f3bd2f56e17b1d` ran as 57678/104237 in 29.188 s harness under competing native compilation (150 tests). The five-file overlay digest was verified against R18 before pushing. Both rebuilt all eight workspace members and zero external dependencies, with receipt validation of 8.782 and 10.044 ms. The corresponding native runs are 57677 and 57679; never compare queue time with VM time. Repeat the paired check from the infrastructure directory:

```bash
python3 -B acp_verify.py --push 57677 57676 9ccfe0704af3733a237abb54cfc7eae478eff5fd 52
python3 -B acp_verify.py --push 57679 57678 19e901d4bd183bec32440ea371f3bd2f56e17b1d 52
```

With `ACP_AUTO_REPO` pointing at the qualification checkout, local discovery passed 328 tests with 13 skips, including real Git object materialization. Linux discovery with `ACP_R18_LOGS` passed 336 with five skips. All 13 installed files matched. Ruff, actionlint and whitespace checks passed, UBS reported zero critical findings and 24 warnings.

### R21: selective ACP execution, dependency generations and recovery, 2026-12-18

This supersedes R20's unconditional rebuild and manifest refusal. On `linux-laptop-gpu` drain #52, check `kg_handoff.pending` and `.claiming`, preserve the R20 runtime (`backup-r20`), install the tested ACP Python modules and `acp-select.sh` with the listener stopped, then verify hashes and restart `terraphim-acp-shadow.service`. Never substitute a changed runtime for an outstanding handoff. The dispatch pin, local JSON lock and R20 source budget remain unchanged. A 540 s worker has a cumulative 480 s execution guard, 360 s bake and 120 s test VM limits. The listener waits at most 565 s within the 10-minute workflow.

**Reuse.** For a matching manifest key use the verified pre-test disk. Compare every materialized file to the pinned release; on a private reflink clean changed members against the old target list, replace their complete directories, sync reviewed workflows and let Cargo invalidate dependents. Reject missing changed builds, unexpected dependencies, incomplete target inventories or an unchanged rebuild. The historical #41 tree (19e901d) passed 150 tests with seven workspace builds in 14.709 s harness; the workflow-only proposal passed 137 with no rebuild in 4.676 s. These are single observations, not a controlled comparison with native or with the contended R20 run.

**Offline generations.** Only accept changes within the approved registry, lock, feature and member policy. New registry identities, changed checksums, arbitrary paths, scripts or workspace layouts need separate review and vendor provisioning. For an eligible manifest delta, bake from the pinned local train and vendor tree without networking. Clean the workspace and remove sources, then run the real suite from a fresh copy of the candidate. Only after success promote the sealed disk and checksum-indexed receipt in `generations/`. Retain the two most recently used generations; validate identities on reuse and bind private job evidence to the retained entry. A corrupt index, changed disk or orphan fails closed. The zero dependency counter describes the test phase, not a cold bake. No periodic global mbx deletion: the earlier 20 GiB collection was one-time only.

**Local recovery.** Run `acp_mirror.py publish deps`, then `publish pretest` from the R19 directory using the separate `~/.local/share/acp-r21` helpers and KG runtime on PYTHONPATH. The host-only seal, two rootless loopback SeaweedFS stores (`acp-r21-mirror`) and fresh restore directory (`acp-r21-restore`) are separate. Never overwrite an existing store or restore. Use `restore deps` followed by `restore pretest`; require both approved 3 GiB digests and new identities, including the restored parent binding. One pre-test download timed out in graceful shutdown before retention. After checking the seal, store and empty target, allowed 90 s rather than 35 s to drain (observed 40 s). Both restores passed. Stores plus restored copies used 3,335,262,208 allocated bytes at verification. With the installed runtime, common verified root/kernel, baseline source and native logs, both independent VMs matched all 137 native cases: dependency disk 14.507 s VM with eight workspace builds; pre-test disk 2.973 s VM with zero. No external rebuilds. This is local disk recovery, not host-loss recovery or a backup of future generations.

**GitHub controller only.** Group 6 selects only AI repository 698304144 and the immutable `acp-firecracker-worker.yml` at `349bcd0edcd98538fd63c2c9b7015c0cecd285c7`. Runner 953 has a separate listener and `terraphim-acp-direct.service`. The caller triggers only on its own path on this feature branch. No private source mirror, checkout, input, inherited secrets or guest logs. The fixed helper runs the sealed local release, not the latest Gitea tip. GitHub run 50310549656/job 155187419703 passed on #953; a fresh private `github-last.json` proved 137 tests and zero rebuilds in 3.633 s. The unrelated Sentrux workflow failed on that push.

**Gitea qualification and handoff.** On the isolated #41 pilot, 5af0ed5 replayed the optional wasm-bindgen edge from before #37, adapted to the renamed release crates. The first generation ran for 143.542 s including baking. Replaying that same fetched SHA took 14.790 s with the unchanged sealed entry, eight workspace builds and no test-phase external builds. Both matched native's 150 cases. Restoring the dependency graph in 8445b13 produced the exact original #41 Git tree. Selective run 57689 rebuilt seven members, matched all 150 cases, and took 26.845 s harness (28 s provider versus 24 s native). A cache hit does not guarantee a speedup.

Activated the separate 0600 `main.json` from R20 after draining #52 and verifying the reviewed head and base. Protected main disables direct and force pushes, permits merges only by root, requires `native-ci / build (pull_request)` and blocks admin override, outdated branches and rejected reviews. Merged Gitea PR #48 without bypass. Merge `ff2dabdbb1a72e8be13ef0cf06a74bad0fc10a23` exactly matched the two-workflow candidate tree `e89c1a450e6ed6645c1bdafed44d4f6a6826af90`, not the pilot. Its only push job was #52 run 57691/job 104251 (5 s provider, 3.864 s harness, zero builds). Native `ci.yml` manual fallback on main was #31 run 57692/job 104252 (4 s), with the identical target-qualified 137 cases. Keep native topic and PR checks, and use manual dispatch on the exact ref for unsupported changes. Roll back via the reviewed workflow reversal described in R20, not by disabling the worker first.

```bash
python3 -B acp_verify.py --push 57688 57687 5af0ed53837d587bf31c7c55c4f52705cf785f02 52
python3 -B acp_verify.py --push 57690 57689 8445b13f8da297cf46ebf9b4eda14882d9cf4752 52
python3 -B acp_verify.py --main 57692 57691 ff2dabdbb1a72e8be13ef0cf06a74bad0fc10a23 52
```

Discovery: 362 passed/13 skipped locally with `ACP_AUTO_REPO`, 368 passed/7 skipped on Linux with `ACP_R18_LOGS`. Ruff, ShellCheck, actionlint and installed file checks passed. Scoped Python UBS: 0 critical, 77 warnings. Conservative free 142.21 GiB, no Btrfs device errors. Keep raw evidence and host JSON private.

### R22: changed-tree pre-test reuse and automatic disk retention, 2026-12-18

**P0 — preserve the real gates.** Protected ACP main still uses #52, with native topic/PR checks and manual fallback. No workflow, runner identity, trust boundary or main change. Fresh SHA-bound intake still runs on every push. An ordinary release-tree replay uses the existing selector. Changed manifests still use R21's dependency-generation route, never stacked with a cold workspace prime. The new workspace path applies only to Rust changes against the pinned release manifests. Train, formatting, Clippy, all workspace tests and executable doctests run in a fresh VM even on a cache hit. No cached test result or RAM snapshot.

**P1 — reuse exact compiled trees.** `acp_workspace.ensure` keys admitted file paths, contents and executable bits (including workflows), verified parent receipt and guest scripts, not commit IDs. On a miss, `acp-prime.sh` cleans changed packages on a pre-test reflink, builds harnesses with `--no-run` and verifies the exact executable inventory. Shut down, check the disk and test a second reflink. Only successful qualification permits hashing and publishing the pre-test disk, never the writable test clone. A hit validates the receipt and immutable file identity without reading the full image. The private report binds the retained entry. `primed` counts builds during preparation; `workspace` requires zero builds. The reported VM phases describe the final test boot, while `total_s` includes preparation and sealing. Two clones share the same 8 GiB source budget and lock.

**Evidence.** The #41 overlay at 8445b13 took 23.452 s to prime then 3.766 s warm, both 150 tests. The unchanged main tree passed 137 tests in 3.727 s. On the isolated pilot, replaying the historical envelope immediately before 1247391 produced 149 tests, seven workspace builds, no external builds, 26.986 s harness (28 s Gitea vs 15 s native). Reapplying the real regression test restored the exact original tree under a different SHA. The new job found the prior pre-test layer, ran all 150 cases in 4.083 s with zero builds and tied native at 5 s provider time. Three additional fresh boots of that tip took 4.156, 3.777 and 3.901 s, median 3.901 s, with the same private receipt, distinct boots and no prime. Cold jobs are not faster than native in this sample. Recheck from `infrastructure/firecracker-rust-ci`:

```bash
python3 -B acp_verify.py --push 57695 57694 1a8d3bf538c7fbb2ba355d230016005bad2226f3 52
python3 -B acp_verify.py --push 57698 57697 3fd202fa3a11ab702087c2b5ab5585a4edc084ea 52
```

**P2 — capacity.** `terraphim-acp-retention.timer` runs every 15 minutes. Both `generations/` and `workspaces/` retain at most two sealed entries each. Below 140 GiB conservative free, preserve each newest entry and retire at most the previous one per store, rechecking free space between stores. Only act under the existing JSON lock with verified histories and identities. Busy lock skips collection; inconsistent state stops for review. No global cache, mirrors or installed release layers are collected. Run `PYTHONPATH=$HOME/.local/share/terraphim-kg-shared /usr/bin/python3 -B -s acp_retention.py --dry-run` from the installed R19 directory. Live checks saw busy during replay and kept both workspaces and the one dependency generation at 142.16 GiB free. Exclusive workspace sizes were 39.82 and 39.74 MiB. Pressure deletion was tested with private sparse files, not forced on production.

**Operations.** Drain #52, confirm no claim or handoff, preserve R21 in `backup-r21`, stop only the ACP listener and install the new runtime and prime script together. Check hashes, pins, binding and retention dry run before enabling the timer. To withdraw, stop the timer, drain again and restore the prior runtime without deleting receipts, policies or disk stores. Local and Linux discovery ran 394 tests (13 and 8 skipped respectively). Ruff, ShellCheck, systemd unit verification and scoped UBS passed (0 critical, 24 warnings). Local coverage was 61% across six runtime modules without counting child-process and real VM checks.

### R23: overlap cold sealing and measure the fleet, 2026-12-18

On an ACP workspace miss, hash the immutable pre-test disk while running the full suite on a separate disposable reflink. Read through a checked, non-symlink descriptor, bound the child to 90 seconds, reap it on failure and recheck identity before publication. Both tests and seal must succeed. Hits still use cheap identity checks. Drain #52 and check claims and handoffs before restoring `acp_workspace.py` and `acp_pretest.py` together from `backup-r22` under the existing lock if rollback is needed. Leave stores and policies intact.

Four same-tree VM + hash trials (150 cases each) took 10.088, 7.047, 7.161 and 10.110 seconds in serial/overlap/overlap/serial order. Mean saving: 2.995 seconds in this phase only. The real pilot push took 19.925 seconds cold (seven workspace builds, 149 cases), then 4.220 seconds on the restored #41 tree (zero builds, 150 cases). Both matched native case inventories without external compilation. Gitea wall times were 21 vs 5 seconds cold and 5 vs 4 warm; neither beat native. Recheck from `infrastructure/firecracker-rust-ci`:

```bash
python3 -B acp_verify.py --push 57701 57700 f13b365d2c300823378678114a82bc35bb7649e2 52
python3 -B acp_verify.py --push 57703 57702 ede407ae146835b57ba127af3358acd736800947 52
python3 -B fleet_budget.py  # on the Linux host
```

The read-only auditor measures selected visible listener configuration, not actual usage or job environments. On 16 logical CPUs, three native Gitea listeners each configured eight Cargo jobs under one eight-core slice, with two distinct explicit target/build overrides. Of six GitHub listeners, two shared a separate eight-core cap and four had no inherited quota. Only the two capped GitHub listeners and all three Gitea listeners had both mbx executable and shim paths. GitHub Cargo parallelism was unspecified. No fleet limit or listener migration is implied. Preserve scoped routes and native fallback until shared-target concurrency, aggregate limits and rollback are proven.

Runner #38 logged 36 dedicated status-writer HTTP 403s across 11 revisions of one unrelated repository in a 24-hour window. No per-job writer errors were observed. The checkout tries the per-job writer after a dedicated failure; journal silence is not proof of provider delivery. Reconcile exact job contexts and target URLs with the repository owner before changing scope. No permissions changed. Raw pilot and fleet measurements remain local. Discovery ran 401 tests locally and on Linux (16 and eight skipped respectively); scoped UBS reported zero critical findings and one warning.

### R23.1: reject a common writable Cargo target, 2026-12-18

**Do not remove target separation for #3733.** The offline KG canary exposed a false green. Two networkless sandboxes mounted different pinned sources at `/work/project`, ran `/mbx test --workspace --no-fail-fast --locked` concurrently (four Cargo jobs each) and checked complete target-qualified case digests against native 57561 and 57583. Each experiment used a disposable store, the private JSON lock, the R12 vendored dependencies and Btrfs reflinks. No live runner configuration was changed.

- With one explicit writable `CARGO_TARGET_DIR` and a shared mbx 1.32.0 compiler cache, both Cargo commands exited successfully. B (0226cb7) ran A's (704564d) 16 cases instead of 17 in both rounds, with no compilation for B. Reproduced with a primed cache. Four incorrect B results across four pairs; inventory gate exited 2. Waiting for Cargo's lock did not establish source identity. This tests a common explicit target, not every mbx-managed layout.
- With separate writable targets and a fresh shared store, one process failed with `File exists` during setup. Reading stats first did not prevent it. Initialize with one real build before concurrency. Discard that build's target and use fresh reflinks of the dependency seed.
- With that primed shared compiler store and separate targets, two independent experiments each ran two concurrent pairs. All eight inventories matched (16 and 17), including doctests. First pair overlap 2.009 and 1.906 seconds; each store reported six hits. The second pairs had zero builds. These are test-command trials, not proof of a fleet-wide environment or complete CI.

Share verified dependencies and compiler objects, not a mutable target across revisions. Qualify per-job reflinks or immutable exact-input generations with both providers before withdrawing any production overrides. Keep the current routes until then.

### R24: Core offline pilot, 2026-12-18

**Scope.** Operator replay only. No new listener, workflow, provider permission, host quota or production route. The existing KG kernel and immutable root remain unchanged. Core pins Rust 1.99.0, so the private work disk carries the laptop's matching toolchain, including rustdoc, plus offline vendor sources, release train checker and actual Core workspace. The two `--all-targets` commands do not include a separate doctest phase.

Main fc1bca4f22 passed native 57664 but did not qualify offline. The first replay rejected seven localhost HTTP failures and a throughput benchmark which fetched a staging URL. No cases were filtered. The guest now enables only `lo` (no virtio NIC), and Core branch `task/fc-core-offline` changes both benchmark loads to the tracked full `term_to_id.json` via `local_example_full()`. This changes the benchmark dataset; do not compare scores across the change. Native 57706/job 104266 on #31 and both VM replays used the same pilot SHA `adc65e679d62120e7b50a27764cce532ec9ad996`.

**Reproduce.** On a trusted operator machine run `python3 -B -s core_native.py PRIVATE/native.log` from `infrastructure/firecracker-rust-ci` with the read-only provider environment. Transfer only the verified log to a fresh 0700 pilot directory on linux-laptop-gpu. Do not send provider credentials to the VM. Set `CI` below to the installed runtime directory with the matching Core, ACP and KG helper modules. `CORE_REPO` is a local Git checkout containing the pinned object. `TRAIN_TREE` contains `train-check/` and `release-train.toml` from 9b1b567d395db82beba84fc71d254e99b37c5d86 (same sealed inputs as ACP). Keep the command working directory private and distinct from the runtime.

```bash
umask 077
export PYTHONPATH="$CI"
bash "$CI/core-stage.sh" "$CORE_REPO" "$TRAIN_TREE"
python3 -B -s "$CI/core_trial.py" --bake >bake.json
python3 -B -s "$CI/core_trial.py" >warm.json
```

Staging runs both workflow provenance gates in a private detached export and vendors both lockfiles offline. Fresh Linux staging reproduced all five input digests. The 4 GiB sparse work image uses the optimized dev/test profile. Under the existing JSON lock the bake checks train, fmt, Clippy with warnings denied, workspace build and both test compilations with `--no-run`. Validate 48 workspace and 11 feature-lane executables. The candidate is not a result. Keep `bake.log` with its private receipt. Replays check identity and run on a disposable reflink; only a clean boot matching the native target-qualified cases, ignored outcomes and Criterion IDs qualifies. The first bake was validated against the final executable inventory checker before replay. No complete image hash on warm runs. Refuse unexpected inputs, leftover candidates or missing evidence; provision a fresh directory instead of overwriting anything.

**Result.** Optimized preparation took 255.596 s guest time. Two distinct boots took 37.341 and 36.904 s with no compilation or checking events. Both passed 848 tests, matched two ignored tests and 217 Criterion test-mode successes (151 workspace, 66 feature-enabled automata). Digest `853668e9418ec87932715c929b33af162d6929cd836ab65855a95d169373a3e1`. The first boot reached workspace tests at 2.09 s and automata at 31.81 s. Native provider elapsed time was 199 s including compilation, so this is not a warm-to-warm speed comparison. No RAM snapshot. To withdraw, stop invoking the pilot; all native routes remain unchanged. A provider shadow job and a warm native comparison are still outstanding.

### R25: Catalog Gitea shadow and ring-free Meta, 2026-12-18

**Admission.** For the new small-project lane require `[lints.rust] unsafe_code = "forbid"` and no `ring` package anywhere in the pinned Cargo.lock before baking. The lint applies to the project's own targets, not third-party sources. Core's R24 workspace bake compiled `ring` through the remote-loading tests, so do not deploy that pilot. A downstream library consumer does not inherit those dev-dependencies. No Core listener was registered. No change to KG or ACP routing, base root, kernel or global Cargo configuration.

**Catalog.** `terraphim/grok-build-model-catalog` branch `task/catalog-fc-shadow`, SHA `7dffdcb96d83b248aaa834c857dac0a7d2656f8a`. On linux-laptop-gpu the enabled user unit `terraphim-catalog-shadow.service` uses `~/.local/share/fc-r25/pilot`, a private `pin.json` for runner 53 and this exact SHA, and separate `~/.local/state/terraphim-catalog-shadow` credentials and handoffs. Only the reviewed branch, actor, trigger, workflow and command are admitted. No provider command is interpreted. A separate systemd worker runs without inherited credentials; recovery consumes the durable report and original boot log without starting a second worker. The listener claims delivery before writing provider logs. Reconcile any uncertain claim with the provider; do not blindly resubmit.

The 2 GiB Catalog disk allocated 904 MiB. It includes the installed 1.99.0 toolchain and rustdoc. Bake 8.337 s; two warm boots 0.966/0.917 s. Keep rustdoc flags identical for bake and replay: injecting the ACP doctest-only flag caused `cargo doc` to regenerate the index. Automatic push 57709/job 104270 on #53 ran in 2 s provider time (0.966 s VM), matching all 22 tests and the rustdoc index with no warm build events. Native push 57710 was *skipped* (not a pass): #31 rejected the repository name. With operator approval added only `grok-build-model-catalog` to `RUNNER_ACTIVE_REPOS` on idle #31, restarted and checked the effective list. This shared runner matches basename, not owner. Native dispatch 57713/job 104274 on the same SHA passed in 13 s with 21 Compiling and 9 Checking events. This is not a warm-native comparison. Verify with `python3 -B -s catalog_pair.py 57713 57709 53 PRIVATE/live-57709.log` using the original assignment log. To withdraw the shadow, drain its assignments and disable the dedicated unit. Keep the native fallback. To undo only the allowlist change, remove that one entry while drained; the private pre-change backup is `env.bak-pre-catalog-20261218`.

**Reproduction.** Use fresh private directories with `umask 077`. Export each pinned revision as `src` via `git archive`; run `cargo vendor --locked --offline ../vendor` from `src` using a complete operator cache. Transfer only source, vendor and verified reference log (`native.log`). Catalog uses the R24 tool tree as `tool`; Meta uses `/usr/bin/dirname` in `tools/` and the existing root toolchain. Include the matching ACP launcher and `acp-guest.sh` alongside the Core and small-project modules; put the ACP and KG helper directories on PYTHONPATH. Run `python3 -B -s small_trial.py PROJECT --bake` once, then `python3 -B -s small_trial.py PROJECT` for each fresh boot (`catalog` or `meta`). Keep the original bake transcript, disk and receipt. The existing JSON lock and 4 GiB envelope cover the at-most-3-GiB work disk, reflinked inputs and small serial/input volumes. The 128 GiB free-space floor is unchanged. The earlier 8 GiB reservation correctly aborted a Meta attempt when headroom dropped. No RAM snapshot or network interface.

After updating the idle listener, warm dispatches 57717 (#31) and 57718 (#53) each took 1 s at provider resolution. Both had zero build events. The 0.967 s VM matched all 22 cases on a new boot. This demonstrates parity, not a warm speed advantage.

**Meta.** `terraphim/meta-skill` branch `task/ring-free-ci`, SHA `426cb9f081bece059a878c3dbdff55c15b115078`. The original rolegraph 1.20.4 enabled remote loading and compiled `ring`; stopped that bake without publishing a checkpoint. Intermediate 2.x pilot 04d3f9b verified local-only loading. Native mirror resolution failed on 57711 and 57714, then 57715 passed using a temporary lock-keyed vendor step. Added the three missing crates.io archives to `terraphim-mirror` with exact pre/post checksums (rolegraph 2.0.1, automata 2.1.0, rolegraph_core 0.1.1). Confirmed Cargo downloaded all three via the mirror. No first-party registry repack or overwrite.

Final pins are **3.0.0** for types, automata, rolegraph and Markdown parser plus transitive rolegraph_core. The shared mirror already held all five. Unsaved `Document` values now set `content_hash: None`. Lock shrank from 219 to 151 packages without `ring`, `reqwest` or `rustls`. Restored the unmodified native workflow and removed the temporary step. Push 57716/job 104277 on #31 passed without a checkout override (96 s provider job). Offline `meta3` bake 129.524 s, disk 936 MiB allocated. Two replays in 1.719/2.076 s matched that native transcript, including all 28 tests and complete 5/5 golden-query JSON. A third boot using the new native log pin passed in 1.568 s. Zero warm rebuilds. These are VM times, not Gitea shadow jobs; Meta still uses native CI. No production cutover. Retire the superseded pre-policy Catalog, intermediate Meta and inactive ring-dependent Core candidate disks only; preserve the private evidence and the two final candidates.

### R26: Meta provider pilot and Catalog routing proposal

Meta `task/meta-fc-shadow` at `5df7fa2afa5a3f370306b13a39989ac1f032a87c`
adds only `.gitea/workflows/meta-shadow.yml` to the ring-free 3.0.0 parent
`426cb9f`. Before registration run `python3 -B -c 'import meta_source; import sys; print(meta_source.verify(sys.argv[1]))' /path/to/meta-skill`
from `infrastructure/firecracker-rust-ci`. This verifies raw parent, workflow
blob and complete sealed source digest once. A new revision requires a new
review; do not replace the pin alone. Jobs bind the exact workflow SHA to the
parent's receipt and immutable disk identity, not a fresh checkout or rebuild.

Repository runner #54 on linux-laptop-gpu uses `terraphim-meta-shadow.service`.
Install the shared `catalog_{listener,active,job}.py` and `meta_source.py` in
`~/.local/share/fc-r25/meta3` alongside R25 helpers, native reference and
candidate. The installed path selects the project, not job input. Use the
R25 registration procedure only for a new installation, substituting the Meta
repository, label `terraphim-meta-shadow`, private state
`~/.local/state/terraphim-meta-shadow`, and actual returned ID. Never reuse
Catalog state or register again after an ambiguous response. Stop only the
Meta service to pause polling after draining; native CI remains automatic.

| Event | Native #31 run / job time | Meta #54 run / job time | Guest | Total native / shadow |
| --- | --- | --- | --- | --- |
| Push | 57722 / 1s | 57721 / 2s | 1.719s | 4s / 5s |
| Dispatch | 57723 / 2s | 57724 / 3s | 2.170s | 4s / 4s |

Both fresh boots matched 28 named tests, zero ignored and the entire 5/5
golden evaluation. Neither route rebuilt. No warm speedup demonstrated.
Recheck with `python3 -B -s meta_pair.py 57722 57721 54 /private/guest.log`
using `active-57721/started/guest.log` from the Meta state directory.
For offline regression set `META_PAIR_FIXTURES` to the private R26 directory
with projected run/job tuples `57721.json`, `57722.json`, provider logs
`104282.log`, `104283.log` and `guest.log`; set `META_REPO` and `CATALOG_REPO`
to local repositories containing the reviewed Git objects.

Catalog `task/catalog-fc-cutover` at `5b2c313` is **not ready to merge**.
`python3 -B catalog_cutover.py /path/to/catalog 5b2c313` proves the two
trigger edits and identical nine non-workflow files against `7dffdcb`.
Native push 57720 on #31 matched the prior 22-test guest inventory; there
was no new shadow assignment. The proposal keeps native topic pushes, PRs
and manual dispatch. Runner #53 still admits only the pilot, not main.
Before switching, support reviewed main trees and changed-source compilation,
verify the actual merge tree and fallback, and protect main. PR #9 changes
both data and tests: if included, qualify the new inventory and checkpoint
instead of reusing this proof. Neither repository's main route changed.

### R27: changed-source layers on both existing listeners

`task/catalog-fc-delta` (`d08a94d`) applies the exact data and invariant-test
blobs from PR #9 (`5381680`) on the R25 safe manifest, not the PR's full tree.
`task/meta-fc-delta` (`614e450`) adds a CLI contract test for NaN, infinity and
an out-of-range evaluation threshold on the ring-free 3.0.0 parent. Native
#31 runs 57726/57727 passed in 4s/6s including local compilation. These are
the private reference transcripts, not the same-SHA warm comparisons below.

| Project | Pre-test VM | Exclusive Btrfs | First replay | Layer push native / shadow | Guest | Cases |
| --- | --- | --- | --- | --- | --- | --- |
| Catalog | 2.523s | 6.99 MiB | 0.967s | 57730 1s / 57729 2s | 0.967s | 22, including 27 models |
| Meta | 2.620s | 2.68 MiB | 1.669s | 57732 1s / 57731 2s | 1.669s | 29 plus 5/5 eval |

Times for VMs exclude host admission, disk sealing and provider queues.
Both warm native jobs were faster by one second of provider job time.
Including queues Catalog took 2s native / 4s shadow and Meta 5s / 2s.
The storage figures are `btrfs filesystem du -s` exclusive extents at
qualification, not the logical sizes of the 2 and 3 GiB disks.

Provision in separate private `~/.local/share/fc-r27/{catalog,meta}` directories
with the reviewed commits in local bare `objects/` and original native bytes
in `native.log`. Use the same Python paths as R26 with the matching project's
helpers. From each directory run `python3 -B -s /path/to/small_layer.py PROJECT --bake`
once, then without `--bake`. `small_delta.stage` checks the baked tree,
unchanged paths and modes, frozen manifests, lock, workflows, scripts and
fixtures. Only existing Rust files and Catalog data are eligible; the exact
reviewed overlay digest is also required. The R25 image stays read-only.
Only Catalog's local package is cleaned in the reflink. Meta's test-only
change must compile and expose the new case without rebuilding release.
No dependency builds are accepted. Tests run only after sealing, in a
separate VM. Keep the JSON lock, original root, kernel, vendor and toolchain.

Before enabling a layer check `small_delta.verify_workflow(repo, project)`
and `catalog_job.binding(workflow_sha)` in the matching installation. The
workflow-only children `ae880f4` and `03eb226` select `task/PROJECT-fc-layer`;
install `small_delta.py`, `small_layer.py` and the updated shared listener,
worker and job modules. Require a private sibling `layer.json` containing
`runner_id` and `sha` for this child **in addition to** the original pin.
Do not register again. Warm jobs and recovery check receipts and identities,
not full disk contents. A regenerated disk needs a newly reviewed digest.
Verify with `python3 -B catalog_pair.py --layer 57730 57729 53 GUEST_LOG`
or `python3 -B meta_pair.py --layer 57732 57731 54 GUEST_LOG`.

During the upgrade an idle Meta poll left `.claiming` on stop. With the
service inactive, no local handoff, no new provider run and #54 idle, the
operator archived the marker under exclusive lock. Never clear an uncertain
claim automatically. SIGTERM now drains the poll; both services were stopped
during a poll, checked for no residual claim/handoff and started again.
Original dispatches 57733/57734 and layer dispatches 57735/57736 all passed
with distinct boots and zero builds. The new layer dispatches took 0.967s
and 1.618s in the guest. No main routing changes. These are reviewed pins,
not automatic admission for new merge trees or arbitrary changes.

### R28: automatic source checkpoints on two Gitea topic branches

The existing #53 and #54 listeners now accept `task/PROJECT-fc-auto` in
addition to the R25/R26 and R27 pins. No per-commit operator pin is needed.
Native #31 still runs independently. Both mains remain unprotected and
unchanged. Do not route main through either pilot: actual merge trees are
not qualified, and neither workflow nor source policy admits main.

| Project / revision | Native push | Cold shadow | Bake VM | Hit dispatch | Hit VM | Exclusive Btrfs | Cases |
| --- | --- | --- | --- | --- | --- | --- | --- |
| Catalog `33240e9` | 57739 2s | 57738 9s | 2.622s | 57742 2s | 0.966s | 6.95 MiB | 23 plus docs |
| Meta `40780ef` | 57741 3s | 57740 19s | 8.641s | 57743 3s | 1.668s | 36.11 MiB | 30 plus 5/5 eval |

Provider seconds exclude queueing. Each hit reused the same receipt in a
fresh VM and matched its native push case by case. The pushes exercised
GLM 5.3 versus Flash context windows and partial skill ID rejection. Both
preparations built only their own package. All four test VMs rebuilt nothing.
Hit job times matched the native pushes, not a native warm rerun. Cold jobs
were slower. Meta removed 42.8 MiB in the local test/dev clean and spent
4.59s rebuilding the dev binary. About 7.5s elapsed from the bake log's last
write to the disk receipt. A disposable same-SHA trial skipping that clean
took 2.764s bake VM (10.130s host preparation), 1.718s test VM, same 30
cases. Not deployed: prove stale-mtime invalidation for every changed target
first. Consider overlapping the seal with the disposable VM as in R23.

Install `small_auto.py`, `small_intake.py`, `small_inventory.py` and the
updated `catalog_listener.py`, `catalog_job.py`, `core_trial.py` in each
R27 installation after draining. Create private directories under
`~/.local/share/fc-r28/{catalog,meta}` and a mode-0600 `auto.json` beside
`layer.json` with only `runner_id` (53 or 54) and `ref` (full auto branch
ref). Leave the parent receipts and JSON lock in place. Disable by draining,
checking claims and handoffs and withdrawing only that policy. Preserve
completed evidence and cached disks for recovery. No new registration.

On miss fetch only the fixed HTTPS branch into private bare storage. Require
exact tip, R27 ancestry within the 128-commit fetch, reviewed workflow bytes,
unchanged modes and file set, and a nonempty overlay. Only existing top-level
Rust integration tests and, for Catalog, `src/lib.rs` and `data/catalog.json`
may change. Manifests, lockfile, toolchain and other inputs stay frozen. A
Btrfs reflink of the R27 layer supplies the offline compilation environment.
Seal before testing a fresh clone; publish only after the original inventory
and all additional cases pass. Three entries per project maximum, no automatic
eviction. Full stores reject new misses. Hits and completion recovery validate
local identities and receipts without a fetch or disk rehash. Verify exact
native parity separately with `python3 -B catalog_pair.py --auto-sha SHA 57739 57738 53 GUEST_LOG`
or `python3 -B meta_pair.py --auto-sha SHA 57741 57740 54 GUEST_LOG`.
Private `SMALL_PAIR_FIXTURES` holds `PROJECT/{live,hit}` captures, not Git.

### R29: Zed extension, offline native and WASI qualification

`terraphim/zed-terraphim` is the next repository. Its real Gitea workflow
covers a native and a `wasm32-wasip2` build without a browser or remote
service. Editor is a separate candidate: its browser and Trunk checks are
not covered here. Main `07924fb` had an incomplete failed run 51760; the
available log ends after native Clippy, not a proven compiler failure.
`task/zed-fc-offline` at `9111ad35ecd96663f8a9ab95050143ce88cbadf7` adds
only `unsafe_code = "forbid"` for first-party Rust. No `ring` in Cargo.lock.
This does not eliminate unsafe internals in third-party Zed API bindings.
No change to main, release credentials, CI routes or runner registrations.

Native #31 run 57746/job 104308 passed on this exact revision (47s provider,
41.385s workflow). On `linux-laptop-gpu` the original networkless Firecracker
root and kernel booted a 3 GiB work image. Catalog's Rust 1.99.0, rustdoc and
component linker plus the installed 1.99.0 WASI target were reflinked; all
96 locked archives were available locally. `zed_tools.stage` supplied 29 MiB
of packaging and guard tools. No guest installation or registry access.

The first 44.869s bake passed compilation. Its replay passed tests but failed
artifact comparison: eight embedded vendor paths yielded a 357461-byte file
instead of 357893. Preserve the rejected evidence. A release-only rustc
path remap on a clone of this pre-test image reproduced the actual native
artifact byte for byte. No host registry is mounted. The corrected bake took
5.427s (29 release build events, 45.38 MiB exclusive to the clone, 1.56 GiB
shared). Fresh replays took 2.013s and 2.004s with no compilation. Both
passed fmt, locked offline fetch, Clippy for native and WASI, 75 named Rust
tests, the empty doctest harness, release WASI build, architecture guards
and all 34 Python packaging tests. These are guest times, **not** comparable
provider timings. The WASM SHA-256 is
`a4a153fd212b0534a91a88e9ec5f441116cd6f0cf1842597c2424a4825c014e8`.

For a new private staging directory use the pinned Git archive in `src`,
`kg_vendor.vendor` output in `vendor`, Catalog `tool` plus matching
`lib/rustlib/wasm32-wasip2`, `zed_tools.stage(Path('tools'))`, and exact
job log bytes in `native.log`. Require `zed_trial.INPUTS` digests. From
`~/.local/share/fc-r29/final` with the R25 pilot, ACP and KG helper paths
on PYTHONPATH, run `python3 -B -s zed_trial.py` for a fresh replay. Use
`--bake` only in an empty candidate store; `--bake --from-seed ABSOLUTE_DIR`
is restricted to the original R29 receipt. The verified final disk digest is
`d1bbee704761349f400e86a3122ac8b16d029f9b32283adb2f236fdda9ff6d0f`.
Keep `ZED_EVIDENCE_DIR` private (policy.log, bake.log, guest.log). Before
routing, prove a workflow-only child of the policy revision and compare a
live shadow push with same-SHA native CI. Retain native fallback.

### R30: Zed repository shadow deployed on linux-laptop-gpu

Gitea #55 `linux-laptop-gpu-zed-shadow` is enabled for `terraphim/zed-terraphim`
only. `task/zed-fc-shadow` at `930eb894abe8d9ab4ec1e6da22bc16e41f163a7a`
adds one reviewed workflow to R29 `9111ad3`. `zed_source.verify` checked the
single parent, exact file addition, mode, blob, SHA-256 and all 69 parent
files against the sealed source. No change to main `07924fb`, release or
native CI. No automatic intake, layer branch or arbitrary provider step.

| Event | Native #31 | Shadow #55 | Job seconds native / shadow | Including queue | Guest |
| --- | --- | --- | --- | --- | --- |
| Push | 57753 | 57754 | 5 / 5 | 7 / 7 | 3.073s |
| Dispatch | 57755 | 57756 | 5 / 5 | 6 / 8 | 2.921s |

Two different boots, 75 named Rust cases, empty doctest harness, 34 Python
packaging tests, both architecture guards and no compilation on either side.
Both guest hashes match the same-SHA native 357893-byte artifact checked
separately on the laptop. Equal warm job times, no provider speedup shown.
The two saved completions passed recovery validation without starting VMs;
this is not an interruption drill. Run `python3 -B -s zed_pair.py 57753 57754 55 GUEST_LOG`
or use `57755 57756 55` with the dispatch guest log. Keep `ZED_PAIR_FIXTURES`
(push and workflow_dispatch), `ZED_REPO` (Git objects) and R29 logs private.

Install only in `~/.local/share/fc-r29/final`. Keep the R29 disk, receipt,
`native.log`, `zed-guest.sh`, `zed_suite.py`; install the updated `zed_trial.py`,
`zed_source.py`, `zed_job.py`, shared `catalog_active.py` and `catalog_listener.py`.
Use the matching `acp_trial.py` **and** `acp-guest.sh`, Core trial, bake,
source and suite modules and small trial and suite helpers in this directory.
Use the service PYTHONPATH for the other dependencies. Check `zed_job.binding()`
and `catalog_listener.worker.ZED` before startup. Preserve the private state
`~/.local/state/terraphim-zed-shadow`, registration and `pin.json` binding
runner 55 to the workflow child. Do not register again. The listener and
supervised worker select the job implementation by installation path, never
from task data. Catalog and Meta installations were not replaced. To withdraw,
stop new pilot submissions, drain `terraphim-zed-shadow.service`, check claims
and handoffs and disable only this unit. Preserve unresolved evidence.

### R31: Editor native workspace and WASM compilation (offline only)

`terraphim/terraphim-editor` topic `task/editor-fc-offline` at `b20b3a28`
adds `unsafe_code = "forbid"` to all five packages and passes the resolved
Chrome executable from `tools.sh` to WebDriver. The stock driver otherwise
selected system Chrome 158 although PATH and ChromeDriver matched at
145.0.7632.75. No dependency or routing change. No `ring` in the lock.

Use a private directory on linux-laptop-gpu. Stage a Git archive as `src`,
the 214 checksum-matched laptop archives via `kg_vendor.vendor` as `vendor`,
R29 `tools`, and the R25 Catalog `tool` plus 1.99.0 `wasm32-unknown-unknown`
standard library. Reuse the existing root, kernel, rustdoc and JSON lock.
Use R31 modules before R29 final, R19 and KG shared on PYTHONPATH. The
private `native.log` pin is the merged offline host control at `e28f36aa`;
the only child delta was four CI browser scripts. Native ran the guest Cargo
commands directly, not the credential-bearing provider environment.

Run `python3 -B -s editor_trial.py --tmpfs --bake` then omit `--bake` to
replay from a new sparse copy in the same mode-0700 tmpfs directory. Keep
`native.log`, `bake.log`, candidate and private receipt together. On Btrfs
omit `--tmpfs` for mandatory reflinks; never silently fall back. Scratch mode
requires 8 GiB available on tmpfs, caps growth there, retains the shared lock
and the 4 GiB replay allowance above the 128 GiB Btrfs floor. No other lane
can request this mode. The initial on-disk trial hit the 8 GiB source reserve;
a scratch attempt also stopped when unrelated Btrfs writes consumed that
reserve. No incomplete candidates were reused. Live installations unchanged.

The networkless bake took 190.062s, including workspace Clippy, native test
compilation and 70 WASM test executables. Fresh VM times were 32.756s and
33.085s, zero Cargo builds, 684 passing cases across 108 harnesses including
doctests, none ignored. The first test phase took 30.44s including 13.63s
in review_regressions. This is unoptimized, not a provider speed comparison.
`EDITOR_EVIDENCE_DIR` selects the private evidence for regression tests.

Separately on the host, all 59 headless Chrome binaries (181 cases, including
both benchmarks) and locked Trunk release passed with 107 runtime assets and
both WASM modules. Gitea #31 run 57759 failed on UpdateLog after reporting
Clippy. Run 57760 matched all 684 named Rust cases but only 58 browser
binaries passed. `web_trim_cuts` timed out loading WASM without a result;
three direct replays of that exact provider-built module passed both cases
in 0.26/0.24/0.23s. Do not increase the test budget, count replays as CI,
or promote until a full provider job and browser/Trunk guest parity pass.
No Editor runner registered.

**Storage and recovery.** Retired only the two R21 disposable restore disks
after checking original identities; retained receipts and SeaweedFS stores.
The operator-approved one-time `mbx gc --max-size 20GiB --json` and later
`10GiB` removed 6,693,591,947 and 11,915,462,636 logical bytes; neither
removed managed targets. Actual free-space changes were much smaller. These
are not per-job operations. Conservative free space after persistence was
136.11 GiB: very little margin for new 8 GiB source jobs. Check before growth.

`~/.local/share/fc-r31/candidate.ext4.zst` is the 730,678,745-byte local
archive; keep `archive.json`, `native.log` and `bake.log` private. Check the
archive identity, pinned recipe and local receipt before restoring. Extract
under the JSON lock into fresh private tmpfs with at least 26 GiB free
(the inherited base check needs >16 GiB even with the live copy allocated).
Verify the new 4 GiB disk SHA-256 against `disk_sha256`, check ext4, chmod
0400 and issue a new candidate receipt for its own identity, not the retired
bake inode. An initial restore hit the inherited free-space check; after
removing duplicate temporary copies the independent restore replay passed
684/684 in 29.887s, 70 WASM targets, zero builds. No RAM snapshot.
