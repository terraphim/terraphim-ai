#!/usr/bin/env python3
"""Tests for stale feature selections in `.github/workflows/ci-main.yml`.

Scope: validates the MAIN-branch workflow `.github/workflows/ci-main.yml`
only. This is deliberately separate from
``tests/test_ci_guard_no_stale_features.py``, which scopes the existing
PR-only guard to ``ci-pr.yml``. The two test modules do not share state
and do not weaken or broaden each other's coverage.

Each `--features` value found in a ``run:`` YAML scalar of ``ci-main.yml``
is classified against the live workspace feature set produced by
``cargo metadata --no-deps --format-version=1 --offline``. A value is
considered **valid** only if one of the following holds:

1. Bare name (no ``/``) → declared as a feature by *some* workspace
   member, or by the package named after the leading ``-p`` /
   ``--package`` argument (if any) on the same logical command line.
2. Qualified ``pkg/feat`` → ``pkg`` is a workspace member AND ``feat``
   is a feature declared by ``pkg`` in that workspace member's
   ``[features]`` table.

Any other value is a **stale feature selection** and the test must
report it.

Notes:

* The metadata is run with ``--no-deps`` so non-workspace crates (e.g.
  ``self_update`` as a transitive git dependency, or the registry
  ``terraphim_automata`` crate) are NOT enumerated as workspace
  members. That is intentional: ``--features`` in a
  ``cargo build --workspace`` invocation unifies features across
  workspace members only.
* Inline shell ``#`` comments and standalone comment lines are
  skipped (matches the existing PR-only guard's parser).
* Line continuations (``\\\n``) are rejoined before tokenisation.
* Non-``run:`` YAML fields (e.g. ``description:``) are ignored.

These tests cover the RED phase of #3498. They MUST fail on the
current ``ci-main.yml`` baseline ``d1160711b756bb0c496ff21778e34c8efa71dfe5``
because that file references three invalid feature selections
(``self_update/signatures``, ``terraphim_automata/medical``, and
``code-search`` on the non-existent ``terraphim_grep`` workspace
member). See ``issue3498_classification_evidence`` below for the
evidence used to classify each value.
"""
from __future__ import annotations

import json
import re
import shlex
import subprocess
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = REPO_ROOT / ".github" / "workflows" / "ci-main.yml"


# ---------------------------------------------------------------------------
# Reference evidence (issue #3498 RED-phase baseline d1160711).
#
# At the exact base commit, `cargo metadata --no-deps --offline`
# enumerates these workspace members (excerpt):
#   linear_haystack, terraphim-linear-auth, terraphim_dsm,
#   terraphim_engine_events, terraphim_eval_check, terraphim_gitea_runner,
#   terraphim_github_runner, terraphim-firecracker, terraphim_llm_runner,
#   terraphim_rlm, terraphim_mcp_search, terraphim_lockfile,
#   terraphim_lsp, terraphim_lsp_core, terraphim_megahal,
#   terraphim_sooth, terraphim_megahal_wasm, terraphim_merge_coordinator,
#   terraphim_platform_runtime, terraphim_sessions, terraphim_spawner,
#   terraphim_update, terraphim_validation, terraphim_server,
#   terraphim_weather_report, terraphim_workspace, terraphim_ai_nodejs.
#
# Important: NO workspace member is named `self_update`, `terraphim_automata`,
# or `terraphim_grep`. The registry `terraphim_automata` and the git
# `self_update` are transitive dependencies; `terraphim_grep` is not
# shipped at all.
#
# Therefore the three values used in ci-main.yml line 273, 277, and 281
# are all invalid under the rules above:
#   * `self_update/signatures`         -> pkg `self_update` not in workspace
#   * `terraphim_automata/medical`     -> pkg `terraphim_automata` not in
#                                          workspace (only `terraphim_automata_py`
#                                          is, and it does not declare `medical`)
#   * `code-search` (on terraphim_grep) -> bare name; no workspace member
#                                          declares `code-search`
# ---------------------------------------------------------------------------


# ---------------------------------------------------------------------------
# YAML + shell helpers (mirrors the parser correctness semantics from the
# PR-only guard, scoped to ci-main.yml only).
# ---------------------------------------------------------------------------


RUN_KEY_RE = re.compile(r"^(\s*)-?\s*run\s*:\s*(.*?)\s*$")
BLOCK_HEADER_CHOMPED_RE = re.compile(r"^[>|][-+]?\s*$")


def parse_run_scalars(text: str) -> list[tuple[int, str]]:
    """Yield ``(line_number, shell_content)`` for every ``run:`` scalar.

    Handles BOTH YAML forms:

    * List-item form (``- run: ...`` or ``- run: |``), used in some
      workflow files; the dash is captured as ``prefix_dash`` and the
      leading indentation of the dash is the anchor for block scalar
      content depth.
    * Mapped form (``run: ...`` or ``run: |`` with no dash on the same
      line) — the run scalar lives as a key inside a mapping whose
      anchor is one indentation level shallower. For this form we
      treat the leading whitespace as ``dash_indent = len(prefix_dash)``
      (the regex's group(1) is empty here, so we use 0) and rely on
      the existing block-collection logic to stop at the next sibling
      key.

    In both forms a block scalar (``|``, ``|-``, ``|+``, ``>``, ``>-``,
    ``>+``) opens a content block whose indentation must be strictly
    greater than the anchor's indentation. The line number returned
    points at the FIRST content line (matching the PR-only guard's
    reporting semantics).
    """
    lines = text.splitlines()
    n = len(lines)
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
        block_chomp: str | None = None
        if BLOCK_HEADER_CHOMPED_RE.match(inline_value):
            chomp_match = re.match(r"^([>|])([-+]?)\s*$", inline_value)
            assert chomp_match is not None
            block_chomp = chomp_match.group(1) + chomp_match.group(2)
            block_indent = dash_indent + 2
            i += 1
            body_start = i
            content_lines: list[str] = []
            while i < n:
                cur = lines[i]
                if cur.strip() == "":
                    content_lines.append("")
                    i += 1
                    continue
                stripped_left = cur.lstrip()
                cur_indent = len(cur) - len(stripped_left)
                if cur_indent < block_indent:
                    break
                content_lines.append(cur[block_indent:])
                i += 1
            joined = _fold_block(content_lines) if (
                block_chomp and block_chomp.startswith(">")
            ) else _literal_block(content_lines)
            runs.append((body_start + 1, [joined]))
            continue
        i += 1
        runs.append((i, [inline_value]))
    return [(start, "\n".join(content).strip("\n")) for start, content in runs]


def _fold_block(content_lines: list[str]) -> str:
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
    while out and out[-1] == "":
        out.pop()
    return "\n".join(out)


def _literal_block(content_lines: list[str]) -> str:
    while content_lines and content_lines[-1] == "":
        content_lines.pop()
    return "\n".join(content_lines)


def _strip_shell_comments(line: str) -> str:
    out: list[str] = []
    in_single = False
    in_double = False
    for ch in line:
        if not in_single and not in_double and ch == "#":
            break
        if ch == "'" and not in_double:
            in_single = not in_single
        elif ch == '"' and not in_single:
            in_double = not in_double
        out.append(ch)
    return "".join(out).rstrip()


def _join_continuations(text: str) -> list[tuple[int, str]]:
    """Rejoin ``\\\n`` shell continuations into logical lines.

    Returns ``(physical_start_line, logical_line)`` tuples. The start
    line is the 0-based offset of the physical line where the logical
    line began.
    """
    out: list[tuple[int, str]] = []
    buf = ""
    buf_start = 0
    skip_ws = False
    for idx, phys in enumerate(text.split("\n")):
        line_text = phys.rstrip("\r")
        if skip_ws:
            line_text = line_text.lstrip()
            skip_ws = False
        if line_text.endswith("\\"):
            if buf == "":
                buf_start = idx
            buf += line_text[:-1]
            skip_ws = True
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


def _tokenise(line: str) -> list[str]:
    if not line.strip():
        return []
    try:
        return shlex.split(line, posix=True)
    except ValueError:
        return line.split()


def extract_features_with_offsets(
    logical_text: str,
) -> list[tuple[str, int]]:
    """Return ``(feature_name, start_line_zero_based)`` pairs.

    Walks every logical line, strips ``#`` comments, then tokenises. For
    each ``--features`` occurrence the next token (or the equals-form
    tail) is treated as the value list, with comma-separated items
    split. The start line is the physical line of the logical line
    where the token appeared.
    """
    results: list[tuple[str, int]] = []
    for start_line, logical_line in _join_continuations(logical_text):
        if not logical_line.strip():
            continue
        if logical_line.lstrip().startswith("#"):
            continue
        clean = _strip_shell_comments(logical_line)
        if not clean.strip():
            continue
        tokens = _tokenise(clean)
        for i, tok in enumerate(tokens):
            value: str | None = None
            if tok == "--features":
                if i + 1 < len(tokens):
                    value = tokens[i + 1]
                else:
                    continue
            elif tok.startswith("--features="):
                value = tok[len("--features="):]
            elif tok.startswith("--features,"):
                value = tok[len("--features,"):]
            if value is None:
                continue
            for item in value.split(","):
                item = item.strip()
                if item:
                    results.append((item, start_line))
    return results


# ---------------------------------------------------------------------------
# Workspace feature manifest.
# ---------------------------------------------------------------------------


def _cargo_metadata(repo: Path) -> dict:
    """Run ``cargo metadata --no-deps --format-version=1 --offline``.

    Raises if cargo is unavailable or metadata fails, so the test is
    skipped (not silently passed) on environments that cannot produce
    the manifest. The PR-only guard itself falls back to an empty
    manifest, but for THIS test we want concrete evidence of each
    classification so a hard dependency is correct.
    """
    proc = subprocess.run(
        [
            "cargo",
            "metadata",
            "--no-deps",
            "--format-version=1",
            "--offline",
        ],
        cwd=str(repo),
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        pytest.skip(
            f"cargo metadata failed (rc={proc.returncode}); "
            f"stderr={proc.stderr.strip()[:200]!r}"
        )
    return json.loads(proc.stdout)


def workspace_manifest(repo: Path) -> tuple[set[str], dict[str, set[str]]]:
    """Return ``(bare_features, qualified_features)`` for the workspace.

    ``bare_features`` is the union of all package feature names.
    ``qualified_features`` maps ``name -> set(features)`` for every
    workspace member (i.e. ``packages[*].id in workspace_members``).
    """
    data = _cargo_metadata(repo)
    workspace_ids = set(data.get("workspace_members", []))
    bare: set[str] = set()
    qualified: dict[str, set[str]] = {}
    for pkg in data.get("packages", []):
        if pkg.get("id") not in workspace_ids:
            continue
        name = pkg.get("name", "")
        feats = set(pkg.get("features", {}).keys())
        qualified[name] = feats
        bare |= feats
    return bare, qualified


# ---------------------------------------------------------------------------
# Validation.
# ---------------------------------------------------------------------------


def classify_feature(
    value: str,
    bare: set[str],
    qualified: dict[str, set[str]],
    targeted_pkg: str | None,
) -> tuple[str, str]:
    """Classify a single --features value.

    Returns ``(status, detail)`` where status is one of:
      * ``valid`` — value is recognised by the workspace manifest
      * ``stale_bare`` — bare name with no workspace feature
      * ``stale_qualified`` — ``pkg/feat`` where pkg is not a member
        or feat is not declared by that member

    ``detail`` is a human-readable string used in failure messages.
    """
    if "/" in value:
        pkg, _, feat = value.partition("/")
        if pkg not in qualified:
            return (
                "stale_qualified",
                f"package {pkg!r} is not a workspace member",
            )
        if feat not in qualified[pkg]:
            return (
                "stale_qualified",
                f"workspace member {pkg!r} does not declare feature {feat!r}; "
                f"declared: {sorted(qualified[pkg])!r}",
            )
        return ("valid", f"{pkg!r} declares {feat!r}")
    # Bare name: must be a declared feature on the targeted package (if any),
    # else on some workspace member.
    if value in bare:
        return ("valid", f"feature {value!r} declared by some workspace member")
    return (
        "stale_bare",
        f"bare feature {value!r} is not declared by any workspace member "
        f"(or by targeted package {targeted_pkg!r})",
    )


def scan_workflow(
    workflow_path: Path,
    repo_root: Path,
) -> list[dict[str, object]]:
    """Scan a workflow file for stale --features selections.

    Returns a list of dicts: ``{file, line, feature, status, detail,
    logical_line}``.
    """
    bare, qualified = workspace_manifest(repo_root)
    text = workflow_path.read_text(encoding="utf-8")
    findings: list[dict[str, object]] = []
    for start_line, shell_text in parse_run_scalars(text):
        if not shell_text.strip():
            continue
        # Targeted package extraction: only consider -p/--package immediately
        # preceding `cargo`. Anything else (e.g. --features arg on a later
        # token) is left to the bare lookup against the workspace set.
        targeted_pkg: str | None = None
        for phys_idx, logical_line in _join_continuations(shell_text):
            if not logical_line.strip() or logical_line.lstrip().startswith("#"):
                continue
            clean = _strip_shell_comments(logical_line)
            if not clean.strip():
                continue
            tokens = _tokenise(clean)
            # Heuristic: capture the most recent -p <NAME> before any cargo
            # invocation. The workflow uses a single rch-wrapped cargo
            # invocation per logical line.
            for i, tok in enumerate(tokens):
                if tok in {"-p", "--package"} and i + 1 < len(tokens):
                    targeted_pkg = tokens[i + 1]
            for feat, start_offset in extract_features_with_offsets(
                clean
            ):
                status, detail = classify_feature(
                    feat, bare, qualified, targeted_pkg
                )
                findings.append(
                    {
                        "file": str(
                            workflow_path.relative_to(repo_root)
                        ),
                        "line": start_line + start_offset + 1,
                        "feature": feat,
                        "status": status,
                        "detail": detail,
                        "logical_line": logical_line.strip(),
                    }
                )
    return findings


# ---------------------------------------------------------------------------
# Tests
# ---------------------------------------------------------------------------


def test_workflow_file_exists() -> None:
    """Sanity: ci-main.yml must be present at the conventional path."""
    assert WORKFLOW.is_file(), f"missing workflow: {WORKFLOW}"


def test_real_ci_main_workflow_has_no_stale_features() -> None:
    """RED test for #3498.

    Scans the LIVE ``.github/workflows/ci-main.yml`` against the workspace
    feature manifest produced by ``cargo metadata``. On the baseline
    commit ``d1160711b756bb0c496ff21778e34c8efa71dfe5`` this must FAIL
    with at least the three known stale selections:

      * ``self_update/signatures`` (line ~273)
      * ``terraphim_automata/medical`` (line ~273)
      * ``code-search`` on a non-existent ``terraphim_grep`` member
        (lines ~277 and ~281)

    This is the canonical RED state; the GREEN phase will update
    ci-main.yml to drop the invalid selections.
    """
    findings = scan_workflow(WORKFLOW, REPO_ROOT)
    stale = [
        f for f in findings if f["status"] != "valid"
    ]
    if not stale:
        pytest.fail(
            "expected stale feature selections on baseline ci-main.yml "
            "(see #3498), but the scanner reported none. If the workflow "
            "has been remediated, capture the evidence and update this "
            "test to match the new baseline."
        )

    # Build a digest so the failure message is concrete and useful.
    lines = [
        f"  - {f['file']}:{f['line']}: status={f['status']} "
        f"feature={f['feature']!r}  ({f['detail']})"
        for f in stale
    ]
    digest = "\n".join(lines)
    pytest.fail(
        "stale feature selections detected in ci-main.yml (#3498 RED):\n"
        f"{digest}\n"
        "Each invalid selection must be removed before the workflow can "
        "run cleanly with `cargo metadata --no-deps --offline`."
    )


def test_classification_evidence_self_update_signatures() -> None:
    """Evidence: at the exact base, ``self_update/signatures`` is stale.

    ``self_update`` is a transitive git dependency
    (``github.com/AlexMikhalev/self_update.git``), not a workspace
    member. A ``--features self_update/signatures`` value therefore
    names a package that is not a workspace member; under the
    rules of this guard it is invalid.
    """
    bare, qualified = workspace_manifest(REPO_ROOT)
    assert "self_update" not in qualified, (
        f"`self_update` should not be a workspace member at the "
        f"baseline; got members={sorted(qualified)!r}"
    )
    # The known workspace member closest in name is `terraphim_update`,
    # which itself only depends on the git `self_update`. Confirm
    # the prefix distinguishes the two.
    assert "terraphim_update" in qualified
    assert "self_update" not in qualified

    status, _detail = classify_feature(
        "self_update/signatures", bare, {"terraphim_update": qualified["terraphim_update"]}, None
    )
    assert status == "stale_qualified"


def test_classification_evidence_terraphim_automata_medical() -> None:
    """Evidence: at the exact base, ``terraphim_automata/medical`` is stale.

    ``terraphim_automata`` is a registry dependency (sourced from the
    ``terraphim`` registry), not a workspace member. The only
    same-prefix workspace member is ``terraphim_automata_py``, which
    declares only ``default``, ``remote-loading``, and ``tokio-runtime``
    (no ``medical``).
    """
    bare, qualified = workspace_manifest(REPO_ROOT)
    assert "terraphim_automata" not in qualified, (
        f"`terraphim_automata` should not be a workspace member at "
        f"the baseline; got members={sorted(qualified)!r}"
    )
    # The closest same-prefix member is `terraphim_automata_py`; it
    # does NOT declare `medical`.
    if "terraphim_automata_py" in qualified:
        assert "medical" not in qualified["terraphim_automata_py"], (
            f"`terraphim_automata_py` must not declare `medical` at the "
            f"baseline; got {sorted(qualified['terraphim_automata_py'])!r}"
        )

    status, _detail = classify_feature(
        "terraphim_automata/medical",
        bare,
        {"terraphim_automata_py": qualified.get("terraphim_automata_py", set())},
        None,
    )
    assert status == "stale_qualified"


def test_classification_evidence_terraphim_grep_code_search() -> None:
    """Evidence: at the exact base, ``code-search`` on ``terraphim_grep``
    is stale.

    ``terraphim_grep`` is NOT a workspace member and is NOT shipped as
    a path or git dependency in this repo (``Cargo.toml`` has no
    ``terraphim_grep`` entry, no ``[patch.crates-io]`` entry, and
    ``Cargo.lock`` carries no such crate). The bare feature
    ``code-search`` is therefore both an undeclared member AND a
    non-existent feature on any member.
    """
    bare, qualified = workspace_manifest(REPO_ROOT)
    assert "terraphim_grep" not in qualified, (
        f"`terraphim_grep` should not be a workspace member at the "
        f"baseline; got members={sorted(qualified)!r}"
    )
    assert "code-search" not in bare, (
        f"no workspace member declares `code-search` at the baseline; "
        f"got features={sorted(bare)!r}"
    )

    status, _detail = classify_feature(
        "code-search", bare, qualified, "terraphim_grep"
    )
    assert status == "stale_bare"


# ---------------------------------------------------------------------------
# Fixture-based parser tests (mirror the defect-class coverage in the
# PR-only guard). These pin the parser semantics in isolation from the
# live workflow so future regressions in the scanner are caught with a
# precise diff.
# ---------------------------------------------------------------------------


def _write(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content)


def test_bare_stale_feature_in_fixture_is_detected(tmp_path: Path) -> None:
    """A bare feature name not declared by any workspace member is stale."""
    # Use a tiny synthetic manifest (so we don't need `cargo metadata`).
    # We monkeypatch workspace_manifest by writing a fake manifest under
    # `tmp_path/.cargo/...` -- but easier: build the validation call
    # directly against known sets.
    bare = {"zeta"}
    qualified = {"alpha": {"zeta"}}
    status, _ = classify_feature("code-search", bare, qualified, None)
    assert status == "stale_bare"


def test_qualified_stale_feature_in_fixture_is_detected(tmp_path: Path) -> None:
    """A ``pkg/feat`` qualifier whose pkg is not a member is stale."""
    bare = {"zeta"}
    qualified = {"alpha": {"zeta"}}
    status, _ = classify_feature(
        "self_update/signatures", bare, qualified, None
    )
    assert status == "stale_qualified"


def test_valid_qualified_feature_in_fixture_passes(tmp_path: Path) -> None:
    """A ``pkg/feat`` qualifier where pkg IS a member AND feat IS
    declared is valid.
    """
    bare = {"zeta"}
    qualified = {"alpha": {"zeta", "omega"}}
    status, _ = classify_feature("alpha/omega", bare, qualified, None)
    assert status == "valid"


def test_valid_bare_feature_in_fixture_passes(tmp_path: Path) -> None:
    """A bare name declared by some workspace member is valid."""
    bare = {"zeta", "omega"}
    qualified = {"alpha": {"zeta"}, "beta": {"omega"}}
    status, _ = classify_feature("omega", bare, qualified, None)
    assert status == "valid"


def test_extractor_handles_quoted_comma_list() -> None:
    """`--features "a,b"` is split into two items."""
    out = extract_features_with_offsets(
        'cargo nextest --features "self_update/signatures,terraphim_automata/medical"'
    )
    feats = [name for name, _ in out]
    assert feats == ["self_update/signatures", "terraphim_automata/medical"]


def test_extractor_handles_space_form() -> None:
    """`--features NAME` (space-separated) is captured."""
    out = extract_features_with_offsets("cargo check --features code-search")
    assert [name for name, _ in out] == ["code-search"]


def test_extractor_skips_shell_comments() -> None:
    """`# ...` comment text after a real value is dropped."""
    out = extract_features_with_offsets(
        "cargo check --features zeta # historical --features zlob"
    )
    assert [name for name, _ in out] == ["zeta"]


def test_extractor_joins_line_continuations() -> None:
    """A `\\\n` continuation is rejoined so feature names split across
    two physical lines are still reported intact.
    """
    out = extract_features_with_offsets(
        "cargo check --features zlo\\\nb"
    )
    feats = [name for name, _ in out]
    assert feats == ["zlob"]


def test_extractor_skips_full_line_comments() -> None:
    """A standalone `# --features zlob` line is not parsed."""
    out = extract_features_with_offsets("# --features zlob\ncargo check")
    assert [name for name, _ in out] == []