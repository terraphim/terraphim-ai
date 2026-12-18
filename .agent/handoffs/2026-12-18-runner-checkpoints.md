# Handover: Firecracker runner checkpoints through R31

**Date**: 2026-12-18

**UTC Time**: 21:16:40 UTC (pre-handover snapshot)

**Change Slug**: `runner-checkpoints`

**Branch**: `task/fc-runner-checkpoints`

**Session File**: No matching session file or `memory/handoffs/PENDING.yaml` found. This is the canonical continuity record.

## Progress Summary

Replace native CI with local Firecracker jobs on `linux-laptop-gpu`, preserving real compilation, tests, recovery and native fallback. Reuse the OS, kernel, prefetched crates and compiled disks. Keep JSON and provider credentials off guest disks.

- KG #51 and ACP #52: protected Gitea main routes. GitHub routing is separate.
- Catalog #53 and Meta #54: automatic shadow branches only; R28 warm jobs 2s/3s. Qualify merge trees before protection or cutover.
- Zed #55: pinned shadow `930eb894abe8d9ab4ec1e6da22bc16e41f163a7a`. Both pairs matched 75 Rust and 34 packaging tests and identical WASM bytes. Both jobs took 5s; no demonstrated speedup.
- Editor: **offline workspace and WASM compilation only**. No runner registered or main change. Core paused (`ring`); FlashMap and Odilo excluded.

## Artifact Index

- [Research](../../.docs/research-runner-checkpoints.md), [design](../../.docs/design-runner-checkpoints.md), [operations spec](../../docs/specs/ops/runner-checkpoints.spec.md).
- [Plan and decisions](../../docs/plans/native-fc-workspace.md): R21 and R28–R31, especially R31 storage and recovery. No separate change-specific ADR or `docs/contracts/` update found.
- Executable contract: [guest](../../infrastructure/firecracker-rust-ci/editor-guest.sh), [trial and pins](../../infrastructure/firecracker-rust-ci/editor_trial.py), [inventory](../../infrastructure/firecracker-rust-ci/editor_suite.py), [shared controller](../../infrastructure/firecracker-rust-ci/core_trial.py).
- Verification: [inventory tests](../../infrastructure/firecracker-rust-ci/test_editor_suite.py), [trial tests](../../infrastructure/firecracker-rust-ci/test_editor_trial.py). Private evidence in **original checkout** `terraphim-ai/.docs/runner-checkpoints-r31/` relative to workspace: `native.log`, `bake.json`, `first.json`, `repeat.json`, `restored.json`, `browser-all.log`, `trunk.log`, `fixed-provider.log`, `trim-{1,2,3}.log`. R28–R30 adjacent. Do not commit captures.
- Validation: [Gitea #3733](https://git.terraphim.cloud/terraphim/terraphim-ai/issues/3733), comment 138847. No separate R31 report in `docs/verification/` or `docs/validation/`. This note is not acceptance evidence.

## Current State

Both isolated worktrees clean before this note. Infrastructure `8b7a02423` published on GitHub and Gitea; previous `c701cba06` Zed deployment, `10c4b865e` Zed qualification, `95b250b41` automatic intake, `b346d7775` source layers. Editor [b20b3a28](https://git.terraphim.cloud/terraphim/terraphim-editor/commit/b20b3a28243c0583395d89b2876a990030bae79e) on `task/editor-fc-offline` follows `e28f36aa` (forbid unsafe Rust in all five packages) and `e006dda8` (main at intake). Lock unchanged, 214 cached external crates, no `ring`. Leave original user worktrees untouched.

| Evidence | Result | Boundary |
|---|---|---|
| Cold bake | 190.062s, 445 Cargo events | Compilation only |
| Fresh VMs | 32.756s / 33.085s | 684 passed across 108 harnesses, 0 ignored, 70 WASM targets, zero builds |
| Independent restore | 29.887s, same inventory, zero builds | New boot and disk identity, not a RAM snapshot |
| Local host | 181 Chrome tests across 59 binaries, both benchmarks, Trunk and 107 assets passed | Not guest browser evidence |
| Gitea #31 | 57759 failed uploading logs; 57760/job 104324 passed 684 Rust cases, 58/59 browser binaries | `web_trim_cuts` timed out loading WASM; Trunk not reached |

`native.log` is the merged host control at `e28f36aa`; the child changed only four browser scripts. The 57760 named Rust case multiset independently matched. The failed provider WASM passed both tests three times outside Gitea (0.26/0.24/0.23s). Root cause unknown. Do not count retries as provider success.

R31 discovery: local 487 passed / 30 skipped; Linux 506 / 11. Ruff, ShellCheck, hooks and UBS exited 0 (two UBS warnings, zero criticals). At handover six units active, archive identity matched, persistent lock inode 199614778 mode 0600, conservative free space 136.104 GiB.

## Resume Procedure

1. Check both worktrees and replay private evidence. The handover commit may follow the implementation; check ancestry, never reset.

```bash
cd /Users/alex/projects/terraphim
for d in .fc-progress/terraphim-ai .fc-progress/editor-offline; do
  git -C "$d" status -sb
  git -C "$d" log -5 --oneline
done
git -C .fc-progress/terraphim-ai merge-base --is-ancestor 8b7a02423 HEAD
git -C .fc-progress/editor-offline merge-base --is-ancestor b20b3a28 HEAD
export EDITOR_EVIDENCE_DIR="$PWD/terraphim-ai/.docs/runner-checkpoints-r31"
cd .fc-progress/terraphim-ai/infrastructure/firecracker-rust-ci
python3 -B -m unittest -v test_editor_suite test_editor_trial
python3 -B - <<'PY'
from test_editor_suite import ROOT, EXPECTED
import editor_trial as t
s = (ROOT/'restored.log').read_text()
assert t.compare((ROOT/'native.log').read_text(), s) == EXPECTED
print(t.evidence(s, False))
PY
```

Expect nine passes and one Linux-only skip on this Mac. Missing evidence skips are not proof. Inspect `fixed-provider.log` lines 1992–2013 and Editor `scripts/browser-tests.sh` before changing anything.

2. Run this read-only laptop check. Stop on drift.

```bash
ssh linux-laptop-gpu 'bash -se' <<'SH'
systemctl --user is-active terraphim-gitea-runner terraphim-kg-shared terraphim-acp-shadow terraphim-catalog-shadow terraphim-meta-shadow terraphim-zed-shadow
cd ~/.local/share/fc-r31
export PYTHONPATH=../fc-r29/final:../acp-r19:../terraphim-kg-shared
python3 -B - <<'PY'
import acp_capacity as c, json, kg_base
from pathlib import Path
print(c.usage().free/2**30, c.LOCK.stat().st_ino, oct(c.LOCK.stat().st_mode & 511))
assert list(kg_base.disk_identity(Path('candidate.ext4.zst'))) == json.loads(Path('archive.json').read_text())['identity']
PY
tool/bin/rustc -V
google-chrome --version
for tool in wasm-pack wasm-bindgen chromedriver trunk; do browser/target/ci-tools/bin/"$tool" --version; done
df -h /tmp
SH
```

Expected Rust 1.99.0, Chrome/driver 145.0.7632.75, wasm-pack 0.13.1, wasm-bindgen 0.2.129, Trunk 0.21.14. The persistent `~/.local/share/fc-r31/candidate.ext4.zst` (730,678,745 bytes) is not directly bootable. Follow R31 recovery under the existing JSON lock in fresh private tmpfs with at least 26 GiB free. Verify the new disk against `archive.json`, issue its own receipt and copy control and bake logs. Never reuse an old inode receipt or assume `/tmp` survived.

## Next Steps

1. Establish headroom, reproduce `web_trim_cuts` via the unchanged wrapper, then obtain a complete native Gitea run at the same SHA. Capture load, Chrome startup and test progress without relaxing the test budget.
2. Stage browser, driver, Node assets and Trunk in the networkless guest. Require all 59 binaries, release hooks and both WASM modules before shadow deployment. Preserve fallback.
3. Profile `review_regressions` (13.63s of the first 30.44s test phase), `trim`, `review_shared` and `session` before RAM snapshots. Revisit Catalog/Meta cutovers separately.

## Open Questions and Risks

- Large source jobs require 136 GiB including the 128 GiB floor. Only ~0.10 GiB margin remained. No further GC or disk retirement without approval. The 20/10 GiB mbx collections were one-time operations. Only disposable R21 restore disks were retired; live images and SeaweedFS stores remain.
- Browser timeout and earlier `UpdateLog` transport failure are distinct and unresolved. No proof of full Editor provider parity.

## Notes for the Next Session — Lessons Learned

- **Verify once, reuse by identity.** Hash at provisioning or restore; use receipt, recipe, permissions and identity on warm runs. R29's eight embedded vendor paths showed why to fix path mapping rather than weaken byte equality.
- **Measure physical space after writes settle.** Compression and shared extents made GC counters misleading. tmpfs lacks reflinks here; a restored image plus its live copy can trip the inherited 16 GiB check after extraction succeeds.
- **Check the actual executable.** PATH reported Chrome 145 but ChromeDriver launched system 158. Passing the verified binary to WebDriver fixed that mismatch, not the later timeout.
- **Compare named cases and outcomes.** Include empty targets, doctests and ignored counts. Compiling WASM does not run a browser. Compare equivalent profiles and separate queue, preparation and guest time.
- **Keep failures as evidence.** A mirror authentication error was not a missing crate. Reuse checksum-verified archives instead of widening credentials. Never expose provider tokens or replace the persistent lock.
