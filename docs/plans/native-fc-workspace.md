# N5–N7: native KG workspace CI on linux-laptop-gpu

This is a second repository runner, not a replacement for the [failure-injection canary](native-fc-gitea-deployment.md). Runner 49 (`linux-laptop-gpu-kg-workspace`) accepts only label `terraphim-fc-workspace`, repository `terraphim/terraphim-kg-agents`, the pilot branch `task/kg-workspace-ci` (or the opt-in shadow below), an operator-pinned local commit and the four ordered `native-ci.yml` commands. The branch changes only workflow routing and timeout. Main, the `terraphim-native` workers and GitHub are unchanged. This is not an arbitrary shell executor or an automatic checkout of unreviewed pushes.

## Lifecycle and failure policy

- `Declare` and `FetchTask` use at most four attempts on transport failures, 408, 429 and selected 5xx, with delays of 1, 2 and 4 seconds. A poll never retries the handler. IDs are deduplicated within a process, not across service restarts. Credentials and RPC bodies stay out of diagnostics. Exhausted polling falls back to systemd restart; no claim of exactly-once delivery.
- Admission checks authenticated Gitea context and bounded YAML. The runner drops the task, including credentials. Only the configured SHA goes to the operator-installed helper. Git object reads are local only. The VM has no NIC and no host home or credentials. A reviewed commit is required; serial output is evidence from a trusted guest, not remote attestation.
- The guest executes `cargo fmt --all -- --check`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo build --workspace`, then `cargo test --workspace --lib --no-fail-fast`. It syncs and unmounts the work disk between build and test. The Rust driver pauses Firecracker, takes a Btrfs reflink, resumes and verifies the saved disk before remounting.
- Only a lost test transport permits one stopped-disk restore and a new guest starting directly at test. A completed failure, timeout, partial result marker or invalid response is terminal. A torn progress line requires a confirmed killed child. The driver does not replay the build. A real negative fixture and a killed test VM are separate operator tests, not part of normal jobs.
- A successful task requires the ordered phases, all three member builds, no dependency compilation, three passing library summaries, clean stop, filesystem checks, verified immutable bases, cleanup and acknowledged Gitea logging. The status file is `~/.terraphim-checkpoint-probe.json`; keep it local and never replace the inode. Lock contention fails closed. Schedule warm-up and heavy operator checks outside the CI window.

## Image boundaries and warm-path rule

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
