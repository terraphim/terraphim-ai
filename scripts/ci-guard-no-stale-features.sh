#!/usr/bin/env bash
# ci-guard-no-stale-features.sh
#
# Validates that any `--features X` (or `--features=X`, or `--features "X,Y,Z"`)
# argument inside `.github/workflows/ci-pr.yml` references a feature name that
# is actually declared by some workspace member. Stops stale feature flags
# (e.g. the removed `zlob`) from sneaking back into PR CI.
#
# Scope (parent-decided): the PR workflow file only. Push-only workflows
# like `ci-main.yml` are out of scope for this guard.
#
# Modes:
#   (default)   Human-readable output; exits 1 if any violation is found.
#   --json      Emit {"violations":[{file,line,feature,context}]} as JSON.
#
# Lines whose first non-whitespace character is `#` are skipped.
set -euo pipefail

REPO_ROOT="${CI_GUARD_REPO_ROOT:-$(git rev-parse --show-toplevel 2>/dev/null || pwd)}"
cd "$REPO_ROOT"

MODE="human"
if [[ "${1:-}" == "--json" ]]; then
    MODE="json"
fi

# Use a temporary workspace feature manifest so we don't repeatedly shell out
# to cargo metadata for each invocation. The guard is called once per CI run.
TMP_FEATURES="$(mktemp -t ci-guard-features.XXXXXX.json)"
trap 'rm -f "$TMP_FEATURES"' EXIT

cargo metadata --no-deps --format-version=1 --offline 2>/dev/null > "$TMP_FEATURES"

export TMP_FEATURES MODE

python3 - <<'PY'
import json
import os
import re
import sys
from pathlib import Path

repo_root = Path.cwd()
mode = os.environ["MODE"]
features_path = Path(os.environ["TMP_FEATURES"])

target = repo_root / ".github" / "workflows" / "ci-pr.yml"

# Build the allowed feature set from `cargo metadata --no-deps` output.
# Workspace feature names are package-qualified: "<crate>" / "feature".
# For comparison purposes we accept either the bare feature name (if it
# appears in any package) or the qualified "<pkg>/<feature>" form.
with features_path.open(encoding="utf-8") as fh:
    metadata = json.load(fh)

allowed_qualified: set[str] = set()
allowed_bare: set[str] = set()
for pkg in metadata.get("packages", []):
    name = pkg.get("name", "")
    for feat in pkg.get("features", {}).keys():
        allowed_qualified.add(f"{name}/{feat}")
        allowed_bare.add(feat)

violations: list[dict[str, object]] = []

if not target.is_file():
    # No PR workflow yet -- nothing to validate.
    if mode == "json":
        print(json.dumps({"violations": []}))
    else:
        print("PASS: no PR workflow file to validate.")
    sys.exit(0)

content = target.read_text(encoding="utf-8")
lines = content.splitlines()

# Regexes for the three supported syntaxes.
# 1) --features NAME      (space-separated single value)
# 2) --features=NAME      (equals form single value)
# 3) --features "a,b,c"   (comma list, double or single quotes)
RE_FEATURES_SPACE = re.compile(r"--features\s+([^\s\"']+)")
RE_FEATURES_EQUALS = re.compile(r"--features=([^\s\"']+)")
RE_FEATURES_LIST = re.compile(r"--features\s+([\"'])([^\"']*)\1")

def is_comment(line: str) -> bool:
    return line.lstrip().startswith("#")

for idx, line in enumerate(lines):
    if is_comment(line):
        continue

    found: list[tuple[str, str]] = []  # (feature, raw_token)
    for m in RE_FEATURES_LIST.finditer(line):
        raw = m.group(2)
        for token in raw.split(","):
            t = token.strip()
            if t:
                found.append((t, raw))
    for m in RE_FEATURES_SPACE.finditer(line):
        found.append((m.group(1), m.group(1)))
    for m in RE_FEATURES_EQUALS.finditer(line):
        found.append((m.group(1), m.group(1)))

    for feature, raw in found:
        if feature in allowed_qualified or feature in allowed_bare:
            continue
        violations.append({
            "file": str(target.relative_to(repo_root)),
            "line": idx + 1,
            "feature": feature,
            "context": line.strip(),
        })

if mode == "json":
    print(json.dumps({"violations": violations}))
    if violations:
        sys.exit(1)
else:
    if violations:
        print(
            "ERROR: stale --features reference(s) detected in "
            ".github/workflows/ci-pr.yml. Each --features value must be a "
            "feature declared by some workspace member "
            "(see `cargo metadata --no-deps --format-version=1`)."
        )
        for v in violations:
            print(
                f"  - {v['file']}:{v['line']}: unknown feature "
                f"'{v['feature']}'"
            )
            print(f"      {v['context']}")
        sys.exit(1)
    print(
        "PASS: all --features arguments in .github/workflows/ci-pr.yml are "
        "declared by workspace members."
    )
PY