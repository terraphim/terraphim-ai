#!/usr/bin/env bash
# No registration on the production Gitea instance. Never sync a full checkout.
set -euo pipefail
cd "$(dirname "$0")"
mode=baseline
files=(kg_base.py kg-init.sh checkpoint_preflight.py kg_runner.py kg_recovery.py kg-step.sh)
if [[ $# == 1 && $1 == --native ]]; then
  mode=native
  core=${FCCTL_CORE_DIR:-../../../firecracker-rust-github/fcctl-core}
  files+=(-C "$core" examples/kg_disk.rs src/snapshot/disk.rs)
elif [[ $# != 0 ]]; then
  echo 'usage: bash run-kg-recovery.sh [--native]' >&2
  exit 2
fi
COPYFILE_DISABLE=1 tar -cf - "${files[@]}" |
  ssh -o BatchMode=yes linux-laptop-gpu "mode=$mode;" 'set -eu
    umask 077
    d=$(mktemp -d "$HOME/.kg-recovery.XXXXXXXX")
    trap '\''rm -rf -- "$d"'\'' EXIT
    cd "$d"
    tar -xf -
    if test "$mode" = native; then test -f src/snapshot/disk.rs && test -f examples/kg_disk.rs || exit 2; set -- --native; else set --; fi
    python3 -B kg_recovery.py "$@"'
