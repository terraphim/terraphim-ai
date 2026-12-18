#!/bin/bash
# PID 1 on a private R19 clone. The host mounts the input disk read-only.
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
cd /work/project
[[ -f Cargo.lock && -d /work/target && -f /source/src/Cargo.lock ]]
# Clean with the old target inventory still present (including deleted tests).
# Only fixed workspace packages may become paths or Cargo arguments.
mapfile -t packages < /source/packages
args=()
for package in "${packages[@]}"; do
    case $package in
        terraphim-protocol-core|terraphim-protocol-engine-events|protocol-adapters|protocol-decision-trace|protocol-demo|protocol-knowledge|protocol-raptorq|protocol-runner) ;;
        *) exit 64 ;;
    esac
    args+=(-p "$package")
done
if (( ${#args[@]} )); then
    CARGO_TARGET_DIR=/work/target cargo clean --locked "${args[@]}"
fi
for package in "${packages[@]}"; do
    member="crates/${package#terraphim-}"
    [[ -f /source/src/$member/Cargo.toml ]]
    rm -rf -- "$member"
    cp -R -- "/source/src/$member" "$member"
    echo "ACP_CLEANED $package"
done
rm -rf -- .gitea/workflows
if [[ -d /source/src/.gitea/workflows ]]; then
    cp -R -- /source/src/.gitea/workflows .gitea/workflows
fi
phase() { echo "ACP_PHASE $1 $(</proc/uptime)"; }
phase train
# Leave Cargo progress visible so a train-check dependency miss also fails.
cargo run --locked --manifest-path /work/train/train-check/Cargo.toml --bin train-check -- \
    --train /work/train/release-train.toml --repo agent-communication-protocol --workspace . --release
export CARGO_TARGET_DIR=/work/target
phase fmt
cargo fmt --all -- --check
phase clippy
cargo clippy --workspace --all-targets --locked -- -W clippy::pedantic -W clippy::nursery
phase test
cargo test --workspace --locked
cd /
phase 'done'
sync
umount /work
exec /bin/bash -c '
    if /usr/bin/umount /source; then echo ACP_CLEAN; else echo ACP_ABORT; fi
    echo b >/proc/sysrq-trigger
'
