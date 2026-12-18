#!/bin/bash
# Networkless Zed qualification. Only the work disk carries the extra target and Python.
set -euo pipefail
export PATH=/work/rust/bin:/usr/bin HOME=/work CARGO_HOME=/work/cargo LC_ALL=C
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
export CARGO_BUILD_JOBS=4 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_PROFILE_DEV_OPT_LEVEL=1 CARGO_PROFILE_TEST_OPT_LEVEL=1
export CARGO_PROFILE_DEV_STRIP=debuginfo CARGO_PROFILE_TEST_STRIP=debuginfo
mount -t proc proc /proc
trap 'echo ZED_ABORT; echo b >/proc/sysrq-trigger' EXIT
mount -t tmpfs -o size=256m tmpfs /tmp
mount -t ext4 /dev/vdb /work
echo "ZED_BOOT $(</proc/sys/kernel/random/boot_id)"
phase() { echo "ZED_PHASE $1 $(</proc/uptime)"; }
cd /work/project
export CARGO_TARGET_DIR=/work/target
[[ -f /source/zed && -f $CARGO_HOME/config.toml && -f Cargo.lock ]]
[[ $(rustc --version) == 'rustc 1.99.0 '* ]]
[[ -d /work/rust/lib/rustlib/wasm32-wasip2/lib ]]
# Disable GCC linker plugins for host build scripts only, never for WASI.
export PATH=/work/tools/bin:$PATH
export LD_LIBRARY_PATH=/work/tools/lib
phase fmt
cargo fmt --all -- --check
phase fetch
cargo fetch --locked --offline
phase clippy
cargo clippy --locked --offline --all-targets -- -D warnings
phase wasi
cargo clippy --locked --offline --target wasm32-wasip2 -- -D warnings
phase test
if [[ -f /source/bake ]]; then
    cargo test --locked --offline --no-run
else
    cargo test --locked --offline
fi
phase release
# Reproduce the registry paths embedded in the native WASI panic messages.
# This is only a compiler path mapping; the VM has no host registry mount.
if [[ -f /source/bake ]]; then
    cp /source/registry-prefix /work/registry-prefix
fi
CARGO_TARGET_WASM32_WASIP2_RUSTFLAGS="--remap-path-prefix=/work/vendor=$(</work/registry-prefix)"
export CARGO_TARGET_WASM32_WASIP2_RUSTFLAGS
cargo build --locked --offline --release --target wasm32-wasip2
[[ -s $CARGO_TARGET_DIR/wasm32-wasip2/release/zed_terraphim.wasm ]]
unset CARGO_TARGET_WASM32_WASIP2_RUSTFLAGS
export PYTHONHOME=/work/tools PYTHONDONTWRITEBYTECODE=1 PYTHONNOUSERSITE=1
unset PYTHONPATH
python3 -c 'import hashlib, pathlib; print("ZED_WASM", hashlib.sha256(pathlib.Path("/work/target/wasm32-wasip2/release/zed_terraphim.wasm").read_bytes()).hexdigest())'
if [[ ! -f /source/bake ]]; then
    phase guards
    bash -eo pipefail scripts/guards.sh
    phase package
    sh scripts/package-tests.sh
fi
cd /
phase 'done'
sync
umount /work
exec /bin/bash -c '
    if /usr/bin/umount /source; then echo ZED_CLEAN; else echo ZED_ABORT; fi
    echo b >/proc/sysrq-trigger
'
