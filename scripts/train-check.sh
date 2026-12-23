#!/usr/bin/env bash
# Release-train drift check (terraphim/terraphim-ai#3720): this repo against
# terraphim/terraphim-release-train's release-train.toml at a pinned revision.
# main passes --release: no [patch] for train crates is allowed there.
set -euo pipefail
REPO_NAME="terraphim-ai"
RT_REV="${TRAIN_REV:-99f00693261e5a05d1c2ae970f03275366704d6d}"
dir="$(mktemp -d "${TMPDIR:-/tmp}/release-train.XXXXXX")"
trap 'rm -rf "$dir"' EXIT
git clone -q https://git.terraphim.cloud/terraphim/terraphim-release-train.git "$dir"
git -C "$dir" checkout -q "$RT_REV"
cargo run --quiet --locked --manifest-path "$dir/train-check/Cargo.toml" --bin train-check -- \
  --train "$dir/release-train.toml" --repo "$REPO_NAME" --workspace . "$@"
