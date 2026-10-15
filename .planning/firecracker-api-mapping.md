# Firecracker API mapping — RLM executor vs. in-tree `terraphim_firecracker`

> Spike for `terraphim/terraphim-ai#3497`.
> Frozen base: `440f320e6447337aa9b58827719f3406402f9490`.
> Worktree: `task/ws4-firecracker-decision`.
> Scope: `crates/terraphim_rlm/src/executor/firecracker.rs` and its bounded call sites
> in `crates/terraphim_rlm/src/executor/{mod.rs, ssh.rs, trait.rs}` and
> `crates/terraphim_rlm/Cargo.toml`.

## 1. Evidence (read-only probes)

Probes were run with unique cache roots to keep them isolated from any other
in-flight cargo work:

```
CARGO_TARGET_DIR=/home/alex/.cache/cargo-runs/packaging-ws4-20261015/target
CARGO_BUILD_BUILD_DIR=/home/alex/.cache/cargo-runs/packaging-ws4-20261015/build
```

### Probe A — default workspace build (no `--features firecracker`)

Command:

```
cargo check -p terraphim_rlm --no-default-features --features full
```

Result: **compiles cleanly**. The file `crates/terraphim_rlm/src/executor/firecracker.rs`
is gated behind `#[cfg(feature = "firecracker")]` in `crates/terraphim_rlm/src/executor/mod.rs:31-32`,
and `firecracker` is **not** in `default` nor in `full`
(see `crates/terraphim_rlm/Cargo.toml:91-105` — `default = ["full"]`,
`full = ["llm", "kg-validation", "supervision", "llm-bridge", "docker-backend",
"apple-container-backend", "e2b-backend", "mcp", "cli"]`). Under default features,
`cargo metadata` enumerates the feature graph and confirms `firecracker -> ["dep:terraphim-firecracker"]`
is reachable only by explicitly opting in.

Conclusion: today the RLM executor builds fine without the `firecracker`
feature; `firecracker.rs` is dead code on every default build.

### Probe B — explicit `--features 'full,firecracker'`

Command:

```
cargo check -p terraphim_rlm --no-default-features --features 'full,firecracker'
```

Result: **fails to compile, 9 errors**. The full diagnostics are:

- `error[E0433]: cannot find module or crate 'fcctl_core' in this scope` at
  `crates/terraphim_rlm/src/executor/firecracker.rs:26, 27, 28, 257, 264`.
  The `fcctl_core` optional dep is **commented out** in `crates/terraphim_rlm/Cargo.toml:50`
  (it points at a developer machine path
  `/home/alex/projects/terraphim/firecracker-rust/fcctl-core`).
- `error[E0277]: the size for values of type 'str' cannot be known at compilation time`
  three times around `firecracker.rs:398, 402`.
- `error[E0308]: mismatched types — expected String, found 'str'` at
  `firecracker.rs:435` (`vm_ip` is `str` rather than `String`).

The `E0277`/`E0308` errors are *downstream* of `fcctl_core` not resolving: the
in-tree `terraphim_firecracker::VmManager` is a **trait** (no `new()` method),
so the local binding `vm_manager` falls back to the **unresolved** `fcctl_core::vm::VmManager`
symbol, which then collapses `vm_manager.get_vm_ip(...)` to a non-existent
return type that gets inferred as `str`.

Conclusion: with the only declared optional dep (`terraphim-firecracker`),
the file still does not compile, because the `fcctl_core::*` imports have no
backing crate.

### Probe C — lock-file state

`Cargo.lock` lists `terraphim_rlm` as depending on `terraphim-firecracker`
even under the default feature. That is consistent with cargo's rule that
optional dependencies are resolved at lock-file / publish time regardless of
the active feature. It does **not** mean `firecracker.rs` is compiled in the
default build (see Probe A).

### Probe D — call-graph enumeration

Only one crate in the workspace actually imports types from
`terraphim_firecracker::*` by name:

- `crates/terraphim_rlm/src/executor/firecracker.rs:30`
  ```
  use terraphim_firecracker::{PoolConfig, Sub2SecondOptimizer, VmPoolManager};
  ```

`crates/terraphim_github_runner/Cargo.toml:62` declares a path dep on
`terraphim-firecracker` (`cfg(target_os = "linux")`), but no source file in
`terraphim_github_runner` references any `terraphim_firecracker::*` symbol
(it talks to `fcctl-web` over HTTP). So the runner is decoupled from the RLM
firecracker feature.

`crates/terraphim_agent/src/commands/modes/{mod.rs, hybrid.rs}` has its own
`FirecrackerExecutor` (a different struct, behind the agent's own `firecracker`
feature). That struct is **out of scope** for this spike — it is not gated
on `terraphim-firecracker` and does not touch `fcctl_core`.

### Probe E — `terraphim_firecracker` public API surface (relevant subset)

From `terraphim_firecracker/src/lib.rs:55-78` and the modules:

| In-tree re-export | Defined in | Shape |
|---|---|---|
| `VmManager` | `terraphim_firecracker/src/vm/mod.rs:124-134` | **trait**, async methods `create_vm(&VmConfig)`, `start_vm(&str) -> Duration`, `stop_vm(&str)`, `delete_vm(&str)`, `get_vm(&str) -> Option<Vm>`, `list_vms() -> Vec<Vm>`, `get_vm_metrics(&str) -> VmMetrics`. **No `new()` constructor**, **no `get_vm_ip`**, **no `get_vm_client`**, **no `stop_vm(_, bool)`**. |
| `VmConfig` | `terraphim_firecracker/src/vm/config.rs:5-16` | struct with fields `vm_id: String`, `vm_type: String`, `memory_mb: u32`, `vcpus: u32`, `kernel_path: Option<String>`, `rootfs_path: Option<String>`, `kernel_args: Option<String>`, `data_dir: PathBuf`, `enable_networking: bool`. **No `initrd_path`, no `vm_type` enum, no `VmType::Minimal`.** |
| `Vm` | `terraphim_firecracker/src/vm/mod.rs:22-33` | struct with `id`, `vm_type`, `state: VmState`, `config`, `ip_address: Option<String>`, timestamps, `metrics: PerformanceMetrics`. |
| `VmState` | `terraphim_firecracker/src/vm/mod.rs:35-49` | enum (Initializing, Starting, Running, Stopping, Stopped, Failed, Prewarmed, Ready, Prewarming, Allocating, Snapshotted). |
| `VmInstance` | `terraphim_firecracker/src/vm/mod.rs:20` | type alias `Arc<RwLock<Vm>>`. |
| `FirecrackerClient` | `terraphim_firecracker/src/vm/firecracker.rs:10-17` | struct with `socket_dir`. **Methods `create_vm`, `start_vm`, `stop_vm`, `delete_vm` exist but `send_api_request` (lines 146-165) is a stub that returns `serde_json::json!({"status": "success"})` — no real HTTP/socket I/O.** No `get_vm_ip`, no `get_vm_client`, no SSH integration. |
| `VmPoolManager` | `terraphim_firecracker/src/pool/mod.rs:23-37` | struct. `new(_vm_manager: Arc<dyn VmManager>, optimizer: Arc<Sub2SecondOptimizer>, config: PoolConfig)`. Has `allocate_vm`, `return_vm_to_pool`, `shutdown`. |
| `PoolConfig` | `terraphim_firecracker/src/pool/mod.rs:67-101` | struct with `min_pool_size`, `max_pool_size`, `target_pool_size`, `max_prewarmed_age`, `health_check_interval`, `prewarming_interval`, `allocation_timeout`, `enable_snapshots`. **All `usize`/`Duration`/`bool`** — no millisecond-suffixed fields. |
| `Sub2SecondOptimizer` | `terraphim_firecracker/src/performance/optimizer.rs:18-25` | struct with `new()`, `with_strategy`, `get_optimized_config`, `get_ultra_fast_boot_args`, `get_sub2_boot_args`. **No `prewarm_firecracker` on this type — that lives on the inner `PrewarmedResources` (line 348).** |
| `PerformanceMetrics`, `PerformanceMonitor`, `OptimizationStrategy`, `PrewarmingManager` | re-exports at `terraphim_firecracker/src/lib.rs:69-72` | present but **not used by `firecracker.rs` today**. |
| `InMemoryVmStorage` | `terraphim_firecracker/src/storage/memory.rs` | re-exported at `lib.rs:75`. **Not used by `firecracker.rs`.** |

Symbols **not present anywhere** in `terraphim_firecracker`:

- `fcctl_core::snapshot::SnapshotManager`
- `fcctl_core::firecracker::models::SnapshotType`
- `fcctl_core::firecracker::VmConfig` (the in-tree name is `VmConfig` from `vm::config`)
- `fcctl_core::firecracker::VmType::Minimal` (no `VmType` enum exists)
- `VmManager::new(&PathBuf, &PathBuf, Option<...>)` (constructor does not exist on the trait)
- `VmManager::get_vm_ip(&str)`
- `VmManager::get_vm_client(&str) -> ???`
- `VmManager::stop_vm(&str, bool)`

## 2. Mapping table (fcctl_core surface used by `firecracker.rs` → in-tree reality)

Each row references the `firecracker.rs` line where the symbol appears. The
"Status" column marks the gap explicitly per the brief.

| `firecracker.rs` use | File:line | In-tree equivalent | Status |
|---|---|---|---|
| `use fcctl_core::firecracker::models::SnapshotType;` | `firecracker.rs:26` | none — no `SnapshotType` in `terraphim_firecracker` | **API GAP** |
| `use fcctl_core::snapshot::SnapshotManager;` | `firecracker.rs:27` | none — no snapshot manager in `terraphim_firecracker` (pool has `snapshot_id: Option<String>` on `PrewarmedVm` but no public type) | **API GAP** |
| `use fcctl_core::vm::VmManager;` | `firecracker.rs:28` | `terraphim_firecracker::VmManager` is a **trait** with a different surface (no `new()`, no `get_vm_ip`, no `get_vm_client`, no `stop_vm(_, bool)`) | **SEMANTIC MISMATCH** |
| `vm_manager: tokio::sync::Mutex<Option<VmManager>>` | `firecracker.rs:56` | in-tree `VmManager` is a trait object (`Arc<dyn VmManager>`); holding it in `Mutex<Option<...>>` is awkward but workable behind a concrete `Sub2SecondVmManager` | refactor required |
| `snapshot_manager: tokio::sync::Mutex<Option<SnapshotManager>>` | `firecracker.rs:60` | no in-tree type | **API GAP** |
| `pool_manager: parking_lot::RwLock<Option<Arc<VmPoolManager>>>` | `firecracker.rs:63` | `VmPoolManager` exists with `allocate_vm` / `shutdown`; the field type is fine |
| `VmManager::new(&firecracker_bin, &socket_base_path, None)` | `firecracker.rs:163` | no constructor; only `Sub2SecondVmManager::new(socket_dir, storage)` exists (`vm/mod.rs:144`) and it ignores the binary path. Real Firecracker invocation goes through `FirecrackerClient::new(socket_dir)` which is a stub | **API GAP + SEMANTIC MISMATCH** |
| `SnapshotManager::new(&snapshots_dir, None)` | `firecracker.rs:181` | no in-tree type | **API GAP** |
| `PoolConfig { min_pool_size, max_pool_size, target_pool_size, allocation_timeout, ..Default::default() }` | `firecracker.rs:209-215` | `PoolConfig` exists but field names match (`min_pool_size`, `max_pool_size`, `target_pool_size`, `allocation_timeout`). `..Default::default()` works | **OK** (after removing `firecracker.rs`-only stub) |
| `Arc::new(Sub2SecondOptimizer::new())` | `firecracker.rs:217` | `Sub2SecondOptimizer::new()` exists | **OK** |
| `vm_manager.get_vm_ip("placeholder").ok()` | `firecracker.rs:246` | no `get_vm_ip` on the in-tree trait; `Vm::ip_address: Option<String>` is set on a `Vm` returned from `create_vm` | **SEMANTIC MISMATCH** — would need to be derived from a `Vm` record returned at allocation time, not fetched after the fact |
| `fcctl_core::firecracker::VmConfig { kernel_path, rootfs_path, vcpus, memory_mb, initrd_path, boot_args, vm_type: VmType::Minimal }` | `firecracker.rs:257-265` | in-tree `VmConfig` is a different struct (no `initrd_path`, `vm_type` is a free-form `String` not an enum) | **STRUCTURAL MISMATCH** |
| `vm_manager.create_vm(&vm_config, None).await` | `firecracker.rs:267` | in-tree `VmManager::create_vm(&self, config: &VmConfig)` — **one** arg, no second `Option<>` | **API GAP** |
| `vm_manager.get_vm_client(&vm_id).await` | `firecracker.rs:340, 552, 618` | no `get_vm_client` on the in-tree trait | **API GAP** |
| `snapshot_manager.create_snapshot(vm_client, &vm_id, name, SnapshotType::Full, None)` | `firecracker.rs:558-563` | no `create_snapshot` API | **API GAP** |
| `snapshot_manager.restore_snapshot(vm_client, &snapshot_id)` | `firecracker.rs:346-351, 624-629` | no `restore_snapshot` API | **API GAP** |
| `snapshot_manager.list_snapshots(Some(&vm_id)).await` | `firecracker.rs:674, 734` | no `list_snapshots` API | **API GAP** |
| `snapshot_manager.delete_snapshot(&id, true)` | `firecracker.rs:703, 740` | no `delete_snapshot` API | **API GAP** |
| `vm_manager.stop_vm(vm_id, true)` | `firecracker.rs:797` | in-tree `stop_vm(&str)` takes no second arg | **API GAP** (minor; the second arg was `force` in fcctl-core) |
| `terraphim_firecracker::{PoolConfig, Sub2SecondOptimizer, VmPoolManager}` (use) | `firecracker.rs:30` | names exist | **OK** |
| `super::is_kvm_available()` | `firecracker.rs:101, 770` | defined in `crates/terraphim_rlm/src/executor/mod.rs:77-79` | **OK** |
| `SshExecutor` (existing inherent + trait methods) | `firecracker.rs:32, 122-125, 410, 427, 429` | unrelated to Firecracker APIs — same file | n/a |

### Aggregate

- 5 distinct `fcctl_core` symbols are referenced: 0 map cleanly to a working
  in-tree replacement.
- 12 distinct method/function uses of `VmManager`/`SnapshotManager`: 1 has a
  partial match (`PoolConfig` construction), 11 either lack an in-tree
  equivalent or have a structurally different signature.
- The `terraphim_firecracker::*` items already imported on line 30 of
  `firecracker.rs` (`PoolConfig`, `Sub2SecondOptimizer`, `VmPoolManager`)
  exist, but the *one* place they are used (`ensure_pool`, lines 196-226) is a
  hard-coded stub that ends in `Err(BackendInitFailed { "VM pool initialization
  requires VmManager integration" })` and never returns a usable
  `VmPoolManager`.

## 3. Blast radius

Files that touch this feature today (within scope):

- `crates/terraphim_rlm/Cargo.toml:47-57, 102` — optional `terraphim-firecracker`
  dep, commented-out `fcctl-core` dep, `firecracker` feature flag.
- `crates/terraphim_rlm/src/executor/mod.rs:31-32, 47-48, 141-164, 160-164, 287-307`
  — `#[cfg(feature = "firecracker")]` arms in `select_executor`, re-export
  of `FirecrackerExecutor`, and `BackendType::Firecracker` arms.
- `crates/terraphim_rlm/src/executor/firecracker.rs` — the entire file
  (993 lines).
- `crates/terraphim_rlm/tests/e2e_validation.rs` — 12 references to
  `FirecrackerExecutor` inside `#[cfg(feature = "firecracker")] mod …` and a
  `#[cfg(feature = "firecracker")]` `mod tests { … }` per test function (all
  of the file is feature-gated at line 24-25, per the code-tree context).
- `crates/terraphim_rlm/src/executor/docker.rs:747` — only a doc comment
  (`/// Mirrors FirecrackerExecutor::release_session_vm`); no code coupling.

Out of scope (verified not to import from the symbols listed above):

- `crates/terraphim_agent/src/commands/modes/{mod.rs, hybrid.rs}` —
  independent `FirecrackerExecutor` in the agent crate (different struct,
  different feature, no `fcctl_core`).
- `crates/terraphim_github_runner/` — talks to `fcctl-web` over HTTP;
  `terraphim-firecracker` path dep is unused.
- `terraphim_firecracker/` itself — the in-tree replacement crate.

Default-workspace impact: **zero** (Probe A). The `firecracker` feature is
not in `default`/`full`; everything compiles today without any change.

## 4. Gaps

### Type / API gaps

1. **No snapshot manager.** `fcctl_core::snapshot::SnapshotManager` and
   `fcctl_core::firecracker::models::SnapshotType` have no in-tree analogue.
   `PrewarmedVm.snapshot_id: Option<String>` exists but no API to create,
   list, restore, or delete snapshots.

2. **No VM client handle.** `VmManager::get_vm_client(&str)` returns a
   long-lived client object that `SnapshotManager` accepts as its first
   argument. The in-tree `VmManager` trait does not expose such a handle.
   Restoration semantics collapse to "stop VM and start a fresh one".

3. **No `get_vm_ip`.** The in-tree `Vm` struct has `ip_address: Option<String>`
   but it is only populated if `mark_running(boot_time, Some(ip))` is called.
   `FirecrackerClient` does not currently make real Firecracker REST calls,
   so there is no live source of an IP address. `terraphim_rlm` works around
   this by waiting up to 30 s for SSH connectivity via `SshExecutor` —
   the in-tree `Vm` would have to be queried after `start_vm`, which is not
   how the current `firecracker.rs` is shaped.

4. **No `VmManager::new(bin, sockets, none)`.** The in-tree `VmManager` is a
   trait; the only constructor is on the (default-feature-unused)
   `Sub2SecondVmManager` struct.

5. **No `VmType` enum.** In-tree `vm_type: String`. Free-form names like
   `"terraphim-minimal"` are used in `config.rs:238-271`, not `"Minimal"`.

7. **`VmConfig` field drift.** In-tree has `vm_id`, `vm_type`,
   `kernel_path: Option<String>`, `rootfs_path: Option<String>`,
   `data_dir: PathBuf`, `enable_networking: bool`. fcctl-core has
   `kernel_path: String`, `rootfs_path: String`, `initrd_path: Option<String>`,
   `boot_args: Option<String>`, `vm_type: VmType`. There is no
   straightforward field-by-field translation.

8. **`PoolConfig` field translation works** (`min_pool_size`,
   `max_pool_size`, `target_pool_size`, `allocation_timeout`,
   `..Default::default()`), so the smallest non-controversial reuse point.

### Behaviour gaps

- `ensure_pool` (lines 196-226) is a stub: it builds `PoolConfig` and an
  optimizer and then **returns `Err`** with a "not yet fully implemented"
  warning. It never returns a `VmPoolManager`. So even with the feature on,
  the current code path cannot hand a real pool to a caller.
- `FirecrackerClient::send_api_request` in `terraphim_firecracker/src/vm/firecracker.rs:146-165`
  is a stub returning a fake `{"status": "success"}` payload. Even if
  `firecracker.rs` were rewritten to use `FirecrackerClient` exclusively, the
  client would not talk to a real Firecracker API.
- `SshExecutor` is the actual execution surface in `firecracker.rs:368-454`;
  the `vm_manager` / `snapshot_manager` plumbing is layered on top of it.
  Without working `VmManager` (real) and a `SnapshotManager`, the executor
  can never create a VM or take a snapshot — it always falls back to
  `stub_response` (lines 457-484).

## 5. Recommendation

The three options offered by `terraphim/terraphim-ai#3497` are evaluated in
`.planning/firecracker-decision.md`. Recommendation (for the stakeholder to
confirm or override) is **option (a) — delete the optional `firecracker`
feature and its call sites**. Rationale:

- The `firecracker` feature is not in `default`/`full`, so removing it does
  not affect any current build (Probe A).
- The `firecracker.rs` file is 993 lines of code that is compiled out in
  every default build and that, when the feature is enabled, does not
  compile because the `fcctl_core` crate it imports is not in the dependency
  graph (Probe B). The file is non-functional in both states.
- The in-tree `terraphim_firecracker` crate (the "rewrite against the in-tree
  API" target) lacks snapshot support, a working `FirecrackerClient`, a
  `VmManager::new`-shaped constructor, `get_vm_ip`, `get_vm_client`, and
  `stop_vm(_, bool)`. A faithful rewrite would require **new** types and
  behaviours to be added to `terraphim_firecracker` first — at which point
  the work has the same blast radius as option (a) (deleting the stub) plus
  new code in `terraphim_firecracker` itself.
- Option (c) (restore the `fcctl-core` path dep) is explicitly
  non-portable. The path is `/home/alex/projects/terraphim/firecracker-rust/fcctl-core`
  and is private to one developer machine. It is also the most fragile
  option (any rename of `fcctl_core::*` re-breaks the build).

If the product wants Firecracker isolation back on a portable basis later,
the right sequence is: first rebuild `terraphim_firecracker` to add a
working `FirecrackerClient` (real HTTP/socket I/O, real IP discovery) and a
snapshot manager, then re-introduce the executor. That is a separate,
substantive piece of work and is out of scope for this spike.