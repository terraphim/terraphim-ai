#!/usr/bin/env bash
# Run only the isolated, cache-only, persistent-session comparison.
set -euo pipefail
cd "$(dirname "$0")"
repl=${FCCTL_REPL_DIR:-../../../firecracker-rust-github/fcctl-repl}
COPYFILE_DISABLE=1 tar -cf - kg_base.py kg-init.sh checkpoint_preflight.py kg_runner.py kg_recovery.py kg_session.py kg-session.sh \
  -C "$repl" examples/kg_session.rs src/serial_frame.rs src/headless.rs |
  ssh -o BatchMode=yes linux-laptop-gpu 'set -eu
    umask 077
    d=$(mktemp -d "$HOME/.kg-session.XXXXXXXX")
    trap '\''rm -rf -- "$d"'\'' EXIT
    cd "$d"
    tar -xf -
    mv examples/kg_session.rs src/serial_frame.rs src/headless.rs .
    python3 -B kg_session.py'
