#!/bin/bash
# PID 1 for the canary. The host supplies one fixed phase, never shell text.
set -eu
export PATH=/rust/bin:/usr/bin HOME=/work CARGO_HOME=/work/cargo
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_BUILD_JOBS=2 RUST_BACKTRACE=0 CARGO_TERM_COLOR=never
shutdown() {
    local rc=$?
    trap - EXIT
    cd /
    sync
    if umount /work; then
        echo "KG_CLEAN phase=$kg_phase rc=$rc"
    fi
    echo b >/proc/sysrq-trigger
}
mount -t proc proc /proc
trap shutdown EXIT
mount -t tmpfs -o size=128m tmpfs /tmp
mount -t ext4 /dev/vdb /work
cd /work/project
crate=terraphim_codebase_eval
fixture=crates/$crate/fixtures/manifest-minimal.toml
case "$kg_phase" in
    build)
        mount -t ext4 -o ro /dev/vdc /source
        cp /source/*.rs crates/$crate/src/
        rustfmt --edition 2024 --check crates/$crate/src/lib.rs
        cargo test --frozen -p "$crate" --lib --no-run
        echo compiled > /work/marker
        ;;
    inject|test)
        [[ $(</work/marker) == compiled ]]
        if [[ $kg_phase == inject ]]; then
            echo broken > /work/marker
            echo 'invalid = [' > "$fixture"
        fi
        cargo test --frozen -p "$crate" --lib
        ;;
    *) exit 64 ;;
esac
