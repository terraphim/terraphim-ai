# N4 — single-task native recovery canary

Extends the [N3 barrier drill](native-fc-session-n3.md). Test whether the shared Rust workflow executor can restore one verified build and retry a failed test without resubmitting a task. This is **not** permission to retry general CI commands or enable production routes.

## Run locally on the pilot host

Use matching `task/fc-runner-checkpoints` branches. From `infrastructure/firecracker-rust-ci`, run `bash run-kg-native.sh`. Set `FCCTL_DIR` if the Firecracker checkout is not a sibling named `firecracker-rust-github`. The launcher targets the existing Btrfs/KVM pilot only. It expects the warmed kg-agents layers and cached Cargo dependencies. No network provisioning, image rebuild, installation, deployed services or remote checkpoint storage.

`kg_build.py` generates reduced Cargo manifests in private temporary storage for the staged Rust modules. It excludes unrelated learning, LLM, payments and Redis code. The tests and binaries exercise the real runner, workflow, disk, serial, API and machine code, not a full-workspace build. The build checks admission and takes the local JSON lock; `kg_base.main` reacquires it before accessing warmed layers and holds it for all trials. The operator supplies a private directory, trusted networkless `vm.json`, original fixture bytes and a private writable reflink. Never point the service at a user-controlled configuration or shared directory.

## Ownership and failure rules

- `kg_native.py` prepares the disks, starts two local processes and serves the Gitea RunnerService fixture for **one task per trial**. It asserts native events and logs. It does not serve fcctl requests, operate the VM or request a retry.
- The Gitea runner opts in only with `RUNNER_KG_CHECKPOINTS=1`, Firecracker mode, `kg-canary`, dedicated labels, loopback URLs, the exact raw two-step fixture and exact repository context. No SHA, secrets, vars, dependencies or checkout. Default jobs keep their existing providers. Live GitHub dispatch is not enabled.
- `fcctl-web` provides a separate Linux binary, `fcctl-kg` (`kg-canary` Cargo feature). No route is added to its ordinary listener. The private listener binds an ephemeral IPv4 loopback port. A fresh UUID, bearer and sequence bind `POST /internal/kg/v1/sessions/:id/step` to a single job. Only the operator sets fault injection. Request data cannot select paths, arbitrary commands or another VM. The listener expires after 420 seconds; the parent also bounds the process group.
- `WorkflowExecutor` requests capture only after the successful warm build. The server verifies guest unmount, API pause, disk and fixture, then resumes the same VM under an independent pause watchdog. A verified injected Cargo 101 requires both the exact failed test and on-disk mutation after shutdown. Only that response permits one restore, then one fresh-boot test on the same logical lease. Never rename an attached disk. The failed diagnostic precedes the successful test summary. Release must be acknowledged before reporting success.
- An unknown result, wrong sequence or identity, missing checkpoint, capture failure or restore failure cannot trigger a new attempt. A lost response poisons the client. No SSH, fallback host command, general retry or RAM snapshot. To roll back, omit the opt-in and stop the isolated launcher; private work disks are disposable.

## Acceptance

Ordinary: `allocate build capture test release`. Injected: `allocate build capture test restore test release`. Each trial must seal logs and deliver one terminal success, pass 11 tests without test-phase compilation and exit the native server. The injected trial must also retain the original fixture failure. Keep raw evidence only in the local JSON; task times include release but not the offline host build. Compare neither single observations nor different task boundaries as performance claims.

## Shared policy and synthetic GitHub dispatch

`workflow/checkpoint.rs` separates the single-use retry decision from the KG allowlist. It matches the exact step index, command, nonzero status, diagnostic and session-bound checkpoint. It consumes the budget before restore. Only the KG canary configures it. Both the worker and the GitHub-context entrypoint require confirmed release before reporting success.

The launcher now runs both scenarios through each of two paths. Gitea uses a private RunnerService fixture and native worker. `examples/kg_dispatch.rs` constructs a fixed synthetic `WorkflowDispatch` context and calls `WorkflowExecutor::execute_workflow` against a new isolated lease. It requires a recorded checkpoint and publishes only matched diagnostics. This second path does not test GitHub webhooks, network dispatch or the excluded GitHub server binary. `terraphim-build` has not been switched to this path.
