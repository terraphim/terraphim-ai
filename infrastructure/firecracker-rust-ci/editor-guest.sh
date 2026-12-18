#!/bin/bash
# Networkless Editor qualification. Only the work disk carries the extra target and Python.
set -euo pipefail
export PATH=/work/rust/bin:/usr/bin HOME=/work CARGO_HOME=/work/cargo LC_ALL=C
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
export CARGO_BUILD_JOBS=4 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
mount -t proc proc /proc
trap 'echo EDITOR_ABORT; echo b >/proc/sysrq-trigger' EXIT
mount -t tmpfs -o size=256m tmpfs /tmp
mount -t ext4 /dev/vdb /work
echo "EDITOR_BOOT $(</proc/sys/kernel/random/boot_id)"
phase() { echo "EDITOR_PHASE $1 $(</proc/uptime)"; }
cd /work/project
export CARGO_TARGET_DIR=/work/target
[[ -f /source/editor && -f $CARGO_HOME/config.toml && -f Cargo.lock ]]
[[ $(rustc --version) == 'rustc 1.99.0 '* ]]
[[ -d /work/rust/lib/rustlib/wasm32-unknown-unknown/lib ]]
# Disable GCC linker plugins for host build scripts only, never for WASM.
export PATH=/work/tools/bin:$PATH
export LD_LIBRARY_PATH=/work/tools/lib
phase fmt
cargo fmt --all -- --check
phase fetch
cargo fetch --locked --offline
phase clippy
cargo clippy --locked --offline --workspace --all-targets -- -D warnings
phase test
if [[ -f /source/bake ]]; then
    cargo test --locked --offline --workspace --no-run
else
    cargo test --locked --offline --workspace
fi
phase wasm
cargo test --locked --offline --target wasm32-unknown-unknown --tests --no-run
cd /
phase 'done'
sync
umount /work
exec /bin/bash -c '
    if /usr/bin/umount /source; then echo EDITOR_CLEAN; else echo EDITOR_ABORT; fi
    echo b >/proc/sysrq-trigger
'
