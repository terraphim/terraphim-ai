#!/bin/bash
# Diagnostic PID 1. Only the host may choose the challenge, after snapshot/restore.
set -eu
export PATH=/usr/bin LC_ALL=C

# A NUL delimiter makes embedded NUL observable (ordinary Bash read drops it).
# Accept exactly LF or CRLF, with no whitespace folding or partial EOF frames.
read_frame() {
    local byte
    frame=''
    while IFS= read -r -d '' -n 1 byte; do
        case $byte in
            '') return 1 ;;
            # Noncanonical TTY echo can end with literal ^J rather than LF.
            $'\n') printf '\n'; frame=${frame%$'\r'}; return 0 ;;
        esac
        (( ${#frame} < 33 )) || return 1
        frame+=$byte
    done
    return 1
}

printf 'KG_TEMPLATE_INIT\n'
read_frame || exit 64
case $frame in
    warm)
        # Bounded by the verified read-only root and a fixed file allowlist.
        # Force actual reads, not a reflink or sparse-copy shortcut. No work or
        # source mount, compiler invocation, or persistent output before handoff.
        [[ -c /dev/null ]]
        files=(/rust/bin/rustdoc /rust/lib/librustc_driver*.so /rust/lib/libLLVM.so.*)
        (( ${#files[@]} <= 8 ))
        for file in "${files[@]}"; do
            [[ -f $file && ! -L $file ]]
            cp --reflink=never --sparse=never -- "$file" /dev/null
        done
        ;;
    cold) ;;
    *) exit 64 ;;
esac
printf 'KG_TEMPLATE_READY\n'
read_frame || exit 64
[[ $frame =~ ^[0-9a-f]{32}$ ]] || exit 64
printf 'KG_ACK %s\n' "$frame"
read_frame || exit 64
case $frame in
    job) exec /kg-init ;;
    stop)
        mount -t proc proc /proc
        printf 'KG_STOPPED\n'
        printf 'b\n' > /proc/sysrq-trigger
        exit 1
        ;;
    *) exit 64 ;;
esac
