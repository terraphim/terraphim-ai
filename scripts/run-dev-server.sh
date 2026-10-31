#!/usr/bin/env bash
# Start terraphim_server for desktop and local development (issue #3543).
#
# Runs the server in loopback mode: bound to a loopback address, no config
# key, and TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK=1. The config
# endpoints then accept requests without a key, but only with a loopback Host
# header (localhost, 127.0.0.1, [::1]) or one listed in
# TERRAPHIM_SERVER_ALLOWED_HOSTS. Never use this for a shared or exposed
# server: bind anything else and set TERRAPHIM_SERVER_API_KEY instead.
#
# Usage: bash scripts/run-dev-server.sh [--release] [-- server args...]
#   TERRAPHIM_DEV_PORT   port to listen on (default 8000)
#   Example: bash scripts/run-dev-server.sh -- --config terraphim_server/default/terraphim_engineer_config.json
set -euo pipefail

repo_root="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$repo_root"

cargo_flags=()
if [[ "${1:-}" == "--release" ]]; then
    cargo_flags+=(--release)
    shift
fi
if [[ "${1:-}" == "--" ]]; then
    shift
fi

export TERRAPHIM_SERVER_HOSTNAME="127.0.0.1:${TERRAPHIM_DEV_PORT:-8000}"
export TERRAPHIM_SERVER_ALLOW_UNAUTHENTICATED_LOOPBACK=1
# A key in the environment would switch the server to key mode; loopback
# mode is the point of this script, so drop it.
unset TERRAPHIM_SERVER_API_KEY

echo "terraphim_server dev mode on http://${TERRAPHIM_SERVER_HOSTNAME} (loopback, no config key)"
exec cargo run ${cargo_flags[@]+"${cargo_flags[@]}"} -p terraphim_server --bin terraphim_server -- "$@"
