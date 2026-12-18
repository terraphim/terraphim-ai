#!/bin/bash
# PID 1 in the networkless ACP qualification VM. /source is read-only.
set -eu
export PATH=/rust/bin:/usr/bin HOME=/work CARGO_HOME=/work/cargo LC_ALL=C
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
export CARGO_BUILD_JOBS=4 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export RUSTFLAGS='-C link-arg=-fno-use-linker-plugin'
export CC=gcc AR=ar CFLAGS=-fno-use-linker-plugin
mount -t proc proc /proc
trap 'echo ACP_ABORT; echo b >/proc/sysrq-trigger' EXIT
mount -t tmpfs -o size=256m tmpfs /tmp
mount -t ext4 /dev/vdb /work
echo "ACP_BOOT $(</proc/sys/kernel/random/boot_id)"
mode=$(</source/mode)
case $mode in
    prepare|control) cp -R /source/src /work/project ;;
    same) [[ -d /work/project && ! -e /source/src ]] ;;
    changed)
        cd /work/project
        CARGO_TARGET_DIR=/work/target cargo clean --locked -p terraphim-protocol-core
        # The pinned delta contains only additions and modifications in core.
        cp -R /source/delta/. /work/project/
        ;;
    *) exit 64 ;;
esac
cd /work/project
phase() { echo "ACP_PHASE $1 $(</proc/uptime)"; }
phase train
cargo run --quiet --locked --manifest-path /work/train/train-check/Cargo.toml --bin train-check -- \
    --train /work/train/release-train.toml --repo agent-communication-protocol --workspace . --release
export CARGO_TARGET_DIR=/work/target
phase fmt
cargo fmt --all -- --check
phase clippy
cargo clippy --workspace --all-targets --locked -- -W clippy::pedantic -W clippy::nursery
if [[ $mode == prepare ]]; then
    phase prepare
    cargo test --workspace --locked --no-run
else
    phase test
    cargo test --workspace --locked
fi
cd /
phase 'done'
sync
umount /work
# Exec closes Bash's script descriptor before unmounting its backing device.
exec /bin/bash -c '
    if /usr/bin/umount /source; then echo ACP_CLEAN; else echo ACP_ABORT; fi
    echo b >/proc/sysrq-trigger
'
