#!/usr/bin/env bash
# CI unit-test run (`yarn test:ci`): builds the exact terraphim_server binary
# from this checkout, then runs vitest with the real-server config-plane
# suites (src/lib/configClient.test.ts) required rather than skipped
# (TERRAPHIM_CONFIG_SECURITY_E2E=1, issue #3543). A first argument of
# `--coverage` turns coverage on; other arguments go to vitest.
set -euo pipefail

desktop_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
repo_root="$(cd "$desktop_dir/.." && pwd)"

if ! command -v cargo >/dev/null 2>&1; then
    echo "test:ci needs cargo to build terraphim_server for the config-plane tests" >&2
    exit 1
fi

# Take the executable path from cargo itself, so CARGO_TARGET_DIR and the
# profile are honoured and a stale binary elsewhere is never picked up.
server_bin="$(
    cd "$repo_root" &&
        cargo build -p terraphim_server --message-format=json-render-diagnostics |
        node -e '
            let path = "";
            require("readline").createInterface({ input: process.stdin }).on("line", (line) => {
                const message = JSON.parse(line);
                if (message.reason === "compiler-artifact" && message.target.name === "terraphim_server" && message.executable) {
                    path = message.executable;
                }
            }).on("close", () => process.stdout.write(path));
        '
)"
if [[ -z "$server_bin" || ! -x "$server_bin" ]]; then
    echo "cargo build -p terraphim_server did not report a terraphim_server executable" >&2
    exit 1
fi

echo "Config-plane tests use $server_bin"
cd "$desktop_dir"
export CI=true
export TERRAPHIM_CONFIG_SECURITY_E2E=1
export TERRAPHIM_SERVER_BIN="$server_bin"
coverage_flag=--no-coverage
if [[ "${1:-}" == "--coverage" ]]; then
    coverage_flag=--coverage
    shift
fi
exec "$desktop_dir/node_modules/.bin/vitest" run --reporter=verbose "$coverage_flag" "$@"
