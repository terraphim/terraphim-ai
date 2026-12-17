#!/usr/bin/env bash
# Reduced offline build, then isolated native canaries (no live runner registration).
set -euo pipefail
cd "$(dirname "$0")"
fc=$(cd "${FCCTL_DIR:-../../../firecracker-rust-github}" && pwd)
COPYFILE_DISABLE=1 tar --no-xattrs -cf - kg_native.py kg_build.py kg_runner.py kg_base.py kg_recovery.py checkpoint_preflight.py kg-init.sh kg-session.sh \
  -C ../.. crates/terraphim_{gitea,github}_runner/{src,Cargo.toml} crates/terraphim_github_runner/examples/kg_dispatch.rs crates/terraphim_gitea_runner/default_policy.md .gitea/workflows/native-ci.yml \
  -C "$fc" fcctl-repl/src/{serial_frame,headless,kg_api}.rs fcctl-core/src/snapshot/disk.rs fcctl-web/src/{kg_machine,kg_server}.rs |
  ssh -o BatchMode=yes linux-laptop-gpu 'set -eu
    umask 077
    d=$(mktemp -d "$HOME/.kg-native.XXXXXXXX")
    trap '\''rm -rf -- "$d"'\'' EXIT
    cd "$d"
    tar -xf -
    python3 -B kg_build.py >&2
    KG_BIN_DIR="$d/target/debug" python3 -B kg_native.py'
