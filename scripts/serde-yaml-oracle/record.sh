#!/usr/bin/env bash
# Re-record the serde_yaml 0.9.34 fixtures of three crates that no longer
# depend on serde_yaml (terraphim-ai#3699):
#   crates/terraphim_gitea_runner/tests/fixtures/serde_yaml-0.9.34/action_metadata.json
#   crates/terraphim_validation/tests/fixtures/serde_yaml-0.9.34/yaml_report.json
#   crates/terraphim_build_args/tests/fixtures/serde_yaml-0.9.34/build_config.json
#
#   scripts/serde-yaml-oracle/record.sh            # prepare, record, copy back
#   scripts/serde-yaml-oracle/record.sh --prepare DIR   # only build the tree
#
# BASE is the train-3.0 commit the fixtures were recorded at (#3760's merge),
# a fixed baseline where serde_yaml 0.9.34 is still a dev-dependency of all
# three crates. This script checks BASE out into a temporary
# worktree and replaces each crate's reference test with the one in this
# checkout plus the recorder in this directory. The recorder runs every
# comparison live against serde_yaml, then writes the fixture (and prints it
# between SERDE_YAML_FIXTURE_BEGIN/END lines). A failing comparison writes
# nothing, and the run fails.
#
# terraphim_build_args is excluded from the workspace and inherits workspace
# fields, so in the recording tree it gets its own [workspace] and literal
# edition and rust-version.
set -euo pipefail
BASE=ebb57fef116f51301b39c5d210a3622d2f975ce2
here=$(cd "$(dirname "$0")" && pwd)
root=$(git -C "$here" rev-parse --show-toplevel)

prepare() {
  local wt=$1
  git -C "$root" worktree add --detach "$wt" "$BASE" >&2
  local gr=crates/terraphim_gitea_runner va=crates/terraphim_validation ba=crates/terraphim_build_args
  mkdir -p "$wt/$gr/src/actions"
  cat "$root/$gr/src/actions/yaml_reference.rs" "$here/gitea_runner_record.rs" \
    > "$wt/$gr/src/actions/yaml_reference.rs"
  printf '\n#[cfg(test)]\nmod yaml_reference;\n' >> "$wt/$gr/src/actions.rs"
  cat "$root/$va/src/reporting/yaml_reference.rs" "$here/validation_record.rs" \
    > "$wt/$va/src/reporting/yaml_reference.rs"
  printf '\n#[cfg(test)]\nmod yaml_reference;\n' >> "$wt/$va/src/reporting/mod.rs"
  cat "$root/$ba/tests/yaml_config.rs" "$here/build_args_record.rs" > "$wt/$ba/tests/yaml_config.rs"
  sed -i.bak -e 's/^edition.workspace = true$/edition = "2024"/' \
             -e 's/^rust-version.workspace = true$/rust-version = "1.91"/' "$wt/$ba/Cargo.toml"
  rm "$wt/$ba/Cargo.toml.bak"
  # The same terraphim_yaml revision as the workspace lock at BASE.
  local yaml_rev
  yaml_rev=$(sed -n '/^name = "terraphim_yaml"$/,/^source/{s/^source = "git+.*#\([0-9a-f]\{40\}\)"$/\1/p;}' "$wt/Cargo.lock")
  [ ${#yaml_rev} -eq 40 ] || { echo "no terraphim_yaml revision in $wt/Cargo.lock" >&2; exit 1; }
  printf '\n[workspace]\n\n[patch.crates-io]\nterraphim_yaml = { git = "https://git.terraphim.cloud/terraphim/terraphim-core", rev = "%s" }\n' \
    "$yaml_rev" >> "$wt/$ba/Cargo.toml"
}

if [ "${1:-}" = --prepare ]; then
  prepare "$2"
  exit 0
fi

tmp=$(mktemp -d "${TMPDIR:-/tmp}/serde-yaml-oracle.XXXXXX")
wt=$tmp/ai
trap 'git -C "$root" worktree remove --force "$wt" >/dev/null 2>&1 || true; rm -rf "$tmp"' EXIT
prepare "$wt"
cd "$wt"
cargo --version
cargo tree -e normal,dev --target all -i serde_yaml@0.9.34 -p terraphim_gitea_runner
cargo test -p terraphim_gitea_runner --lib actions::yaml_reference::record_serde_yaml_results -- --exact
cargo test -p terraphim_validation --lib reporting::yaml_reference::record_serde_yaml_results -- --exact
(cd crates/terraphim_build_args && cargo tree -e normal,dev -i serde_yaml@0.9.34 &&
  cargo test --test yaml_config record_serde_yaml_results -- --exact)
for f in crates/terraphim_gitea_runner/tests/fixtures/serde_yaml-0.9.34/action_metadata.json \
         crates/terraphim_validation/tests/fixtures/serde_yaml-0.9.34/yaml_report.json \
         crates/terraphim_build_args/tests/fixtures/serde_yaml-0.9.34/build_config.json; do
  mkdir -p "$root/$(dirname "$f")"
  cp "$f" "$root/$f"
  echo "recorded $f"
done
