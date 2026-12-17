# Implementation plan: local Btrfs runner checkpoints

2026-12-17 · fx · review · [Human-approved research](research-runner-checkpoints.md). 4–6 engineering days conditional on guest support. No Linear ticket or formal release/SRD. User decision: local only. No remote checkpoint storage.

## Scope and acceptance tests first

D1–D5 are the five work packages, sequenced below. **Only D1 is safe to execute now**. D2–5 require measured inputs and separate runtime approval before changing live CI. Use `linux-laptop-gpu`, never a production job. Do not touch existing checkouts on the host. No new runner protocol, service, database migration, Rust dependencies or deletions.

| ID | Test before promotion | Pass condition |
|---|---|---|
| D1 | Unprivileged real Btrfs synthetic disk, boundary and malformed accounting tests | reflink A, mutate live to B, restore A into independent C, mutate C; A and B unchanged. Reject unknown/free/metadata/reserve failures before write; cleanup owned scratch on errors. |
| D2 | Host, off and strict Firecracker contract tests in runner crates and fcctl-web | Host unchanged; no fallback execution; missing/mismatched IDs, environment mismatch and missing capability refuse before checkpoint. No credentials in artifacts/logs. |
| D3 | Disposable KVM test: sync marker A, capture, write B, terminate, load fresh VMM | guest reads A not B and RAM nonce survives. Inject ENOSPC, timeout, lease loss and crash before publication: no usable partials, no stranded paused VM. |
| D4 | Same job failure, cancellation and side-effect tests | exactly one retry of explicitly replayable failure on same inputs; no retry on ambiguity, changed digest, lease loss or external effect. Preserve original diagnostics. |
| D5 | Compare same SHA cold vs failed+retry under identical CPU/memory and cache | all original checks preserved, no earlier successful step reexecuted, retry faster than cold rerun, no residual job data. |

## Architecture and decisions

`terraphim-build dispatch → Gitea label → task worker → shared WorkflowExecutor ← GitHub webhook adapter`. Only an isolated Firecracker job may opt in. Runner owns policy and step state; fcctl owns pause, disk files and fresh VMM. `guest flush → pause → full VM state/RAM + reflink every writable disk → resume → durable local manifest → next step`. A failed step is not a checkpoint. Step means one parsed run block. Checkout and `uses:` are outside the pilot. Native GitHub Actions services are not modified.

**Avoid at all cost / eliminated options** (no Linear ticket; trace to user scope or engineering rule):

| Option | Reason and risk | Trace |
|---|---|---|
| SeaweedFS or remote restore | user chose local-only; potential disclosure | Out-of-scope: human decision D1–5 |
| Shared templates or cross-job reuse | guest RAM may contain secrets | General: job isolation D3 |
| Shell-line checkpoints or deploy replay | breaks shell state or repeats external effects | General: idempotence D4 |
| Global flags or production label changes | impacts native jobs | General: least privilege D2 |
| Differential chains or filesystem-wide snapshots | recovery complexity and unrelated retention | General: minimize state D3 |

Simplest path: prove local storage without any VMM first. Reuse existing executor, one last-good checkpoint, one guest, no general cache, no speculative APIs or performance tuning. A cold rerun is the baseline, not an automatic fallback for side effects.

## Sequence, files and contracts

### D1 — space and disk isolation (2h; independently executable)

New `infrastructure/firecracker-rust-ci/checkpoint_preflight.py` and `test_checkpoint_preflight.py` in terraphim-ai. Standard library only. `parse_usage(text: str) -> Usage`, `admit(usage: Usage, peak: int) -> None`, `probe() -> dict`. Read `LC_ALL=C btrfs filesystem usage -b /home` on the named host. Accept only recognized single-data/DUP metadata layout. Use lower of statfs and minimum estimate. Reject missing/duplicate, invalid or inconsistent counts. `0 < peak <= 8 GiB`, free minus peak >=128 GiB, device unallocated >=8 GiB, metadata remaining >=3 GiB, global reserve used zero. No root, no `/tmp` staging. User amendment: use a nonblocking exclusive lock on the persistent status JSON file itself, per [D1 specification](../docs/specs/ops/runner-checkpoints.spec.md). Fail closed on wrong host, filesystem or mount. Only a private temporary directory in canonical home on /home, 1 MiB synthetic files, conservative 16 MiB peak, `cp --reflink=always`; no copying fallback. Resample during/after, abort if metadata growth >=256 MiB. JSON result includes measurements and cleanup; errors nonzero. No VM, secrets, user-supplied paths or services. Test with `python3 -B -m unittest test_checkpoint_preflight` and `python3 -B checkpoint_preflight.py` on host. No bytecode. Synthetic success does not certify VM readiness.

### D2 — strict identity and policy (1 day; after D1)

First attest binary/source and verify compatible guest, storage paths, disk set, isolation and Redis metadata roundtrip for legacy path. In `firecracker-rust-github` reconcile local 8cda251 with laptop b3f65fd before editing. `fcctl-web/src/api/llm.rs`: strict request must reject absent, unauthorized, unavailable or unaddressable VM before running code. Advertise strict capability only after tests. No secrets via command strings; initially limit to public fixtures, refuse required unsupported environment. In `terraphim-ai/crates/terraphim_github_runner/src/workflow/vm_executor.rs` validate returned VM ID and real nonempty snapshot ID; remove invented IDs. `workflow/executor.rs`: `enum CheckpointPolicy { Off, LocalRequired }`; `fn validate_checkpoint_mode(is_vm: bool, requested: bool, capable: bool) -> Result<CheckpointPolicy>`; reject requested + host or unsupported; off leaves legacy behavior unchanged. Gitea `config.rs`, `bin/terraphim-gitea-runner.rs`, `poller.rs`, `task_worker.rs` propagate operator-only `RUNNER_LOCAL_CHECKPOINTS` default off; no blanket auto_rollback. GitHub `terraphim_github_runner_server/src/workflow/execution.rs` use same opt-in path, distinguish existing legacy defaults. Contract tests beside modules. No private checkout until explicit environment transport and secret handling verified.

### D3 — transactional capture (2 days; requires D2 and measured guest budget)

`fcctl-core/src/snapshot/manager.rs`, `firecracker/client.rs`, `fcctl-web/src/api/{routes,snapshots}.rs`: internal `capture_local(job: &JobLease, step: u32) -> Result<CheckpointId>` and `restore_local(job: &JobLease, id: &CheckpointId) -> Result<VmId>` async. Authenticated owner + job lease, server-generated IDs only. Dedicated private local paths; user waived encryption after review. No live RAM capture without signoff. The 16G standard image exceeds the 8 GiB cap even before RAM; require a separately sized tiny disposable image, not relaxed floors. Reject unknown disk, external mutable mounts, unbounded writers, other guest, host overlap or insufficient hard capacity limit. Charge RAM, state, metadata, full writable disk lengths, changed extents, staging, previous checkpoint and restore copies at worst case; total <=8 GiB, D1 floors before/during/after. Enforce via existing isolated capacity limit or stop; do not enable filesystem quotas globally. Log physical delta and logical bytes, never contents. If two generations cannot fit, keep prior and fail capture.

Quiesce guest writers and flush, freeze supported filesystems, drain I/O, pause. Independent watchdog bounds pause to 10 s, resume/thaw on all errors or quarantine and destroy owned VM. Require durable reflinks plus state/RAM; resume/thaw before manifest publication. Fsync files and parent, atomic rename on same mount. Manifest v1 binds lease, repo, SHA, workflow/step digest, environment identity without secrets, kernel/VMM/CPU, device paths, hashes, timestamps. Retire previous only after publish. Load fresh unbooted compatible VMM with private writable clones at expected paths and exclusive network identity; thaw immediately, require health and marker before continuing. Never restore into running VM. Tests `fcctl-core/src/tests/snapshot_integration.rs` plus real isolated KVM drill. No restart resume: lost lease invalidates data; reap only manifest-owned stale staging after proving lease dead. TTL 1h max, stop jobs before expiry, purge on release.

### D4 — limited retry (1 day; after D3 proof)

Shared `workflow/executor.rs`, `models.rs` and `terraphim_gitea_runner/src/task_worker.rs`: `fn retry_allowed(step: &WorkflowStep, attempt: u8, lease_valid: bool) -> bool`. Default deny. Only operator-allowlisted pure local commands with known inputs, no network, artifacts, mutable services or undeclared runner outputs. Revalidate digests, lease and budgets before retry. Replace session VM handle only after successful restore; keep heartbeat, cancellation and final status single-writer. Capture/restore errors stop required mode with distinct diagnostics; never claim successful recovery. Test both adapters and cleanup on every exit.

### D5 — pilot (0.5–1 day; after D4)

Smallest Terraphim workload first. Use `terraphim-native-runner-proof` for a marker-only smoke test when a verified checkout is available (Gitea acceptance matrix #104 §2.1); none located in the searched laptop paths. First available project: `terraphim-kg-agents`, 114,913 bytes of `crates/*/src/**/*.rs` across three crates on the laptop, versus 351,573 for config-persistence and over 700,000 for core. Start with `terraphim_codebase_eval`: three files, 15,588 bytes. Local source proof (local `runner-checkpoints-kg-agents.json`): under JSON lock, reflink the three files into private scratch, run `rustfmt --edition 2024 --check lib.rs`, checkpoint, mutate disposable `manifest.rs`, restore to fresh scratch, rerun format and compare SHA-256. This is not a VM restore. Before dispatch verify repository SHA; the laptop source tree did not supply a Git revision. New opt-in `terraphim-kg-agents/.gitea/workflows/checkpoint-canary.yml` only after D2–4. Dedicated `terraphim-fc-canary` label, trusted manual dispatch, fixed commands; no secrets. Add `cargo test --offline --locked -p terraphim_codebase_eval --lib` only once measured space and offline dependencies permit. Preserve native CI; defer terraphim-build dispatch until this passes. Separate GitHub webhook fixture under `terraphim_github_runner_server/tests/local_checkpoint.rs`. Measure at least three paired runs, median time saved net of checkpoints, pause max, peak data and metadata, retry count and orphan count. Stop on regressions, invalid state, timeout or pressure. No promotion until operator review.

## Offline base pilot — executed 2026-12-17

Separate from runner dispatch or memory snapshot restore. From `infrastructure/firecracker-rust-ci`, run `bash run-kg-base.sh` (SSH, no sudo). Only the three scripts are staged in temporary home storage. The shared JSON lock `~/.terraphim-checkpoint-probe.json` holds the latest status; do not rename or remove it. The host must have the pinned 5.10.225 kernel (6.1.102 here lacks virtio MMIO command-line discovery), Firecracker 1.7.0, KVM, the kg-agents source tree, existing rustup stable (tested 1.100.1), local crates.io cache, GNU tools, e2fsprogs and Python 3.11+. Trusted pilot only; not a multi-tenant runner.

1. `kg_base.py` checks Btrfs floors and builds `~/.terraphim-kg-base/rust/disk.ext4` once from an allowlist of Rust compiler, runtime, linker, rustfmt, Cargo and guest utilities. The 1280 MiB root is read-only. `kg-init.sh` is PID 1. No NIC, sshd, shared host directory, package installation or registry credentials. This is a small test appliance, not a drop-in fcctl-web SSH image.
2. `deps/disk.ext4` (768 MiB) contains only the reduced member workspace, registry inputs, placeholder and warmed dependencies. Offline metadata reduces the original lock; each retained version, checksum and source must match. An unrelated workspace Git patch is excluded. Guest builds with `cargo test --frozen -p terraphim_codebase_eval --lib --no-run`, then cleans only the placeholder package. Do not infer full workspace feature coverage. Both layers have sibling `manifest.json` files. The kernel and init, toolchain bytes, dependency closure, manifests and flags are tracked across the two keys. A key change stops rather than silently replacing an image. Under the same lock review and retire only stale pilot layers (deps alone for dependency changes; both for toolchain changes). Do not remove the host Cargo cache. Input or image corruption requires operator review. No automatic eviction or rebuild of mismatched images.
3. Each job requires a Btrfs reflink of the warmed disk, copies in the fixture, and attaches current Rust sources separately read-only. Guest runs rustfmt and `cargo test --frozen -p terraphim_codebase_eval --lib` with 2 vCPUs and 1024 MiB. Require positive test count, clean shutdown marker, successful e2fsck, only the member compiled, and unchanged bases. SHA-256 before reuse; inode/ctime checked after. Jobs never write back to the seed. No runner changes or VM RAM capture.

First pass (local `runner-checkpoints-kg-base.json`) and repeat (local `runner-checkpoints-kg-repeat.json`): 11/11 twice, 3.024 and 3.545 seconds for guest + disk check. Second pilot 17.957 seconds including local verification and preparation, excluding SSH setup. Seed build 26.707 seconds, not an equivalent cold-run benchmark. `du -sh ~/.terraphim-kg-base` reported 989 MiB for 2 GiB logical. Existing `terraphim-kg-agents` files on the laptop lack a verified repository revision; evidence binds file hashes instead. This proves disk reuse, not resumable Actions. Next gate: isolated runner integration and deliberate step failure, not rollout.

## Isolated runner recovery drill — 2026-12-17

From `infrastructure/firecracker-rust-ci` run `bash run-kg-recovery.sh`. Measured JSON (local `runner-checkpoints-kg-recovery.json`) records installed runner hash, image IDs, guest phase results, sample runner log and all six trials. No live server, registration, workflow edits or service restart. `kg_runner.py` starts a fresh instance of the installed Terraphim Gitea runner with a private working directory, `RUNNER_VM_MODE=firecracker`, `terraphim-fc-canary`, and only the kg-agents repo. The local RunnerService fixture supplies fixed YAML and observes the real runner's status and logs. The local fcctl-compatible adapter maps only two canary commands to real networkless microVM boots; one logical VM lease spans multiple boots. There is no Git checkout, arbitrary command evaluation or production fcctl-web deployment.

`kg_recovery.py` holds the JSON lock across the experiment and `kg-step.sh` runs as PID 1 on a private root clone. Each arm builds the member once using the warmed disks, cleanly unmounts and checks the disk, then corrupts the TOML fixture and marker on the disposable work disk before running tests. Require 10 passed, `load_fixture_toml` failed, exit 101, changed fixture hash and runner FAILURE. The harness submits a distinct retry task. Replay resets from the warmed input disk and rebuilds; restore resets from a read-only Btrfs reflink made after build and runs only tests. Require original fixture hash, compiled marker, no compile at test time, 11 passed, runner SUCCESS and lease release. Only the harness schedules retries; not native Gitea resume, guest RAM restore or automatic retry of arbitrary jobs.

Three paired trials, order AB/BA/AB, same file hashes, 2 vCPUs, 1 GiB RAM. Medians are computed independently per metric; positive savings = 100 × (1 − restore/replay). No statistical significance claim.

| Metric | Full replay | Checkpoint | Change |
|---|---:|---:|---:|
| Initial task including failure | 4.875 s | 4.675 s | 4.1% faster, within observed variability |
| Checkpoint capture | none | 6.1 ms | additional work |
| Reset disk only | 21.6 ms | 26.5 ms | 4.9 ms slower |
| Retry task | 4.537 s | 1.210 s | 73.3% faster |
| Active tasks combined | 9.633 s | 5.908 s | 38.7% faster |
| Initial fetch to retry terminal, including poll gap | 12.643 s | 8.922 s | 29.4% faster |

Task times start on FetchTask delivery and end on terminal UpdateTask. Elapsed includes roughly three seconds between tasks but excludes one-time setup, image verification, and initial queue time. Entire batch took 94.335 s on the laptop. Base SHA-256 values were unchanged after the run; only the original 989 MiB cache remained. This measures the benefit when a failure actually occurs, not the net impact across routine successful CI. Live dispatch and native runner-managed checkpoints are still unverified.

## Rollback and approval

D1 remove only owned scratch; no service changes. D2–5 drain isolated label, disable opt-in, invalidate leases, purge owned data after stopping guests, verify counts and floors. No modification to shared storage or existing runners. Open: operator attestation, guest size, private storage and hard limits, VM compatibility, baseline and authorization. Mandatory gate: quick + deep concurrence or human sign-off; follow with specification before implementation. D1 success is not approval for D2–5.
