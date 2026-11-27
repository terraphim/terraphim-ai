---
name: verify
description: Verify a change in terraphim-ai with evidence a reviewer can trust. Uses fresh target and build directories, stock cargo, scoped fmt, clippy and tests over all targets, and the working-tree binary rather than an installed or released one. Use before committing, before requesting review, and before each fix push during post-PR upkeep.
---

# Verify a change in terraphim-ai

Run every step. Report the commands and their output. Do not report success
without them.

## 1. Fresh directories

Run from the repository root:

```bash
F=$(mktemp -d /tmp/verify-tai-XXXXXX)
export CARGO_TARGET_DIR="$F/target" CARGO_BUILD_BUILD_DIR="$F/build"
export RUSTC_WRAPPER= RUSTC_WORKSPACE_WRAPPER=
export RUSTUP_TOOLCHAIN="$(rustup show active-toolchain | cut -d' ' -f1)"
export PATH="$(dirname "$(rustup which cargo)"):$PATH"
CARGO="$(rustup which cargo)"
"$CARGO" --version; rustc --version
"$CARGO" metadata --no-deps --format-version 1 | jq -r '.packages[].name'
```

- `rustup show active-toolchain` resolves `rust-toolchain.toml` in the
  repository root. Exporting the result as `RUSTUP_TOOLCHAIN` pins every
  compiler call to it. Without the export, the toolchain's cargo still calls
  `rustc` through the rustup proxy. The proxy then honours toolchain files
  inside dependencies: `fs4` 0.13.1 ships one that selects `nightly`, so one
  build mixed two compilers and failed with E0514.
- The last command lists the workspace members. Some crates under `crates/`
  are excluded, so `-p` takes a name from this list.

- `.cargo/config.toml` sets
  `build-dir = "{cargo-cache-home}/build/by-project/terraphim-terraphim-ai"`.
  With `CARGO_TARGET_DIR` alone, only the final artefacts move, and
  intermediate units are still shared with every other build. Set both
  variables.
- `rustup which cargo` names the toolchain's own cargo. On a Mac where `cargo`
  is the huacnlee fork, the fork ignores `CARGO_TARGET_DIR`. A stale shared
  target has produced a passing run of a failing test.
- Set both `RUSTC_WRAPPER` and `RUSTC_WORKSPACE_WRAPPER` to empty, so that
  no compiler cache or wrapper takes part in the build. Unsetting
  `RUSTC_WRAPPER` alone leaves an inherited `RUSTC_WORKSPACE_WRAPPER` active:
  in a test, a logging wrapper was still called 4 times. With both variables
  empty, it was called 0 times.
- Check free space with `df -h /tmp` first. A cold build of a large crate needs
  several GB.

## 2. Scoped author gate

For each changed package `<pkg>`:

```bash
"$CARGO" fmt -p <pkg> -- --check
"$CARGO" clippy -p <pkg> --all-targets -- -D warnings
"$CARGO" test -p <pkg> --all-targets --no-fail-fast
```

- `cargo test --lib` alone is never enough, because it skips integration
  targets.
- Run the workspace form (`--workspace`) only when the change crosses
  packages.
- Confirm that the `Running` lines of the test output show paths under `$F`.
  If they do not, the run is not fresh and the evidence does not count.

## 3. Exercise the working tree

When the change affects a binary, such as `terraphim_server`:

- build it into `$F` with `"$CARGO" build -p <pkg>`;
- run `$F/target/debug/<bin>`;
- never run a binary from `~/.cargo/bin`, a release download, or a deployed
  host as evidence for an unmerged change.

Exercise the changed path itself, not only `--help`.

## 4. Claims about existing failures

A failure is "pre-existing" only if the same command, run the same way on the
base commit on the same platform, fails the same way. Cite that run. Without
it, report the failure as unverified, not as known.

## 5. Report

For each command, give:

- the command line;
- the exit status;
- every `test result:` line;
- the `$F` path.

State what was not run and why. Then remove the directory with `rm -rf "$F"`.
