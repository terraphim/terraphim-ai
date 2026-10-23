# Firecracker feature — stakeholder decision record

> Spike for `terraphim/terraphim-ai#3497`.
> Companion to `.planning/firecracker-api-mapping.md`.
> Frozen base: `440f320e6447337aa9b58827719f3406402f9490`.
> Worktree: `task/ws4-firecracker-decision`.

## Status

**PENDING** — stakeholder decision required. This document lists the three
options offered by the issue, the consequences of each, the spike's
recommendation, and the exact source edits each option would unlock. It
does **not** select a choice on the stakeholder's behalf.

## Background (one paragraph)

`crates/terraphim_rlm/src/executor/firecracker.rs` (993 lines) implements a
`FirecrackerExecutor` that depends on three `fcctl_core::*` symbols
(`SnapshotType`, `SnapshotManager`, `VmManager`) plus two more inside the
file body (`fcctl_core::firecracker::VmConfig`, `VmType::Minimal`). The
`fcctl-core` dependency is currently commented out
(`crates/terraphim_rlm/Cargo.toml:50`), pointing at a developer-local path
(`/home/alex/projects/terraphim/firecracker-rust/fcctl-core`). The only
optional dep that *is* declared is `terraphim-firecracker` (path =
`../../terraphim_firecracker`, version `1.21.3`, registry `terraphim`,
gated by `feature = "firecracker"`). Read-only probes in the companion
mapping document show that:

1. With the default feature set, `terraphim_rlm` compiles cleanly and the
   file is dead code (gated out by `#[cfg(feature = "firecracker")]` in
   `executor/mod.rs`).
2. With the explicit `firecracker` feature turned on, the file does not
   compile because `fcctl_core` cannot be resolved and the in-tree
   `terraphim_firecracker::VmManager` is a trait, not a struct, so
   `VmManager::new(...)` does not exist.

The in-tree `terraphim_firecracker` crate is a working but VM-pool-shaped
abstraction. It has `PoolConfig`, `Sub2SecondOptimizer`, `VmPoolManager`,
`VmManager` (trait), `Vm`/`VmConfig`/`VmState`/`VmInstance`/`VmStorage`/
`FirecrackerClient`/`InMemoryVmStorage`. It does **not** have a
`SnapshotManager`, a `SnapshotType`, `get_vm_ip`, `get_vm_client`, or any
real Firecracker HTTP/socket I/O (`FirecrackerClient::send_api_request` is a
stub returning `serde_json::json!({"status":"success"})`).

## The three options

### Option (a) — Delete the optional `firecracker` feature and its call sites

**Atomic recommended deletion scope (single, deterministic change-set).**

The following edits are committed together as one atomic change. There is
no partial / staged variant: either the `firecracker` feature and every
direct call site listed below is removed, or none of them is.

1. `crates/terraphim_rlm/Cargo.toml` — remove the optional
   `terraphim-firecracker` dep at lines 47-57, remove the `firecracker`
   feature line at 102, and prune the surrounding comments. Leave the
   commented-out `fcctl-core` line (line 50) and its surrounding comment
   in place; they have no effect on resolution and are cleaned up by a
   separate housekeeping commit.
2. `crates/terraphim_rlm/src/executor/mod.rs` — remove the
   `#[cfg(feature = "firecracker")]` mod declaration at line 31-32, the
   `pub use firecracker::FirecrackerExecutor` at line 47-48, **and** every
   `BackendType::Firecracker` arm at lines 141-164 (both
   `#[cfg(feature = "firecracker")]` variants and the
   `#[cfg(not(feature = "firecracker"))]` arm). This collapses the
   compile-time disabled path: there is no surviving arm and the variant
   is intentionally retained on the `BackendType` enum
   (`crates/terraphim_rlm/src/config.rs:485-487`) so that serialized
   configs that already name `"firecracker"` continue to deserialize
   without error — see "Deterministic behavior for existing Firecracker
   configuration" below.
3. `crates/terraphim_rlm/src/executor/firecracker.rs` — delete the file
   (993 lines).
4. `crates/terraphim_rlm/src/executor/docker.rs:747` — drop the doc comment
   that references `FirecrackerExecutor::release_session_vm`.
5. `crates/terraphim_rlm/tests/e2e_validation.rs` — remove the entire file
   (it is feature-gated and only meaningful with the feature present; the
   `#![cfg(feature = "firecracker")]` attributes at lines 16-17 make it
   an empty translation unit today).
6. `Cargo.lock` — a `cargo update -p terraphim-firecracker --precise VERSION`
   form is **not** applicable here: there is no canonical "previous"
   registry version because the optional dep is path-only and is removed
   from `Cargo.toml` in the same change. Use the unambiguous
   `cargo update -p terraphim-firecracker` (no `--precise`) which forces
   cargo to re-resolve and drop the package from the lock file; verify
   the result with `git diff Cargo.lock` showing the `terraphim-firecracker`
   package block removed. If a stale entry remains, fall back to
   `cargo update` (no args) and re-check.

**Deterministic behavior for existing Firecracker configuration.**

Existing user configurations that name `BackendType::Firecracker` (for
example `backend_preference = ["firecracker"]` in a serialized `RlmConfig`,
or `RlmConfig` JSON that round-trips through serde) continue to be valid
inputs because the `BackendType` variant is preserved on the enum. The
mapping table entry for `Firecracker` is therefore:

| Input | After delete (feature off, code-path removed) |
|---|---|
| `RlmConfig` JSON with `backend_preference: ["firecracker"]` | Deserializes successfully (variant still on enum). At `select_executor` time the variant falls through every arm (no `cfg(feature = "firecracker")` arm, no `cfg(not(feature = "firecracker"))` arm) and is recorded in `tried`; if no other backend succeeds, `RlmError::NoBackendAvailable { tried }` is returned with `"firecracker"` listed. |
| `RlmConfig` JSON with `backend_preference: []` (the default path, lines 119-129 of `executor/mod.rs`) | Default `backends` vec still contains `BackendType::Firecracker`; same fall-through as above. |
| New configs that set `backend_preference: ["firecracker"]` | Same fall-through. Selecting only `firecracker` and nothing else returns `NoBackendAvailable` with an explicit `"firecracker"` reason — **not** a panic, **not** a silently-wrong backend. |

The selected `Local` arm at line 236 is the explicit fallback when
`BackendType::Firecracker` is in the preference list and the executor
falls through.

**Lockfile regeneration.**

`Cargo.lock` already lists `terraphim_rlm` as depending on
`terraphim-firecracker` even under the default feature (Probe C in
`.planning/firecracker-api-mapping.md`). Optional deps are resolved at
lock-file time regardless of the active feature. After applying the
atomic deletion, regenerate the lockfile and verify the optional entry is
evicted:

```bash
cargo update -p terraphim-firecracker        # drop the package from Cargo.lock
git diff Cargo.lock                          # confirm the terraphim-firecracker
                                             # package block is removed
grep -n "terraphim-firecracker" Cargo.lock   # must return no matches
```

If the targeted update is rejected (e.g. cargo refuses because the dep is
no longer in the manifest), the fully equivalent `cargo update` is
acceptable; the verification step is the same.

**Consequences**

- Default build behaviour: unchanged (Probe A — the feature is not in
  `default`/`full` today, so nothing ships `terraphim_rlm` with the
  executor).
- Full-workspace check (`--no-default-features --features full`): unchanged
  (Probe A).
- Surface-area reduction: ~1000 lines of dead-or-broken code removed
  (993 from `firecracker.rs` plus the test file and Cargo.toml regions),
  plus three `BackendType::Firecracker` arms collapsed to zero.
- `BackendType::Firecracker` becomes a "configured but not selected"
  variant: it deserializes, falls through `select_executor`, and is
  recorded in `RlmError::NoBackendAvailable { tried }`. No follow-up
  removal of the enum variant is required, and the `BackendsType` spelling
  in the previous draft was wrong (the type is `BackendType`,
  `crates/terraphim_rlm/src/config.rs:485`).
- Future re-introduction is straightforward (revert the deletion), but
  re-introducing a working executor still requires new code in
  `terraphim_firecracker` first (see Option (b) consequences).
- Lock file churn: one optional dep tree evicted; downstream consumers
  affected by lock-file churn (none in this repo beyond the runner
  path-dep that does not import any symbols).

### Option (b) — Rewrite against the in-tree API

**Scope of edits:**

- `crates/terraphim_firecracker/` — add missing types/methods first:
  - A `SnapshotManager` struct with `create_snapshot`, `restore_snapshot`,
    `list_snapshots`, `delete_snapshot` methods.
  - A `SnapshotType` enum (or constant set).
  - Implement `FirecrackerClient::send_api_request` as real HTTP/socket I/O
    against the Firecracker REST API (currently a stub).
  - Extend the `VmManager` trait with `get_vm_ip(&str) -> Option<String>`,
    `get_vm_client(&str) -> VmClientHandle`, and a `new(bin, …)` associated
    constructor (or a `VmManagerFactory` that returns `Arc<dyn VmManager>`).
  - Add a `VmType` enum or canonical type-name string map; new
    `VmConfig` fields (or adapter) for `initrd_path`, `boot_args`.
- `crates/terraphim_rlm/src/executor/firecracker.rs` — replace all
  `fcctl_core::*` references with the new `terraphim_firecracker::*` types.
  Specifically:
  - `SnapshotType`, `SnapshotManager` imports at lines 26-27.
  - `VmManager` import at line 28 — change to `Arc<dyn VmManager>`.
  - Field types at lines 56, 60 — change to `Arc<…>`.
  - `VmManager::new(&bin, &sockets, None)` at line 163 — replace with a
    factory call.
  - `vm_manager.get_vm_ip("placeholder")` at line 246 — replace with a
    pre-allocation `Vm` and `.ip_address` lookup, or a new helper.
  - `fcctl_core::firecracker::VmConfig { … }` at lines 257-265 — translate
    to the in-tree `VmConfig` shape.
  - `create_vm(&vm_config, None)` at line 267 — drop the second arg.
  - `vm_manager.get_vm_client(&vm_id)` at lines 340, 552, 618 — replace
    with the new client handle.
  - All `snapshot_manager.{create,restore,list,delete}_snapshot(…)` calls
    (lines 558, 346, 624, 674, 703, 734, 740) — replace with the new
    `terraphim_firecracker::SnapshotManager` API.
  - `stop_vm(vm_id, true)` at line 797 — drop the second `force` arg.
- `crates/terraphim_rlm/Cargo.toml:50` — delete the commented
  `fcctl-core` line and its surrounding comment (lines 47-56).
- `crates/terraphim_rlm/src/executor/firecracker.rs` — re-fix the `E0277`
  and `E0308` errors at lines 398, 402, 435 (consequence of `get_vm_ip`'s
  inferred type).

**Adapter / snapshot contract.**

A faithful rewrite depends on the `terraphim_firecracker` adapter layer
honouring the existing `SshExecutor` execution surface
(`crates/terraphim_rlm/src/executor/firecracker.rs:368-454`): the
`vm_manager` / `snapshot_manager` plumbing is layered on top of SSH, and
the `stub_response` fallback at lines 457-484 is what currently runs in
absence of a working pool. A new `SnapshotManager` must therefore expose
the same `(vm_client, &vm_id, name, SnapshotType, Option<…>)` /
`(vm_client, &snapshot_id)` / `(Some(&vm_id))` / `(&id, force: bool)` call
shapes the existing `firecracker.rs` already uses, or the call sites
above must be edited in lock-step. The `PoolConfig` field translation at
`firecracker.rs:209-215` (which matches `terraphim_firecracker::pool::PoolConfig`
field-for-field) is the smallest non-controversial reuse point and is the
basis for the snapshot test described below.

**Linux / KVM VM lifecycle (IP / SSH / snapshot / cleanup / failures).**

The new VM lifecycle is exercised end-to-end on Linux with `/dev/kvm` and
a real Firecracker binary. Required gates (each must be a passing test
before this option ships):

1. **IP discovery.** Allocate a VM via the pool, read
   `Vm.ip_address: Option<String>` from the returned `Vm` (not by
   `get_vm_ip`-after-the-fact), and confirm the address is reachable.
2. **SSH.** `SshExecutor` connects to that address and runs a non-trivial
   command (`uname -a`, `id`); exit code 0 and a non-empty stdout are the
   pass conditions.
3. **Snapshot create / restore.** `SnapshotManager::create_snapshot` and
   `restore_snapshot` round-trip: pre-state and post-restore state of a
   known marker file in the VM rootfs are equal.
4. **Cleanup.** `stop_vm` and `delete_vm` complete without leaking
   `/dev/kvm` fds, AF_UNIX sockets under the configured `socket_dir`, or
   `data_dir` files. Verified by a per-test scratch directory and an
   `assert!(socket_dir.read_dir()?.next().is_none())` after teardown.
5. **Failure paths.** Each of the following returns the documented
   `RlmError` variant and does **not** leave a half-allocated VM:
   - KVM absent (`/dev/kvm` missing).
   - Firecracker binary missing.
   - `send_api_request` returns a non-2xx response.
   - VM boot exceeds the 30 s `SshExecutor` wait window.

**Feature check / tests.**

- `cargo check -p terraphim_rlm --no-default-features --features full`
  (must pass — Probe A parity).
- `cargo check -p terraphim_rlm --no-default-features --features 'full,firecracker'`
  (must pass — Probe B parity, with new types).
- `cargo test -p terraphim_rlm --features 'full,firecracker'`
  (unit + integration tests for the new `SnapshotManager`,
   `FirecrackerClient`, and the rewritten executor).
- An end-to-end integration test gated by `cfg(target_os = "linux")` and
  `Path::new("/dev/kvm").exists()` that performs the full
   IP → SSH → snapshot → restore → cleanup cycle against a real
   Firecracker binary supplied via `FIRECRACKER_BIN` env var.

**Rollback boundary.**

The rollback boundary is the `terraphim_firecracker` feature additions
**plus** the rewritten `firecracker.rs` **plus** the
`Cargo.toml` re-pin (which removes the `Cargo.lock` optional entry that
option (a) evicts). Reverting any one of the three without the others
leaves a broken workspace: the rewritten `firecracker.rs` references
new `terraphim_firecracker` symbols that would not exist on a revert of
only the executor; reverting only `terraphim_firecracker` leaves the
executor with a stale `use` of a now-missing type. Rollback procedure:

```bash
git revert -m 1 <merge-of-rewrite-PR>   # or
git revert <commit-of-rewrite-PR>
cargo update                            # regenerate lockfile
cargo check -p terraphim_rlm --no-default-features --features 'full,firecracker'
```

**Consequences**

- Blast radius: large. Both `terraphim_firecracker` and the RLM executor
  need to change.
- Risk: medium-high. `FirecrackerClient` does not currently talk to real
  Firecracker REST; before any RLM rewrite can be tested end-to-end, the
  client itself has to become a working HTTP/socket client. The RLM file
  currently relies on `SshExecutor` for the actual command execution and
  has a `stub_response` fallback, so a rewrite that does not add a real
  client only produces a new shape of stub.
- Maintenance: the rewrite locks in `terraphim_firecracker` as the
  canonical VM-pool abstraction; future changes to that crate must remain
  compatible with this executor.
- Timeline: multi-week. Beyond what a spike can author.

### Option (c) — Restore the developer-private `fcctl-core` path dependency

**Scope of edits:**

- `crates/terraphim_rlm/Cargo.toml:50` — uncomment the line
  `fcctl-core = { path = "/home/alex/projects/terraphim/firecracker-rust/fcctl-core", optional = true }`.
- `crates/terraphim_rlm/Cargo.toml` — add `firecracker = ["dep:fcctl-core"]`
  (replacing the `dep:terraphim-firecracker` line at 102, or as an
  alternative; using both keeps the existing code paths compiling but
  doubles the dep graph).
- No code changes to `firecracker.rs` itself — the file already targets
  `fcctl_core::*` and only fails because the dep is absent.

**Unverified prerequisites (must be resolved before this option can be
recommended).**

The following are **not** verified by this spike and are explicitly out of
scope for read-only probes on this repository:

1. **Source access.** `fcctl_core` lives at
   `/home/alex/projects/terraphim/firecracker-rust/fcctl-core` on one
   developer machine. There is no public mirror, no registry copy, and
   no revision pin in this repo. Compatibility cannot be claimed without
   first pinning the source to an accessible location (mirror, git
   submodule, or vendored tarball) and recording the commit SHA in this
   repo's `Cargo.toml`.
2. **API / revision compatibility.** The `fcctl_core` symbols referenced
   by `firecracker.rs` (`SnapshotType`, `SnapshotManager`, `VmManager`,
   `firecracker::VmConfig`, `VmType::Minimal`) are inferred from this
   side of the dep boundary only. The actual `fcctl_core` public surface,
   the transitive dep graph, and the public-vs-private item matrix are
   not accessible to this spike. Marking this option as "no code changes"
   is therefore an inference, not a verified claim, until the source is
   made accessible and compared line-by-line.
3. **License.** `terraphim-firecracker` is AGPL-3.0-or-later
   (`crates/terraphim_rlm/Cargo.toml:54-55` comment). The license of
   `fcctl_core` is assumed to share that lineage because the path
   suggests it lives next to `terraphim_firecracker`, but that is an
   assumption. Stakeholder / legal confirmation is required before any
   publication path that resolves this optional dep at package time. The
   MIT `terraphim_rlm` crate would inherit AGPL conditions for any code
   path that exercises this feature only after that confirmation.
4. **Clean CI resolution / build.** A `cargo check
   -p terraphim_rlm --no-default-features --features 'full,firecracker'`
   that resolves `fcctl_core` cleanly on a CI runner (no
   `/home/alex/projects/terraphim/...` path) is required. Until then,
   this option cannot be called "build-clean".

**Verified consequences (read-only probes on this repo).**

- **Not portable.** The path is on one developer machine. Any other
  contributor (or CI runner) that does not have
  `/home/alex/projects/terraphim/firecracker-rust/fcctl-core` will see the
  same `error[E0433]: cannot find module or crate 'fcctl_core'` failure.
- **Not the safest option.** "Safest" implies minimum surprise, but this
  option introduces a non-portable, non-pinned dep that re-breaks on
  every rename of an `fcctl_core::*` symbol upstream. The smallest
  surprise is option (a) (delete the file, no new deps), which is the
  spike's recommendation.
- **No legal obligations should be inferred from this spike.** The MIT
  ↔ AGPL interaction is conditional on stakeholder / legal confirmation
  and on the verified license of `fcctl_core`. This document does not
  assert that any obligations exist.
- Maintenance: ongoing fragility. The path is not version-controlled in
  this repo; the upstream `firecracker-rust` crate evolves independently,
  and every rename of an `fcctl_core::*` symbol re-breaks the build here.
- Default-workspace impact: zero, because the feature is not in
  `default`/`full`. Same as today.

This option is the lowest preference per the brief and is **not**
committable as a portable solution until the four unverified prerequisites
above are closed.

**Lifecycle tests required if prerequisites are closed.**

If the four unverified prerequisites are later satisfied, the lifecycle
gates from Option (b) apply unchanged: real Linux/KVM, real Firecracker
binary, IP / SSH / snapshot / cleanup / failure paths, plus a clean CI
build of `cargo check -p terraphim_rlm --no-default-features --features
'full,firecracker'` on a runner without the developer-local path.

**Rollback.**

Rolling back option (c) is a one-line re-comment of
`crates/terraphim_rlm/Cargo.toml:50` plus reverting any feature-list
change at line 102. No file in `terraphim_firecracker/` or
`firecracker.rs` is touched by this option, so the rollback surface is
narrow. The longer-term rollback — removing the AGPL-licensed
`terraphim-firecracker` registry dep — is independent of option (c) and
is **not** included in this option's scope.

## Recommendation (advisory, not binding)

The spike's recommendation is **Option (a)** — delete the optional
`firecracker` feature and its call sites. The reasoning is summarised in
section 5 of the companion `.planning/firecracker-api-mapping.md`:

- Default builds are unaffected today (Probe A).
- The feature is broken in both directions: opt-out = ignored, opt-in =
  fails to compile (Probe B).
- A faithful rewrite (Option (b)) requires new types and a real
  `FirecrackerClient` to be added to `terraphim_firecracker` first; that
  work is substantially larger than the deletion and is the right next
  step *if* the product later decides Firecracker isolation is worth
  shipping.
- Option (c) is not portable and is the most fragile option.

## Decision required

The stakeholder must choose **one** of:

- [ ] **(a) Delete** the optional `firecracker` feature and its call sites.
- [ ] **(b) Rewrite** the executor against the in-tree API (with the
  prerequisite of adding the missing types and a real `FirecrackerClient`
  in `terraphim_firecracker` first).
- [ ] **(c) Restore** the developer-private `fcctl-core` path dependency
  (lowest preference; not committable as a portable solution; compatibility
  / transitive graph / revision / license unverified until source is
  made accessible and compared).

The spike commits **only** the two planning documents and does not apply
any of the source edits listed above.

## Acceptance gates per option (post-decision)

The selected option must clear the gates below before the implementation
issue / PR is closed. Each gate is owned by a named role and produces a
written artefact (commit, log, or issue comment).

### Option (a) — Delete

| Gate | Owner | Artefact |
|---|---|---|
| Default build parity: `cargo check -p terraphim_rlm --no-default-features --features full` | Implementation PR | CI green |
| Full-workspace parity: `cargo check --workspace --all-targets` | Implementation PR | CI green |
| Feature / config / reference census: no remaining `feature = "firecracker"`, `fcctl_core`, or `FirecrackerExecutor` symbol reachable from a default build | Implementation PR | `git grep` transcript in PR description |
| Lockfile verification: `git diff Cargo.lock` shows the `terraphim-firecracker` package block removed and `grep -n "terraphim-firecracker" Cargo.lock` returns no matches | Implementation PR | `git diff` excerpt in PR description |
| Deterministic behavior for existing config: `RlmConfig { backend_preference: vec![BackendType::Firecracker] }` deserializes and falls through to `RlmError::NoBackendAvailable { tried }` without panicking | Implementation PR | Unit test `select_executor_firecracker_falls_through` |
| Revert procedure: documented in the PR description, including the `cargo update` step | Implementation PR | PR description section |

### Option (b) — Rewrite

| Gate | Owner | Artefact |
|---|---|---|
| Feature check: `cargo check -p terraphim_rlm --no-default-features --features 'full,firecracker'` passes | Implementation PR | CI green |
| Adapter / snapshot contracts honoured: call-site changes at `firecracker.rs:163, 246, 257-265, 267, 340, 346, 552, 558, 618, 624, 674, 703, 734, 740, 797` all match the new `terraphim_firecracker::*` signatures | Implementation PR | Inline PR comments per call site |
| Linux / KVM IP / SSH / snapshot / cleanup / failure lifecycle tests | Implementation PR | Five integration tests under `tests/` gated by `cfg(target_os = "linux")` and `/dev/kvm` |
| `PoolConfig` field translation still works (`firecracker.rs:209-215`) | Implementation PR | Unit test that constructs a `PoolConfig` from the executor's defaults |
| Rollback boundary: revert procedure recorded; identified that the rewrite is split across `terraphim_firecracker` and `firecracker.rs` and a partial revert leaves a broken workspace | Implementation PR | PR description section |

### Option (c) — Private restore

| Gate | Owner | Artefact |
|---|---|---|
| Pinned accessible source: `fcctl_core` mirrored, vendored, or submoduled with a recorded commit SHA in `Cargo.toml` | Implementation PR | Commit / submodule reference + new `Cargo.toml` line |
| API / revision comparison: `fcctl_core` public surface diffed against `firecracker.rs` imports (lines 26-28, 257-265) | Implementation PR | Comment in PR listing each symbol and the matching item |
| License provenance: documented license of `fcctl_core` and stakeholder / legal sign-off | Stakeholder / legal | Issue comment |
| Clean CI resolution / build: `cargo check -p terraphim_rlm --no-default-features --features 'full,firecracker'` green on a runner without the developer-local path | Implementation PR | CI green |
| Lifecycle tests (per option (b)) | Implementation PR | Same five tests |
| Rollback: documented; AGPL/MIT interaction is **not** in scope of this option's rollback | Implementation PR | PR description section |

## Post-decision owner / action

Once a stakeholder selects an option, the post-decision action is:

- **Owner:** the original author of this spike (the WS4 Pi /
  `terraphim-proxy/auto` author), per the Gitea PageRank workflow in
  `AGENTS.md`.
- **Action:** create a single implementation issue referencing
  `terraphim/terraphim-ai#3497` and titled `Firecracker feature: implement
  selected option`. The issue body must list the acceptance gates from
  the matching section above verbatim and link to this document.
- **Action:** create a `task/<IDX>-firecracker-<option>` branch off the
  merged main (after the spike's two documents are merged) and open one
  PR. The PR description must cite the implementation issue, paste the
  gate table, and link back to `.planning/firecracker-decision.md` and
  `.planning/firecracker-api-mapping.md`.
- **Close:** close `terraphim/terraphim-ai#3497` only after the PR is
  merged and all gates above are green.

## Handoff / SPIKE_COMPLETE

This is a documentation-only spike. No source edits, no CI runs, no
dependency changes, no PR opened. The two planning documents
(`.planning/firecracker-decision.md` and `.planning/firecracker-api-mapping.md`)
are the deliverable and are the only files in the spike commit.

Hand-off state:

- Branch: `task/ws4-firecracker-decision` — current head at the tip of this
  branch (see `git log -1 --format=%H`); the planning documents
  (`.planning/firecracker-decision.md` and `.planning/firecracker-api-mapping.md`)
  are the merged/current branch content and remain the single source of truth,
  so this handoff line never carries a hard-coded revision that can go stale.
- Decision: **PENDING** — three options offered, recommendation is (a)
  advisory.
- Next action: stakeholder picks one of (a), (b), (c) on
  `terraphim/terraphim-ai#3497`, then the post-decision owner creates the
  implementation issue / PR per the section above.
- Spike close criteria: this commit lands on
  `task/ws4-firecracker-decision`; the next agent runs the
  post-decision owner action; the issue is closed by the merged PR.

SPIKE_COMPLETE
