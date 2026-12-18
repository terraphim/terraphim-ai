#!/bin/bash
# Provision in a fresh private directory on linux-laptop-gpu, never on replay.
# $1 is a local Core Git checkout, $2 the exported pinned train-check tree.
set -euo pipefail
umask 077
[[ $# == 2 && $(stat -c %a .) == 700 && -O . ]]
for path in src train tool vendor loopback; do
    [[ ! -e $path && ! -L $path ]] || { echo "Already staged: $path" >&2; exit 1; }
done
scripts=$(cd "$(dirname "$0")" && pwd)
PYTHONPATH="$scripts${PYTHONPATH:+:$PYTHONPATH}" python3 -B -s - "$1" <<'PY'
import sys
from pathlib import Path
from core_source import stage
stage(Path(sys.argv[1]), Path('src'))
PY
cp --reflink=always -a "$2" train
rust=$HOME/.rustup/toolchains/1.99.0-x86_64-unknown-linux-gnu
mkdir -p tool/lib/rustlib loopback
cp --reflink=always -a "$rust/bin" tool/
cp --reflink=always -a "$rust"/lib/lib* tool/lib/
cp --reflink=always -a "$rust/lib/rustlib/x86_64-unknown-linux-gnu" tool/lib/rustlib/
cp -L /usr/bin/ip /usr/lib/{libbpf.so.1,libelf.so.1,libmnl.so.0,libcap.so.2,libz.so.1,libzstd.so.1} loopback/
# Cargo treats a relative sibling manifest under src/.. as a workspace member.
train=$PWD/train/train-check/Cargo.toml
(cd src && cargo +1.99.0 vendor --offline --locked --sync "$train" ../vendor >/dev/null)
