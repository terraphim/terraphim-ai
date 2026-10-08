#!/usr/bin/env bash
# publish-to-terraphim-registry.sh -- publish a workspace crate to the
# internal `terraphim` Cargo registry (Gitea packages, org `terraphim`).
#
# Usage:
#   scripts/publish-to-terraphim-registry.sh <crate> [--dry-run] [cargo publish args...]
#
# Environment:
#   GITEA_TOKEN   a Gitea access token with package write for `terraphim`
#                 (for example: source ~/.config/terraphim/gitea.env)
#
# Cargo sends CARGO_REGISTRIES_TERRAPHIM_TOKEN verbatim as the Authorization
# header, and Gitea accepts it with a "Bearer " prefix (a bare token is
# refused), so this is plain `cargo publish --registry terraphim` with that
# prefix added. Crates restricted with `publish = ["terraphim"]` publish
# normally. Nothing is written to ~/.cargo and nothing runs in the
# background. The token is passed only in the environment of `cargo
# publish` and never printed.

set -euo pipefail
# Never trace the token, even when run with `bash -x` or an inherited xtrace.
set +x

usage="usage: $(basename "$0") <crate> [--dry-run] [cargo publish args...]"
crate="${1:?$usage}"
shift

token="${GITEA_TOKEN:-}"
if [ -z "$token" ]; then
  echo "GITEA_TOKEN is not set; source ~/.config/terraphim/gitea.env first" >&2
  exit 2
fi
# A Gitea token is 40 hex characters. Anything else is usually the
# unresolved 1Password reference; say so without revealing anything about
# the value.
if ! [[ "$token" =~ ^[0-9a-f]{40}$ ]]; then
  echo "GITEA_TOKEN is invalid; regenerate gitea.env" >&2
  exit 2
fi

CARGO_REGISTRIES_TERRAPHIM_TOKEN="Bearer ${token}" \
  exec cargo publish --registry terraphim -p "$crate" "$@"
