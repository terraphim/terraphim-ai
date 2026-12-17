#!/usr/bin/env bash
# Run only the isolated, cache-only, persistent-session comparison.
set -euo pipefail
cd "$(dirname "$0")"
repl=${FCCTL_REPL_DIR:-../../../firecracker-rust-github/fcctl-repl}
mode=kg_session.py
files=(-C "$repl" examples/kg_session.rs src/serial_frame.rs src/headless.rs src/kg_api.rs)
if [[ $# == 1 && $1 == --barrier ]]; then
  mode=kg_barrier.py
  core=${FCCTL_CORE_DIR:-../../../firecracker-rust-github/fcctl-core}
  files+=(-C "$(cd "$core" && pwd)" examples/kg_disk.rs src/snapshot/disk.rs)
elif [[ $# != 0 ]]; then
  echo "usage: bash run-kg-session.sh [--barrier]" >&2
  exit 2
fi
COPYFILE_DISABLE=1 tar --no-xattrs -cf - kg_barrier.py kg_base.py kg-init.sh checkpoint_preflight.py kg_runner.py kg_recovery.py kg_session.py kg-session.sh \
  "${files[@]}" |
  ssh -o BatchMode=yes linux-laptop-gpu "mode=$mode;" 'set -eu
    umask 077
    d=$(mktemp -d "$HOME/.kg-session.XXXXXXXX")
    trap '\''rm -rf -- "$d"'\'' EXIT
    cd "$d"
    tar -xf -
    mv examples/kg_session.rs src/serial_frame.rs src/headless.rs src/kg_api.rs .
    python3 -B "$mode"'
