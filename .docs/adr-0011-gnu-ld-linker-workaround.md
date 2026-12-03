# ADR-0011: Link with GNU ld on x86_64 Linux (rust-lld heap-corruption workaround)

**Status:** ADOPTED (2026-12-03)
**Deciders:** Hermes Agent (crash diagnosis of systemd-coredump 3663571)
**Related:** llvm/llvm-project#192210

## Context

On 2026-12-03 the self-hosted runner (`linux-laptop-gpu`) recorded a core
dump for `rust-lld` (PID 3663571) while the "Evaluate agent changes" job was
linking `terraphim_merge_coordinator`'s test binary:

```
Signal 11 (SEGV), si_code SI_KERNEL
#0 lld::elf::addRelativeReloc<true>(Ctx&, InputSectionBase&, ...)
#1 lld::elf::RelocScan::process(...)
#2 lld::elf::RelocScan::scan<...>
#3 lld::elf::TargetInfo::scanSection(InputSectionBase&)
```

Two threads were inside the same parallel relocation scan. Thread 3663606 died
inside glibc `realloc` (reached from `llvm::SmallVectorBase<unsigned>::grow_pod`),
caught by LLVM's own SIGSEGV handler. The fatal thread then stored through a
pointer whose value was the ASCII bytes of the crate's own object-file path
(`"y-projec"`, `"t/ter"`) instead of a pointer and a count, and wrote to the
non-canonical address `0x636580a079c38d39`. LLD's heap was corrupted before
the crash.

The most consistent reading of that evidence is a use-after-free in the
parallel relocation scan: a per-thread record's data-pointer and count fields
still held the stale bytes of a freed path string, so the linker indexed a
vector with them. A second smell in the same function is that the vector's
elements are 56 bytes wide while its growth went through
`SmallVectorBase<unsigned int>::grow_pod`, the 4-byte-element specialisation.
Neither reading is proven; the upstream report has no root cause either.

Ruled out by evidence, not assumption:

- Memory pressure — 35 GiB available, no OOM kill in the journal.
- The GCC 16 LTO plugin — `liblto_plugin.so` appears in the command line but
  was never mapped into the process; LLD does not load it without LTO objects.
- The Rust code being compiled, and any package update.

The stack matches llvm/llvm-project#192210 ("ld.lld crashes with `realloc()`:
invalid pointer"), closed as *not planned* on 2026-04-23 with no root cause
and no fix. The crash did not reproduce from the preserved inputs: 204
replays of the exact link command (60 serial, 144 at 12-way concurrency under
load) all succeeded, so the trigger is intermittent.

## Decision

1. Link `x86_64-unknown-linux-gnu` binaries with the system GNU ld rather
   than the toolchain's self-contained `rust-lld`:

   ```toml
   [target.x86_64-unknown-linux-gnu]
   rustflags = ["-C", "linker-features=-lld"]
   ```

   `rust-lld` 22.1.2 (shipped with the pinned Rust 1.96 toolchain) contains
   `addRelativeReloc`; the fleet baseline Rust 1.99.0 (LLVM 23.1.1) no longer
   contains that function, which is the preferred long-term resolution.

2. Harden `scripts/evaluate-agent.sh`. A crate that fails to compile or link
   never reaches the test harness, so the metric parser found no
   `test result:` line and recorded `test_failures=0`. The job exited 0 and
   the run was published as green for a `cargo test --workspace` that had
   never executed. The script now detects build-stage failures and fails the
   job instead of reporting metrics from a run that did not happen.

## Alternatives considered

- **Bump the toolchain pin to 1.99.0** — the preferred long-term fix; it
  aligns with the fleet baseline (`private/cto-executive-system#188`) and
  removes the vulnerable function. Deferred: it changes the compiler for the
  whole workspace and needs its own validation build. The linker override
  removes the exposure without that blast radius.
- **`-C link-self-contained=-linker`** — REJECTED. rustc still passes
  `-fuse-ld=lld` to the cc driver, so the link fails outright (no `lld`
  package is installed on this host).
- **`-C linker-flavor=gnu-cc`** — REJECTED. Unstable on stable Rust
  (`-Z unstable-options` required).
- **Install Arch's `lld` (23.1.3) and point rustc at it** — REJECTED for now.
  It keeps a linker inside the crashing code family's version range, and its
  LLVM differs from the toolchain's.
- **Retry the link when it fails** — REJECTED. It hides the fault, and cargo
  does not retry link steps.

## Consequences

- Links get slower. `merge_coordinator`'s test binary went from 0.17s (LLD)
  to 0.68s (GNU ld). About 100 test binaries are linked per CI run, so the
  wall-clock cost is a few seconds on a job that runs for minutes.
- `RUSTFLAGS` in the environment overrides `[target.*.rustflags]`. Workflows
  that set it (`vm-execution-tests.yml`) still link with LLD.
- Only `x86_64-unknown-linux-gnu` is affected; cross targets and macOS keep
  their current linkers.
- `scripts/evaluate-agent.sh` now fails the job when the test run does not
  complete, so a build or link failure can no longer be published as
  "0 failed".

## Verification

```bash
# LLD is bypassed for the host target
readelf -p .comment target/debug/<bin> | grep "Linker: LLD"   # no match

# build-stage failures now fail the job
bash scripts/evaluate-agent.sh --mode baseline --output-dir /tmp/eval
```

## References

- llvm/llvm-project#192210 — "ld.lld crashes with realloc(): invalid pointer"
- systemd-coredump 3663571 — `rust-lld`, SIGSEGV, 2026-12-03T08:21:10Z
- ADR-0006 — Rust toolchain pin
