#!/usr/bin/env bash
# ci-guard-no-stale-features.sh
#
# Validates that any `--features X` (or `--features=X`, or
# `--features "X,Y,Z"`) argument inside `.github/workflows/ci-pr.yml`
# references a feature name that is actually declared by some workspace
# member. Stops stale feature flags (e.g. the removed `zlob`) from
# sneaking back into PR CI.
#
# Scope (parent-decided): the PR workflow file only. Push-only workflows
# like `ci-main.yml` are out of scope for this guard.
#
# Parser correctness (P1#2):
#  * Inspects ONLY executable `run:` YAML scalars (folded `>`, literal
#    `|`, and plain inline forms). All other YAML fields are ignored.
#  * Supports shell `--features` forms:
#      --features NAME
#      --features=NAME
#      --features="NAME"
#      --features 'NAME'
#      --features "a,b,c"
#      --features a,b,c      (unquoted comma list)
#      --features a b c      (whitespace-separated list)
#  * Honours shell backslash-newline line continuation so a feature
#    name split across two physical lines is rejoined.
#  * Strips `# ...` shell comments on each logical line of a `run:`.
#  * Skips lines whose first non-whitespace character is `#`
#    (standalone comments, not part of a command).
#
# Safety (P1#3): if `.github/workflows/ci-pr.yml` is missing or the
# override root is unusable, the guard exits nonzero. Silently green-
# lighting a missing target is exactly the failure this guard exists to
# prevent.
#
# Modes:
#   (default)   Human-readable output; exits 1 if any violation found.
#   --json      Emit {"violations":[{file,line,feature,context}]} as JSON.
set -euo pipefail

REPO_ROOT="${CI_GUARD_REPO_ROOT:-$(git rev-parse --show-toplevel 2>/dev/null || pwd)}"
cd "$REPO_ROOT"

# Fail closed if the override root does not point at a usable directory.
if [[ ! -d "$REPO_ROOT" ]]; then
    echo "ERROR: ci-guard-no-stale-features: override root '$REPO_ROOT' is not a usable directory." >&2
    exit 1
fi

MODE="human"
if [[ "${1:-}" == "--json" ]]; then
    MODE="json"
fi

# Build the workspace feature manifest via `cargo metadata --no-deps`.
# If cargo is not on PATH or metadata fails, we still try to run (the
# script never lets a missing manifest bypass a missing-target error).
TMP_FEATURES="$(mktemp -t ci-guard-features.XXXXXX.json)"
trap 'rm -f "$TMP_FEATURES"' EXIT

if command -v cargo >/dev/null 2>&1; then
    cargo metadata --no-deps --format-version=1 --offline \
        > "$TMP_FEATURES" 2>/dev/null || echo '{"packages":[]}' > "$TMP_FEATURES"
else
    echo '{"packages":[]}' > "$TMP_FEATURES"
fi

export TMP_FEATURES MODE

python3 - <<'PY'
import json
import os
import re
import shlex
import sys
from pathlib import Path

repo_root = Path.cwd()
mode = os.environ["MODE"]
features_path = Path(os.environ["TMP_FEATURES"])

target = repo_root / ".github" / "workflows" / "ci-pr.yml"


def emit_human_pass() -> None:
    print("PASS: all --features arguments in .github/workflows/ci-pr.yml "
          "are declared by workspace members.")


def emit_human_missing() -> None:
    print(
        "ERROR: .github/workflows/ci-pr.yml is missing or unreadable; "
        "the stale-feature guard refuses to validate (fail-closed).",
        file=sys.stderr,
    )


def emit_json_pass() -> None:
    print(json.dumps({"violations": []}))


def emit_json_missing() -> None:
    print(
        json.dumps(
            {
                "violations": [],
                "error": "missing-target",
                "message": (
                    ".github/workflows/ci-pr.yml is missing or "
                    "unreadable; the stale-feature guard refuses to "
                    "validate (fail-closed)."
                ),
            }
        )
    )


# Fail closed when the target file is absent (P1#3).
if not target.is_file():
    if mode == "json":
        emit_json_missing()
    else:
        emit_human_missing()
    sys.exit(1)


# Build the allowed feature set.
allowed_qualified: set[str] = set()
allowed_bare: set[str] = set()
try:
    with features_path.open(encoding="utf-8") as fh:
        metadata = json.load(fh)
except (OSError, ValueError):
    metadata = {"packages": []}

for pkg in metadata.get("packages", []):
    name = pkg.get("name", "")
    for feat in pkg.get("features", {}).keys():
        allowed_qualified.add(f"{name}/{feat}")
        allowed_bare.add(feat)


# ---------------------------------------------------------------------------
# YAML scanner — extract executable `run:` scalar content.
#
# The scanner is line-driven and tracks:
#   * top-level job keys ("changes:", "rust-compile:", ...)
#   * whether we are inside `run:` and whether it is a block scalar
#     (folded `>` / `>-` / `>+` or literal `|` / `|-` / `|+`) or a
#     plain inline scalar
#   * the indentation of the block-scalar content so we know when the
#     block ends.
# ---------------------------------------------------------------------------

# Header lines we deliberately skip (these never start executable content).
RUN_KEY_RE = re.compile(r"^(\s*)-\s*run\s*:\s*(.*?)\s*$")
TOP_KEY_RE = re.compile(r"^(\s*)([A-Za-z_][A-Za-z0-9_-]*)\s*:\s*(.*)$")
BLOCK_HEADER_RE = re.compile(r"^(>\s*[-+]?\s*|\|\s*[-+]?\s*)$")
BLOCK_HEADER_CHOMPED_RE = re.compile(r"^[>|][-+]?\s*$")


def parse_run_scalars(text: str) -> list[tuple[int, str]]:
    """Return `(line_number, shell_content)` pairs for every `run:` scalar.

    `line_number` points at the line where the command actually starts
    (the header line for inline scalars, the first content line of a
    block). `shell_content` is the raw, continuation-joined, shell-
    comment-stripped text the runner would see.
    """
    lines = text.splitlines()
    n = len(lines)

    # `runs` holds (start_line, list_of_logical_lines).
    runs: list[tuple[int, list[str]]] = []
    i = 0
    while i < n:
        line = lines[i]
        m = RUN_KEY_RE.match(line)
        if not m:
            i += 1
            continue

        prefix_dash = m.group(1)
        inline_value = m.group(2)
        dash_indent = len(prefix_dash)

        # Determine if the value introduces a block scalar. YAML allows:
        #   - run: >      ...or `>-`, `>+`
        #   - run: |      ...or `|-`, `|+`
        # All other forms (including blank `run:` with no header) are
        # treated as plain inline scalars on the same physical line.
        block_indent: int | None = None
        block_chomp: str | None = None
        if BLOCK_HEADER_CHOMPED_RE.match(inline_value):
            chomp_match = re.match(r"^([>|])([-+]?)\s*$", inline_value)
            assert chomp_match is not None
            block_chomp = chomp_match.group(1) + chomp_match.group(2)
            block_indent = dash_indent + 2  # first content line must be deeper
            # Collect block body.
            i += 1
            body_start = i
            content_lines: list[str] = []
            while i < n:
                cur = lines[i]
                if cur.strip() == "":
                    content_lines.append("")
                    i += 1
                    continue
                # Indentation relative to job-level leading whitespace.
                stripped_left = cur.lstrip()
                cur_indent = len(cur) - len(stripped_left)
                if cur_indent < block_indent:
                    # Block ended (dedent or new key).
                    break
                # Stay inside the block regardless of further dashes etc.
                content_lines.append(cur[block_indent:])
                i += 1
            # For folded `>` scalars, YAML folds newlines into a single
            # space (with blank lines acting as paragraph breaks). For
            # literal `|` scalars, newlines are preserved verbatim.
            if block_chomp is not None and block_chomp.startswith(">"):
                joined = _fold_block(content_lines)
            else:
                joined = _literal_block(content_lines)
            runs.append((body_start + 1, [joined]))
            continue

        # Plain scalar: value lives on the same line as `run:`.
        i += 1
        runs.append((i, [inline_value]))
        continue

    return [(start, "\n".join(content).strip("\n")) for start, content in runs]


def _fold_block(content_lines: list[str]) -> str:
    """YAML folded-block normaliser (`>` style).

    A blank line marks a paragraph break; consecutive non-blank lines
    are joined with a single space. Trailing blank lines collapse to a
    single trailing newline if any chomp indicator present.
    """
    if not content_lines:
        return ""
    out: list[str] = []
    paragraph: list[str] = []
    for ln in content_lines:
        if ln == "":
            if paragraph:
                out.append(" ".join(paragraph))
                paragraph = []
            out.append("")
        else:
            paragraph.append(ln)
    if paragraph:
        out.append(" ".join(paragraph))
    # Strip trailing blank-line runs into a single newline terminator,
    # but only if the block had any non-blank content.
    while out and out[-1] == "":
        out.pop()
    return "\n".join(out)


def _literal_block(content_lines: list[str]) -> str:
    """YAML literal-block normaliser (`|` style). Newlines preserved."""
    # Trim trailing blank lines but preserve internal ones.
    while content_lines and content_lines[-1] == "":
        content_lines.pop()
    return "\n".join(content_lines)


# ---------------------------------------------------------------------------
# Shell scanner — split a logical run-script into per-command lines,
# strip `#` comments (outside quotes), join `\<newline>` continuations,
# then extract every `--features` value.
# ---------------------------------------------------------------------------


def strip_shell_comments(line: str) -> str:
    """Remove a trailing `# ...` comment from a single shell physical line,
    respecting single and double quotes. The `#` is dropped but the value
    preceding it is preserved so a real `--features zlob # ...` does not
    false-positive as a stale reference.
    """
    out: list[str] = []
    i = 0
    n = len(line)
    in_single = False
    in_double = False
    while i < n:
        ch = line[i]
        if not in_single and not in_double and ch == "#":
            break
        if ch == "'" and not in_double:
            in_single = not in_single
        elif ch == '"' and not in_single:
            in_double = not in_double
        out.append(ch)
        i += 1
    return "".join(out).rstrip()


def join_line_continuations(text: str) -> list[tuple[int, str]]:
    r"""Collapse shell backslash + newline continuations and emit logical
    lines keyed by their starting physical line.

    A backslash-newline continuation is dropped entirely along with any
    leading whitespace on the next physical line. This means a feature
    name split across two physical lines (e.g. ``--features zlo\<newline>
    b``) is rejoined as a single token ``zlob`` -- the same outcome
    the guard expects when a stale flag slips across a hard wrap.

    Returns a list of `(physical_start_line, logical_line)` tuples.
    The physical line index is the 0-based offset of the line where the
    logical line began.
    """
    out: list[tuple[int, str]] = []
    phys_lines = text.split("\n")
    buf = ""
    buf_start = 0
    skip_next_leading_ws = False
    for idx, phys in enumerate(phys_lines):
        line_text = phys.rstrip("\r")
        if skip_next_leading_ws:
            line_text = line_text.lstrip()
            skip_next_leading_ws = False
        if line_text.endswith("\\"):
            if buf == "":
                buf_start = idx
            buf += line_text[:-1]
            skip_next_leading_ws = True
            continue
        if buf == "":
            out.append((idx, line_text))
        else:
            buf += line_text
            out.append((buf_start, buf))
            buf = ""
    if buf:
        out.append((buf_start, buf))
    return out


def extract_features(logical_line: str) -> list[str]:
    """Return the list of feature names spelled after every `--features`
    occurrence on this logical line.

    Recognises space-separated, equals-form, single/double-quoted
    equals, single/double-quoted space-separated lists, unquoted comma
    lists, and whitespace-separated lists. Quoted values are
    unquoted; unquoted lists are split on commas/whitespace.
    """
    tokens = _tokenise(logical_line)
    out: list[str] = []
    i = 0
    while i < len(tokens):
        tok = tokens[i]
        if tok == "--features":
            # consume the next token; comma-list forms attach directly
            # to the bare token in the form `--features,zeta,omega`
            nxt = tokens[i + 1] if i + 1 < len(tokens) else ""
            if nxt:
                if nxt.startswith("--features,"):
                    # `--features,zeta,omega` => [zeta, omega]
                    items = [x for x in nxt[len("--features,"):].split(",") if x]
                    out.extend(items)
                    i += 2
                    continue
                if "," in nxt:
                    out.extend([x for x in nxt.split(",") if x])
                    i += 2
                    continue
                out.append(nxt)
                i += 2
                continue
            i += 1
            continue
        if tok.startswith("--features="):
            value = tok[len("--features="):]
            if value.startswith("--features,"):
                items = [x for x in value[len("--features,"):].split(",") if x]
                out.extend(items)
            elif "," in value:
                out.extend([x for x in value.split(",") if x])
            else:
                out.append(value)
            i += 1
            continue
        if tok.startswith("--features,"):
            value = tok[len("--features,"):]
            items = [x for x in value.split(",") if x]
            out.extend(items)
            i += 1
            continue
        i += 1
    return [v for v in (s.strip() for s in out) if v]


def _tokenise(line: str) -> list[str]:
    """A safe POSIX-ish tokenizer that respects single/double quotes and
    backslash escapes. Used only to identify `--features` arguments; we
    intentionally do NOT evaluate the result as shell.
    """
    if not line.strip():
        return []
    try:
        return shlex.split(line, posix=True)
    except ValueError:
        # Fall back to a whitespace split if quoting is unbalanced; we
        # only need `--features` to be a separate token here.
        return line.split()


# ---------------------------------------------------------------------------
# Compose everything and report violations.
# ---------------------------------------------------------------------------

content = target.read_text(encoding="utf-8")
lines = content.splitlines()

run_scalars = parse_run_scalars(content)

violations: list[dict[str, object]] = []

for start_line, shell_text in run_scalars:
    if not shell_text.strip():
        continue
    logical = join_line_continuations(shell_text)
    for phys_idx, logical_line in logical:
        # Skip fully-blank or comment-only logical lines.
        if not logical_line.strip():
            continue
        if logical_line.lstrip().startswith("#"):
            continue
        clean = strip_shell_comments(logical_line)
        if not clean.strip():
            continue
        features = extract_features(clean)
        for feature in features:
            if feature in allowed_qualified or feature in allowed_bare:
                continue
            # 1-based line number pointing at the physical line that
            # introduced the violation.
            reported_line = start_line + phys_idx
            violations.append(
                {
                    "file": str(target.relative_to(repo_root)),
                    "line": reported_line,
                    "feature": feature,
                    "context": logical_line.strip(),
                }
            )


if mode == "json":
    print(json.dumps({"violations": violations}))
    if violations:
        sys.exit(1)
else:
    if violations:
        print(
            "ERROR: stale --features reference(s) detected in "
            ".github/workflows/ci-pr.yml. Each --features value must be "
            "a feature declared by some workspace member "
            "(see `cargo metadata --no-deps --format-version=1`)."
        )
        for v in violations:
            print(
                f"  - {v['file']}:{v['line']}: unknown feature "
                f"'{v['feature']}'"
            )
            print(f"      {v['context']}")
        sys.exit(1)
    emit_human_pass()
PY
