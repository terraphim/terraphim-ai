# Repository-scoped Gitea recovery runner

`terraphim-kg-canary.service` runs as a lingering user service on `linux-laptop-gpu`. It polls Gitea directly. Do not use its label for general jobs. No webhook, shared worker restart or public Firecracker endpoint is required.

## First live verification

- `terraphim/terraphim-kg-agents`, push to `task/kg-firecracker-smoke`, pinned commit `91ebfbbf9b3b550c30f3fb63c7c89e6306d38ccf`.
- Runner 48, `linux-laptop-gpu-kg-firecracker`, sole label `terraphim-fc-canary`. [Run 57508, job 103985](https://git.terraphim.cloud/terraphim/terraphim-kg-agents/actions/runs/57508/jobs/103985) passed in 15 seconds. The ordinary native CI workflow is independent.
- Both warmed layers were reused. The runner verified a build checkpoint, deliberate fixture failure (101), one restore, 11 passing tests and release. Local status recorded 11.275 seconds including preparation and cleanup. Keep JSON local; never replace its lock inode.

## Installation contract

1. Run `cargo build --locked -p terraphim_gitea_runner --bin kg-canary-runner` and `cargo test --locked -p terraphim_gitea_runner --bin kg-canary-runner`. Build `fcctl-kg` from `firecracker-rust` revision `ddb5e0fa028cbe38894aca451f50468bbe23e9bc` (isolated backend manifests from `kg_build.py` for this proof).
2. Use private directories `~/.local/share/terraphim-kg-canary` for both binaries and `~/.local/state/terraphim-kg-canary` for identity. Install sibling files `kg_lease.py`, `kg_base.py`, `checkpoint_preflight.py`, `kg_native.py`, `kg_recovery.py`, `kg_runner.py`, `kg-init.sh` and `kg-session.sh` from `infrastructure/firecracker-rust-ci`. Require KVM, Btrfs, warmed layers and the local KG source tree described in the [session plan](design-native-fc-session.md).
3. Set `KG_PINNED_SHA` in sibling `pin.env`. Create owner-only `inputs.json` mapping the seven project-relative paths in `kg_lease.INPUTS` to SHA-256 hex digests. Hash the six tracked files from the reviewed commit. The separately reviewed ignored `Cargo.lock` digest is `7600e84d9de9df21b5b377f961bb2ee0d7a157ff64c29aaebbc1892d0d00b7b7`. Review both pins while stopped before changing revision. The guest runs the fixed plan, never arbitrary task input.
4. Run `kg-canary-runner self-test` before registration. From the private state directory with `umask 077`, pipe the repository registration token once to `kg-canary-runner register` over stdin. Never store it in the service. Keep `.runner` mode 0600; never publish it.
5. Install the supplied unit in `~/.config/systemd/user`, run `systemctl --user daemon-reload` and `systemctl --user enable --now terraphim-kg-canary.service`. Verify the runner is online with the sole expected label before pushing the pinned branch or rerunning the pinned job. Check job runner ID and conclusion, not just unit health.

To pause, wait for the job to finish, then run `systemctl --user disable --now terraphim-kg-canary.service`. Retain the identity for restart or remove that specific registration in Gitea when retiring it. Do not remove the warmed cache or JSON lock. Other runners are independent.
