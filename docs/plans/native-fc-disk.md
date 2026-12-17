# Second workload: firecracker-rust disk module

The native GitHub controller `fc-disk-pilot.yml` uses the existing `terraphim-ai-laptop-1` on `linux-laptop-gpu`. Its push matrix tests two revisions. The controller ref is not the workload ref. Manual dispatch additionally requires GitHub to have the workflow on the default branch; do not assume it is available on a feature branch. The local entry point accepts one full revision. No webhooks, checkout action, network device, Cargo install or KG policy change.

This tests `fcctl-core/src/snapshot/disk.rs` alone, not all of `fcctl-core`. The fixed guest builds the Rust test binary once, unmounts work, and the driver pauses, reflinks and resumes. Only interrupted test transport may restore once. Four tests must pass by name. The Btrfs-only round trip remains ignored on guest ext4; run that test on the Btrfs host separately. Host lifecycle records are distinct from guest output.

## Operator installation

Use an owner-only directory `~/.local/share/terraphim-fc-disk` (0700, umask 077) on the laptop. Copy `fc_disk.py`, `fc_approval.py`, `fc_evidence.py`, `fc-disk.sh`, `checkpoint_preflight.py`, `kg_{base,recovery,runner,vendor,workspace}.py` and the verified `kg_workspace` driver from the N7 installation. The operator account, host storage and installed scripts are trusted; this is not isolation against another process with that UID. Never admit unreviewed workloads to the host runner.

Run `python3 -B -s fc_disk.py --provision` once under the pilot account. The existing KG root must match the pinned digest. A disposable Btrfs clone gets the fixed guest script; check the installed bytes and filesystem before publishing a read-only root and private identity receipt together. No edits to the original. Warm calls verify owner, mode, link count, device, inode, size, nanosecond ctime and guest script digest, not a full 1.5 GiB hash. They still check kernel and driver hashes and read back the small source image. On drift, stop admission, inspect the installation, and move the old `toolchain` aside under the operator lock before reprovisioning. Never update the receipt to match a changed disk.

## Revision admission

Create an independent bare Git store `revision` with no alternates or remote. From a trusted checkout, after reviewing the commit, transfer just the commit, path trees and blob. Example (set `rev` to the full reviewed commit):

```bash
set -eo pipefail
path=fcctl-core/src/snapshot/disk.rs
git --no-replace-objects rev-parse "$rev" "$rev^{tree}" "$rev:fcctl-core" \
  "$rev:fcctl-core/src" "$rev:fcctl-core/src/snapshot" "$rev:$path" |
  git --no-replace-objects pack-objects --stdout |
  ssh linux-laptop-gpu 'cd ~/.local/share/terraphim-fc-disk/revision && git unpack-objects -q'
git --no-replace-objects cat-file blob "$rev:$path" | shasum -a 256
```

This is a partial object store, not a clone; do not prune the unreferenced objects. Under the shared probe lock, atomically publish a private regular `approvals.json` (0600) with exactly `schema` = `fc-disk-v1`, `repository` = `terraphim/firecracker-rust` and `revisions` mapping each reviewed 40-character SHA to its 64-character source SHA-256. Remove a mapping to revoke it. Approval is manual; admission on each invocation is automatic. A branch name or workflow input alone grants no authority.

Run `python3 -B -s fc_disk.py "$rev"`. Unknown revisions fail before changing the previous report or booting. The shared `~/.terraphim-checkpoint-probe.json` remains local. `admission_ms`, `root_check_ms`, `vm_seconds` and `seconds` separate admission, warm identity verification, the VM lifecycle and total time. A failed job must not be retried by redispatching automatically.
