#!/bin/bash
# PID 1 for the networkless kg-agents pilot only. No host mounts or SSH.
set -eu
export PATH=/rust/bin:/usr/bin HOME=/work CARGO_HOME=/work/cargo
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_BUILD_JOBS=2 RUST_BACKTRACE=0 CARGO_TERM_COLOR=never
shutdown() {
    local rc=$?
    trap - EXIT
    cd /
    sync
    if umount /work && (( rc == 0 )); then
        echo 'KG_DISK_CLEAN'
    else
        echo "KG_FAILED rc=$rc"
    fi
    # Firecracker exits on a guest reboot. All other disks are read-only.
    echo b >/proc/sysrq-trigger
}
mount -t proc proc /proc
trap shutdown EXIT
mount -t tmpfs -o size=128m tmpfs /tmp
mount -t ext4 /dev/vdb /work
cd /work/project
rustc -V
cargo -V
if [[ -b /dev/vdc ]]; then
    mount -t ext4 -o ro /dev/vdc /source
    cp /source/*.rs crates/terraphim_codebase_eval/src/
    rustfmt --edition 2024 --check crates/terraphim_codebase_eval/src/lib.rs
    echo KG_TEST
    cargo test --frozen -p terraphim_codebase_eval --lib
else
    echo KG_WARM
    cargo test --frozen -p terraphim_codebase_eval --lib --no-run
    # Do not put the placeholder's fingerprints or test binary in the seed.
    cargo clean --frozen -p terraphim_codebase_eval
fi
