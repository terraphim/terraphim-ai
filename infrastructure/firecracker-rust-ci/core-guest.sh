#!/bin/bash
# PID 1 in the networkless Core VM. The host verifies the preloaded project.
set -eu
export PATH=/work/rust/bin:/rust/bin:/usr/bin HOME=/work CARGO_HOME=/work/cargo LC_ALL=C
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
export CARGO_BUILD_JOBS=4 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_PROFILE_DEV_OPT_LEVEL=1 CARGO_PROFILE_TEST_OPT_LEVEL=1
export CARGO_PROFILE_DEV_STRIP=debuginfo CARGO_PROFILE_TEST_STRIP=debuginfo
export RUSTFLAGS='-C link-arg=-fno-use-linker-plugin'
export CC=gcc AR=ar CFLAGS=-fno-use-linker-plugin
mount -t proc proc /proc
trap 'echo CORE_ABORT; echo b >/proc/sysrq-trigger' EXIT
mount -t tmpfs -o size=256m tmpfs /tmp
mount -t ext4 /dev/vdb /work
echo "CORE_BOOT $(</proc/sys/kernel/random/boot_id)"
# Only the built-in loopback interface exists; no virtio NIC or host route.
LD_LIBRARY_PATH=/work/loopback /work/loopback/ip link set dev lo up
LD_LIBRARY_PATH=/work/loopback /work/loopback/ip -4 addr show dev lo
cd /work/project
[[ $(rustc --version) == 'rustc 1.99.0 '* ]]
phase() { echo "CORE_PHASE $1 $(</proc/uptime)"; }
phase train
cargo run --locked --manifest-path /work/train/train-check/Cargo.toml --bin train-check -- \
    --train /work/train/release-train.toml --repo terraphim-core --workspace . --release
export CARGO_TARGET_DIR=/work/target
phase fmt
cargo fmt --all -- --check
phase clippy
cargo clippy --workspace --all-targets --locked -- -D warnings
phase build
cargo build --workspace --locked
test_flags=(--all-targets --no-fail-fast --locked)
if [[ -f /source/bake ]]; then
    test_flags+=(--no-run)
fi
phase workspace
cargo test --workspace "${test_flags[@]}"
phase automata
cargo test -p terraphim_automata --features tokio-runtime,fs-traversal "${test_flags[@]}"
cd /
phase 'done'
sync
umount /work
# Exec closes Bash's script descriptor before unmounting its backing device.
exec /bin/bash -c '
    if /usr/bin/umount /source; then echo CORE_CLEAN; else echo CORE_ABORT; fi
    echo b >/proc/sysrq-trigger
'
