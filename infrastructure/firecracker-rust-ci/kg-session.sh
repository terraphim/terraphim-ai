#!/bin/bash
# Networkless canary PID 1, installed as /kg-step in the session image.
set -eu
export PATH=/rust/bin:/usr/bin HOME=/work CARGO_HOME=/work/cargo LC_ALL=C
export CARGO_NET_OFFLINE=true CARGO_INCREMENTAL=0 CARGO_PROFILE_TEST_DEBUG=0
export CARGO_BUILD_JOBS=2 RUST_BACKTRACE=0 CARGO_TERM_COLOR=never

work_mounted=0
source_mounted=0
abort_or_reboot() {
    trap - EXIT
    # Best effort on abort. Only the explicit stop path can attest a clean disk.
    set +e
    cd /
    if (( work_mounted || source_mounted )); then sync; fi
    if (( work_mounted )); then umount /work; fi
    if (( source_mounted )); then umount /source; fi
    echo b >/proc/sysrq-trigger
}

mount -t proc proc /proc
trap abort_or_reboot EXIT
mount -t tmpfs -o size=128m tmpfs /tmp
mount -t ext4 /dev/vdb /work
work_mounted=1
mount -t ext4 -o ro /dev/vdc /source
source_mounted=1
cd /work/project
crate=terraphim_codebase_eval
fixture=crates/$crate/fixtures/manifest-minimal.toml
boot=$(</proc/sys/kernel/random/boot_id)
[[ $boot =~ ^[0-9a-f]{8}(-[0-9a-f]{4}){3}-[0-9a-f]{12}$ ]]

run_phase() {
    case $1 in
        build)
            cp /source/*.rs crates/$crate/src/
            rustfmt --edition 2024 --check crates/$crate/src/lib.rs
            cargo test --frozen -p "$crate" --lib --no-run
            echo compiled > /work/marker
            ;;
        test|inject)
            [[ $(</work/marker) == compiled ]]
            if [[ $1 == inject ]]; then
                echo broken > /work/marker
                echo 'invalid = [' > "$fixture"
            fi
            cargo test --frozen -p "$crate" --lib
            ;;
    esac
}

# Run mount transitions in PID 1: its cwd and mount bookkeeping must survive
# until the next request. Fail closed if the mount table cannot be confirmed.
quiesce_work() {
    local table id parent device root target rest saw_root=0
    cd / || return 1
    sync || return 1
    umount /work || return 1
    work_mounted=0
    table=$(</proc/self/mountinfo) || return 1
    while IFS=' ' read -r id parent device root target rest; do
        [[ -n $target && -n $rest && $target != /work ]] || return 1
        if [[ $target == / ]]; then saw_root=1; fi
    done <<< "$table"
    (( saw_root ))
}

resume_work() {
    mount -t ext4 /dev/vdb /work || return 1
    work_mounted=1
    cd /work/project || return 1
    [[ $(</work/marker) == compiled ]]
}

# Only the separately provisioned workspace image contains this trusted script.
workspace=0
if [[ -f /kg-workspace ]]; then
    workspace=1
    source /kg-workspace
fi
previous=none
rc=0
echo KG_READY
while IFS= read -r line; do
    line=${line%$'\r'}
    if [[ $line == stop ]]; then
        [[ $previous != none ]] || exit 64
        cd /
        sync
        if (( work_mounted )); then
            umount /work
            work_mounted=0
        fi
        umount /source
        source_mounted=0
        echo KG_STOPPED
        exit 0
    fi

    IFS=' ' read -r phase nonce <<< "$line"
    [[ $line == "$phase $nonce" && $nonce =~ ^[0-9a-f]{32}$ ]] || exit 64
    (( rc == 0 )) || exit 64
    case "$previous:$phase" in
        none:warm) (( workspace )) || exit 64 ;;
        none:build|none:test|build:test|build:inject) ;;
        build:quiesce|quiesce:resume|resume:test|resume:inject) ;;
        *) exit 64 ;;
    esac
    printf 'KG_STATE phase=%s boot=%s previous=%s\n' "$phase" "$boot" "$previous"
    case $phase in
        quiesce) quiesce_work || rc=$? ;;
        resume) resume_work || rc=$? ;;
        *)
            # Do not use `if run_phase`: Bash disables errexit in the tested function.
            set +e
            (set -e; run_phase "$phase") </dev/null
            rc=$?
            set -e
            ;;
    esac
    previous=$phase
    printf '\n__FCCTL_DONE_%s:%s\n' "$nonce" "$rc"
    # An uncertain mount state cannot attest a clean stop; abort and reboot.
    if [[ $phase == quiesce || $phase == resume ]] && (( rc != 0 )); then exit "$rc"; fi
done
exit 64  # EOF is not a clean stop.
