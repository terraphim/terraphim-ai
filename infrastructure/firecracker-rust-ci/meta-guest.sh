#!/bin/bash
# PID 1 in the networkless small-repository VM; the host pins the project and marker.
set -eu
export PATH=/rust/bin:/usr/bin HOME=/work CARGO_HOME=/work/cargo LC_ALL=C
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_TERM_COLOR=never
export CARGO_BUILD_JOBS=4 CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_PROFILE_DEV_OPT_LEVEL=1 CARGO_PROFILE_TEST_OPT_LEVEL=1
export CARGO_PROFILE_DEV_STRIP=debuginfo CARGO_PROFILE_TEST_STRIP=debuginfo
export RUSTFLAGS='-C link-arg=-fno-use-linker-plugin'
mount -t proc proc /proc
trap 'echo SMALL_ABORT; echo b >/proc/sysrq-trigger' EXIT
mount -t tmpfs -o size=256m tmpfs /tmp
mount -t ext4 /dev/vdb /work
echo "SMALL_BOOT $(</proc/sys/kernel/random/boot_id)"
phase() { echo "SMALL_PHASE $1 $(</proc/uptime)"; }
cd /work/project
export CARGO_TARGET_DIR=/work/target
[[ -f $CARGO_HOME/config.toml && -f Cargo.lock ]]
[[ -f /source/meta ]]
export PATH=/rust/bin:/usr/bin:/work/tools
cargo --version
phase fmt
cargo fmt --all -- --check
phase clippy
cargo clippy --all-targets -- -D warnings
phase build
cargo build --locked
phase test
if [[ -f /source/bake ]]; then
    cargo test --all-targets --no-fail-fast --no-run
    phase eval
    cargo build --release --locked
else
    cargo test --all-targets --no-fail-fast
    phase eval
    bash scripts/ci-eval.sh
fi
cd /
phase 'done'
sync
umount /work
# Close Bash's script descriptor before unmounting the source device.
exec /bin/bash -c '
    if /usr/bin/umount /source; then echo SMALL_CLEAN; else echo SMALL_ABORT; fi
    echo b >/proc/sysrq-trigger
'
