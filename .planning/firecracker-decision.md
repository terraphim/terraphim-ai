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

**Scope of edits (code paths and changelogs only — exactly what each option
unlocks):**

- `crates/terraphim_rlm/Cargo.toml` — remove the optional
  `terraphim-firecracker` dep at lines 47-57, remove the `firecracker`
  feature line at 102, and prune the surrounding comments.
- `crates/terraphim_rlm/src/executor/mod.rs` — remove the
  `#[cfg(feature = "firecracker")]` mod declaration at line 31-32, the
  `pub use firecracker::FirecrackerExecutor` at line 47-48, and the
  `BackendType::Firecracker` arms at lines 141-164 (both
  `#[cfg(feature = "firecracker")]` variants and the
  `#[cfg(not(feature = "firecracker"))]` arm).
- `crates/terraphim_rlm/src/executor/firecracker.rs` — delete the file
  (993 lines).
- `crates/terraphim_rlm/src/executor/docker.rs:747` — drop the doc comment
  that references `FirecrackerExecutor::release_session_vm`.
- `crates/terraphim_rlm/tests/e2e_validation.rs` — remove the entire file
  (it is feature-gated and only meaningful with the feature present).
- `Cargo.lock` — `cargo update -p terraphim-firecracker --precise <prev>`
  or `cargo update` to drop the optional entry from the lock file (cargo
  retains optional deps in the lock regardless of features, so a `cargo
  update` may be required to fully evict it).

**Consequences**

- Default build behaviour: unchanged (Probe A — the feature is not in
  `default`/`full` today, so nothing ships `terraphim_rlm` with the
  executor).
- Surface-area reduction: ~1000 lines of dead-or-broken code removed.
- `BackendsType::Firecracker` becomes a "compile-time disabled" backend;
  the existing `#[cfg(not(feature = "firecracker"))]` arm in
  `executor/mod.rs` would need to be kept or replaced by deleting the
  variant entirely from `BackendType` (separate, smaller follow-up).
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
  alternative; using both is the safest way to keep the existing code paths
  compiling, but doubles the dep graph).
- No code changes to `firecracker.rs` itself — the file already targets
  `fcctl_core::*` and only fails because the dep is absent.

**Consequences**

- **Not portable.** The path is on one developer machine. Any other
  contributor (or CI runner) that does not have
  `/home/alex/projects/terraphim/firecracker-rust/fcctl-core` will see the
  same `error[E0433]: cannot find module or crate 'fcctl_core'` failure.
- License concern: `terraphim-firecracker` is AGPL-3.0-or-later, and any
  usage of `fcctl_core` (assumed to be the same AGPL-3.0-or-later lineage)
  in a published crate pulls AGPL obligations into the consumer. The MIT
  `terraphim_rlm` crate would inherit AGPL conditions for any code path
  that exercises this feature, including packaging because cargo resolves
  optional deps at publish time.
- Maintenance: ongoing fragility. The path is not version-controlled in
  this repo; the upstream `firecracker-rust` crate evolves independently,
  and every rename of an `fcctl_core::*` symbol re-breaks the build here.
- Default-workspace impact: zero, because the feature is not in
  `default`/`full`. Same as today.

This option is the lowest preference per the brief and is **not**
committable as a portable solution.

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
  (lowest preference; not committable as a portable solution).

The spike commits **only** the two planning documents and does not apply
any of the source edits listed above.