# terraphim_rlm_firecracker

Firecracker microVM execution backend for
[`terraphim_rlm`](../terraphim_rlm). It provides `FirecrackerExecutor`, which
implements `terraphim_rlm::executor::ExecutionEnvironment`.

This crate is published only to the private `terraphim` registry, because its
`fcctl-core` and `terraphim-firecracker` dependencies are registry-only.
`terraphim_rlm` is published to crates.io and does not depend on this crate.

## Migrating from the `terraphim_rlm/firecracker` feature

The `firecracker` feature of `terraphim_rlm` is removed. Instead:

1. Depend on `terraphim_rlm_firecracker` from the `terraphim` registry.
2. Replace `terraphim_rlm::executor::FirecrackerExecutor` with
   `terraphim_rlm_firecracker::FirecrackerExecutor`. Its constructor and
   behaviour are unchanged.
3. `select_executor` and `TerraphimRlm::new` no longer pick Firecracker: they
   record `firecracker (not built into terraphim_rlm; ...)` and move to the next
   backend. Build the executor yourself and pass it to
   `TerraphimRlm::with_executor`:

```rust
let executor = FirecrackerExecutor::new(config.clone(), build_validator_for_executor(&config))?;
executor.initialize().await?;
let rlm = TerraphimRlm::with_executor(config, executor)?;
```

## Licence

Apache-2.0 (see `LICENSE`). Its dependency `terraphim-firecracker` is
AGPL-3.0-or-later, so a binary that links this crate falls under
AGPL-3.0-or-later.
