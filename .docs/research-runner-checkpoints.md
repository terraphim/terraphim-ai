# Research: recoverable runner checkpoints

Human approved for local-only design; remote storage excluded · 2026-12-17 · fx · reviewers: quick/deep task-review panel. Gate is for design, not production. No Linear ticket supplied.

## Decision and essential questions

Proceed to design only after review. Motivation: yes, operators want failed CI resumed without repeating builds. Leverage: yes, both adapters share one step executor. Need: yes, terraphim-build has repeated release/test variants; time saved remains unmeasured. High value even if the result rules out unsafe rollback. Users: CI operators and PR authors. Failure today means repeating successful work, not losing source.

## Evidence and integration map

Paths relative to terraphim-ai d82f5d971, crates/terraphim_* unless noted.

- gitea_runner/src/bin/terraphim-gitea-runner.rs:258 → poller.rs:147 → task_worker.rs:569,634–675,739,795,917. Host default; Firecracker rejects action steps, checks out before workflow, releases session afterwards. Both flags false since host-only 54ee2bbef; d54df9f14 added VM selection, not policy.
- github_runner_server/src/workflow/execution.rs:383 uses defaults. github_runner/src/workflow/executor.rs:1115,1265,1450: successful parsed step, not each shell line; warnings on capture error, ignored rollback errors, no retry. vm_executor.rs:96,194 sends VM ID but invents absent snapshot IDs; trait default drops environment incl. checkout auth. Private clone unproven.
- terraphim-build 40cc1ac src/runner.rs:333,943,1323 dispatches Gitea, not GitHub. .gitea/workflows/ci.yml:37 targets terraphim-native; default dispatch file terraphim-build.yml absent. verify snapshot is config JSON. Flow checkout is an editor, not required.
- Laptop fcctl-web-ci working tree b3f65fd (not binary attestation): fcctl-web/src/api/llm.rs:77–159 may substitute a VM. api/snapshots.rs and fcctl-core/src/snapshot/manager.rs:81–185: pause, full state/RAM, resume, optional Redis write but restore requires Redis. Error before resume can strand guest. No matching disk capture evident. firecracker/client.rs:595 loads via API; fresh-instance recovery unproved.

## Constraints, risks and scope

Vital three: exact guest + consistent disks; no credential or cross-job exposure; bounded space without disrupting active CI. Preflight verified local Btrfs headroom and KVM. No production changes or broad builds.

High likelihood/high impact: wrong VM, stale disk, disk exhaustion. Medium/high: RAM secrets, orphan snapshots or paused guest. Require isolation, space admission and recovery proof. Assume service checkout approximates running code; if false revalidate before pilot. Prefer step over shell-line replay (preserves shell state). Simple baseline: rerun with Cargo cache. Exclude cross-run sharing, deployment replay, editor work and default label changes.

## Operator evidence and acceptance limits (revision after deep review)

On linux-laptop-gpu a same-/home `cp --reflink=always` preserved a marker after source overwrite. Synthetic remote I/O was not capacity evidence. Storage owner must confirm quota, independent failure domain and TTL; until then remote payload budget **zero**. No raw guest RAM, credentials or private source to shared storage. Local success must not depend on remote offload.

Proposed safety ceilings for review, not measured throughput: payload and staging on the same /home Btrfs only; zero staging on root or tmpfs. Unallocated bytes are part of the free estimate, not additive. One disposable guest, one checkpoint, no concurrent captures, 10 s pause ceiling with independent recovery watchdog. Reject unknown sizes or if estimated free minus worst case <128 GiB, device unallocated <8 GiB, metadata free <3 GiB or global reserve in use. Metadata ENOSPC can prevent cleanup despite free data space. Cap total pilot growth at 8 GiB including staging, guest writes and recovery copies; compare filesystem counters before/during/after; stop if metadata increases by 256 MiB or more, including concurrent load. No balancing or unrelated cleanup.

Preflight, in order (first failed check stops the corresponding pilot):
1. Host operator: remeasure floors and verify isolated paths, matching binary, Firecracker/kernel/CPU and disposable disk set; no existing runner reuse. Verify Redis metadata roundtrip if exercising current restore path.
2. Runner maintainer: verify strict guest identity, environment and checkout using public synthetic inputs only. Private jobs excluded until credential isolation is demonstrated. A step is indivisible: rerun the next whole step only, never resume mid-script or undo external effects.
3. Storage operator: bound RAM + VM state + metadata + all writable disks at full logical size + restore/staging copies before capture, without assuming reflink savings. Measure actual logical and exclusive bytes and peak filesystem change on the isolated guest before increasing retention. Unknown payload size means no VM capture; no real guest measurement yet. No export without confirmed encrypted quota above full object set plus retries and agreed reserve.
4. CI operator: record matched cold-run duration first; require no synthetic credential marker in exportable artifacts (guest RAM remains excluded), pre-step disk marker preserved, post-step mutation absent and guest responsive after injected capture failure. Verify cleanup after lease loss before any label rollout.

## Success and deferred questions

Operator spikes: Btrfs isolation + encrypted synthetic SeaweedFS roundtrip (1h); VM identity, disk marker rollback and cleanup on disposable guest (1 day). Require no false success, zero cross-job reads, measured peak bytes and elapsed time vs cold run; latency unknown. Defer remote retention consent, private auth, compatible VMM and Redis availability to preflight; block real restore until proven. Optional augmenters: none; additional archaeology/planning skipped, local Git and SSH suffice; no JSM provenance claimed. Next: review, then scoped design and pilot gates.
