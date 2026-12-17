#!/usr/bin/env bash
# Transfer only pilot scripts, never a checkout, credentials or build directory.
set -euo pipefail
cd "$(dirname "$0")"
COPYFILE_DISABLE=1 tar -cf - kg_base.py kg-init.sh checkpoint_preflight.py |
  ssh -o BatchMode=yes linux-laptop-gpu 'set -eu
    umask 077
    d=$(mktemp -d "$HOME/.kg-pilot.XXXXXXXX")
    trap '\''rm -f "$d/kg_base.py" "$d/kg-init.sh" "$d/checkpoint_preflight.py"; rmdir "$d"'\'' EXIT
    cd "$d"
    tar -xf -
    python3 -B kg_base.py'
