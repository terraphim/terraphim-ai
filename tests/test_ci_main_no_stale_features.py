#!/usr/bin/env python3
"""Tests for stale feature selections in ``.github/workflows/ci-main.yml``.

Scope: validates the MAIN-branch workflow ``.github/workflows/ci-main.yml``
only. This is deliberately separate from
``tests/test_ci_guard_no_stale_features.py``, which scopes the existing
PR-only guard to ``ci-pr.yml``. The two test modules do not share state
and do not weaken or broaden each other's coverage.

Each ``--features`` value found in a ``run:`` YAML scalar of ``ci-main.yml``
is classified against the dependency-graph feature manifest produced by
``cargo metadata --format-version=1 --offline`` (the full graph, not
``--no-deps``, so transitive registry/git dependencies that carry
``[features]`` are visible). A value is classified as follows:

* ``value = pkg/feat`` (qualified)
    * ``pkg`` is a workspace member AND ``feat`` ∈ ``pkg`` features
      → ``valid_workspace_feature``.
    * ``pkg`` is in the dep graph (not a workspace member) AND
      ``feat`` ∈ ``pkg`` features
      → ``valid_dep_feature`` (covers ``self_update/signatures``,
      ``terraphim_automata/medical``).
    * Otherwise → ``stale_qualified``.
* ``value = feat`` (bare)
    * ``feat`` declared by some workspace member
      → ``valid_workspace_feature``.
    * Otherwise → ``stale_bare``.

A hard gate overrides the bare rules: when a logical command line uses
``-p <pkg>`` (or ``--package <pkg>``) where ``pkg`` is not a workspace
member, the step's ``--features`` is always ``stale_bare`` (cargo refuses
``--features`` for non-workspace packages). This is the case for the two
``-p terraphim_grep`` steps in ci-main.yml.

Notes:

* Line attribution uses PyYAML's ``compose()`` walker: for a block
  scalar ``run: |`` the ``--features`` token's 1-based file line is
  the line of the physical content where it appears (matching
  editors that highlight the run-block content).
* Inline shell ``#`` comments are stripped before tokenisation;
  standalone comment lines are skipped.
* The cargo metadata call is cached per test session.
"""
from __future__ import annotations

import json
import shlex
import subprocess
from pathlib import Path
from typing import Iterable

import pytest
import yaml

REPO_ROOT = Path(__file__).resolve().parents[1]
WORKFLOW = REPO_ROOT / ".github" / "workflows" / "ci-main.yml"


# ---------------------------------------------------------------------------
# Workspace + dependency-graph manifest.
# ---------------------------------------------------------------------------


def _cargo_metadata(repo: Path) -> dict:
    """Run ``cargo metadata --format-version=1 --offline`` (full graph).

    Uses the full dep graph (NOT ``--no-deps``) so transitive
    dependencies like ``self_update`` and ``terraphim_automata`` are
    visible with their ``[features]`` tables.

    Fail-closed contract: a non-zero return code or invalid JSON from
    ``cargo metadata`` MUST propagate as a hard test failure
    (``pytest.fail``), never as ``pytest.skip``. The default guard's
    purpose is to *catch* stale feature selections; silently skipping
    would let the guard disappear while the suite still reports
    success. Callers should treat any non-empty return value as an
    authoritative dependency-graph manifest — if cargo cannot produce
    one, the test must fail loudly with the return code and a bounded
    stderr diagnostic so the failure mode is actionable.
    """
    proc = subprocess.run(
        ["cargo", "metadata", "--format-version=1", "--offline"],
        cwd=str(repo),
        capture_output=True,
        text=True,
        check=False,
    )
    if proc.returncode != 0:
        stderr = proc.stderr.strip()
        # Bound the diagnostic so a noisy cargo error does not bury the
        # assertion in unrelated output. 512 chars is enough to surface
        # the first error line plus immediate context.
        bounded_stderr = stderr[:512] + ("...[truncated]" if len(stderr) > 512 else "")
        pytest.fail(
            "cargo metadata failed (rc="
            f"{proc.returncode}); cannot build dependency-graph manifest "
            "for the default no-stale-features guard. stderr="
            f"{bounded_stderr!r}"
        )
    try:
        return json.loads(proc.stdout)
    except json.JSONDecodeError as exc:
        bounded_stdout = proc.stdout[:512] + (
            "...[truncated]" if len(proc.stdout) > 512 else ""
        )
        pytest.fail(
            "cargo metadata produced non-JSON output (rc="
            f"{proc.returncode}); cannot build dependency-graph "
            f"manifest for the default no-stale-features guard: {exc}. "
            f"stdout={bounded_stdout!r}"
        )


def test_cargo_metadata_fails_closed_when_subprocess_returns_nonzero(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The helper must hard-fail, not skip, when ``subprocess.run`` errors.

    This is the regression guard for the #3498 independent-review
    blocking finding: the previous implementation called
    ``pytest.skip`` on a non-zero return code, which let the
    no-stale-features guard disappear without surfacing as a test
    failure. The helper is called by the module-scoped ``manifest``
    fixture that backs every guard test; if it skip()s instead of
    failing, pytest exits 0 even though the guard was never
    exercised.

    We monkey-patch ``subprocess.run`` (the name as bound in this
    module's namespace at import time) to return a non-zero
    ``CompletedProcess`` and assert that the helper raises a hard
    ``Failed`` outcome — never a ``Skipped`` outcome — with a
    diagnostic that carries the return code plus a bounded stderr
    snippet.

    Why this distinguishes skip from fail: ``pytest.skip`` raises
    ``_pytest.outcomes.Skipped`` and ``pytest.fail`` raises
    ``_pytest.outcomes.Failed``; these are sibling classes under
    ``OutcomeException`` and never one another's subclasses. We
    catch both, then assert the type. Under the OLD helper this
    test would itself be reported as ``SKIPPED`` (the skip bubbles
    through ``pytest.raises`` when its expected type doesn't
    match); under the NEW helper it is reported as ``PASSED``.
    Either way a reviewer can read the reported outcome in CI and
    know the contract holds.
    """
    sentinel_stderr = (
        "error: failed to load manifest for workspace member `crates/foo`\n"
        "  Caused by:\n    feature `nope` is not declared\n"
    )

    class _FakeProc:
        returncode = 101
        stdout = ""
        stderr = sentinel_stderr

    def _fake_run(*args: object, **kwargs: object) -> _FakeProc:
        return _FakeProc()

    monkeypatch.setattr(
        "tests.test_ci_main_no_stale_features.subprocess.run", _fake_run
    )

    try:
        _cargo_metadata(REPO_ROOT)
    except BaseException as exc:
        raised = exc
    else:
        pytest.fail(
            "guard helper returned normally on cargo metadata error; "
            "must hard-fail, not no-op"
        )
        raised = None  # unreachable; appeases type checkers

    # Hard failure path — distinct from any skip outcome. ``pytest.fail``
    # raises ``_pytest.outcomes.Failed``; ``pytest.skip`` raises
    # ``_pytest.outcomes.Skipped``. They share ``OutcomeException`` as
    # a common ancestor but each is a distinct leaf class.
    assert isinstance(raised, pytest.fail.Exception), (
        f"guard helper must hard-fail (raised a real Failed outcome); "
        f"got {type(raised).__name__}: {raised!r}. A Skipped outcome here "
        f"would let the no-stale-features guard disappear from the suite "
        f"while pytest still exits 0."
    )
    assert not isinstance(raised, pytest.skip.Exception), (
        "guard helper must NEVER raise Skipped; that is the regression "
        "this test guards against (#3498 independent-review blocking "
        "finding)"
    )
    msg = str(raised)
    # Return code must appear verbatim so CI log triage is unambiguous.
    assert "rc=101" in msg, msg
    # Bounded stderr diagnostic must carry the cargo error. The
    # diagnostic embeds the stderr via its repr, so multi-line strings
    # surface as escaped ``\\n`` in the message text; we therefore
    # check for the leading and trailing non-blank lines rather than a
    # full substring match.
    for sentinel_line in (
        "error: failed to load manifest for workspace member `crates/foo`",
        "feature `nope` is not declared",
    ):
        assert sentinel_line in msg, (sentinel_line, msg)
    # The diagnostic must reference the guard contract so a reader
    # understands why the test failed rather than why a feature was
    # considered stale.
    assert "no-stale-features guard" in msg, msg


def test_cargo_metadata_fails_closed_when_subprocess_missing(
    monkeypatch: pytest.MonkeyPatch,
) -> None:
    """The helper must hard-fail (not skip) when ``subprocess.run`` raises.

    Covers the failure mode where ``cargo`` itself is missing from
    ``PATH`` (e.g. fresh CI runner with no Rust toolchain installed):
    ``subprocess.run`` raises ``FileNotFoundError`` rather than
    returning a non-zero ``CompletedProcess``. Either way the guard
    must fail closed.
    """
    def _fake_run(*args: object, **kwargs: object) -> object:
        raise FileNotFoundError(2, "No such file or directory", "cargo")

    monkeypatch.setattr(
        "tests.test_ci_main_no_stale_features.subprocess.run", _fake_run
    )

    # ``FileNotFoundError`` propagates as a real Python error → hard
    # failure (pytest reports ERROR, not SKIP). This is the secondary
    # assertion: any exception raised inside the helper counts as a
    # hard failure, never a silent skip.
    with pytest.raises(FileNotFoundError):
        _cargo_metadata(REPO_ROOT)


@pytest.fixture(scope="module")
def manifest() -> tuple[set[str], set[str], dict[str, set[str]]]:
    """Return ``(workspace_members, bare_features, package_features)``.

    ``package_features`` includes every package in the dep graph
    (workspace members and transitive dependencies) that declares a
    non-empty ``[features]`` table. ``bare_features`` is the union of
    workspace members' feature names.
    """
    data = _cargo_metadata(REPO_ROOT)
    workspace_ids = set(data.get("workspace_members", []))
    workspace_members: set[str] = set()
    bare_features: set[str] = set()
    package_features: dict[str, set[str]] = {}
    for pkg in data.get("packages", []):
        name = pkg.get("name", "")
        feats = set((pkg.get("features") or {}).keys())
        if pkg.get("id") in workspace_ids:
            workspace_members.add(name)
            bare_features |= feats
        if feats:
            package_features[name] = feats
    return workspace_members, bare_features, package_features


# ---------------------------------------------------------------------------
# Classification.
# ---------------------------------------------------------------------------


def classify_feature(
    value: str,
    workspace_members: set[str],
    bare_features: set[str],
    package_features: dict[str, set[str]],
    targeted_pkg: str | None,
) -> tuple[str, str]:
    """Classify one ``--features`` value.

    Returns ``(status, detail)``. ``status`` is one of
    ``valid_workspace_feature``, ``valid_dep_feature``, ``stale_qualified``,
    ``stale_bare``.

    The ``-p <pkg>`` non-workspace gate is enforced here: if the
    command line uses ``-p <pkg>`` for a non-workspace package, the
    value is ``stale_bare`` regardless of the feature's name.
    """
    # Hard gate: -p <non-workspace-pkg> + --features is always stale_bare.
    if targeted_pkg is not None and targeted_pkg not in workspace_members:
        return (
            "stale_bare",
            f"targeted package {targeted_pkg!r} is not a workspace member; "
            f"cargo refuses --features for packages outside the workspace",
        )

    if "/" in value:
        pkg, _, feat = value.partition("/")
        feats = package_features.get(pkg)
        if not feats:
            return (
                "stale_qualified",
                f"package {pkg!r} is not in the dep graph "
                f"(workspace_members={pkg in workspace_members})",
            )
        if feat not in feats:
            return (
                "stale_qualified",
                f"package {pkg!r} does not declare feature {feat!r}; "
                f"declared: {sorted(feats)!r}",
            )
        if pkg in workspace_members:
            return (
                "valid_workspace_feature",
                f"workspace member {pkg!r} declares {feat!r}",
            )
        return (
            "valid_dep_feature",
            f"dependency {pkg!r} declares {feat!r}",
        )

    # Bare feature: must be declared by some workspace member.
    if value in bare_features:
        return (
            "valid_workspace_feature",
            f"feature {value!r} declared by some workspace member",
        )
    return (
        "stale_bare",
        f"bare feature {value!r} is not declared by any workspace member",
    )


# ---------------------------------------------------------------------------
# ci-main.yml scan: PyYAML walker → exact file lines for each --features.
# ---------------------------------------------------------------------------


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


def _shell_tokens(line: str) -> list[str]:
    clean = _strip_shell_comments(line)
    if not clean.strip():
        return []
    try:
        return shlex.split(clean, posix=True)
    except ValueError:
        return clean.split()


def _iter_run_scalars(workflow_path: Path) -> Iterable[tuple[int, list[str]]]:
    """Yield ``(first_content_line_1based, content_lines)`` for each ``run:``.

    Uses PyYAML's ``compose()`` so block-scalar indentation is handled
    by the YAML parser. PyYAML's ``start_mark.line`` is 0-based and
    for a ``|`` block scalar points at the ``run: |`` header line; the
    block's first content line is therefore at
    ``start_mark.line + 1`` (0-based) = ``start_mark.line + 2``
    (1-based). The yielded ``first_content_line_1based`` value is the
    1-based file line of the first content line of the block scalar.
    For an inline scalar it is the 1-based line of the value itself.
    """
    text = workflow_path.read_text(encoding="utf-8")
    lines = text.splitlines()
    Mapping = yaml.MappingNode
    Scalar = yaml.ScalarNode
    Sequence = yaml.SequenceNode
    for doc in yaml.compose_all(text):
        if not isinstance(doc, Mapping):
            continue
        # The top-level MappingNode stores key/value pairs as a list
        # of tuples; normalise to a dict keyed by the key node's value.
        doc_map = {k.value: v for k, v in doc.value}
        jobs = doc_map.get("jobs")
        if not isinstance(jobs, Mapping):
            continue
        for _job_name, job in jobs.value:
            if not isinstance(job, Mapping):
                continue
            job_map = {k.value: v for k, v in job.value}
            steps = job_map.get("steps")
            if not isinstance(steps, Sequence):
                continue
            for step in steps.value:
                if not isinstance(step, Mapping):
                    continue
                step_map = {k.value: v for k, v in step.value}
                run = step_map.get("run")
                if run is None:
                    continue
                if isinstance(run, Scalar):
                    # Block scalar (style='|' or '>') comes back as a
                    # ScalarNode whose value is a multi-line str; an
                    # inline scalar has no style. The first content
                    # line sits at start_mark.line + 1 (0-based) for
                    # block scalars — i.e. start_mark.line + 2 (1-based).
                    # For an inline scalar, the value itself is on
                    # start_mark.line (0-based) = start_mark.line + 1
                    # (1-based).
                    style = getattr(run, "style", None)
                    if style in ("|", ">"):
                        first_line = run.start_mark.line + 2
                        content_lines = run.value.splitlines()
                    else:
                        first_line = run.start_mark.line + 1
                        content_lines = [run.value]
                    yield first_line, content_lines
                elif isinstance(run, Sequence):
                    first_line = run.start_mark.line + 1
                    yield first_line, [
                        str(item.value) if hasattr(item, "value") else str(item)
                        for item in run.value
                    ]


def scan_workflow(
    workflow_path: Path,
    ws_members: set[str],
    bare: set[str],
    pkg_feats: dict[str, set[str]],
) -> list[dict[str, object]]:
    """Scan ``ci-main.yml`` and classify every ``--features`` value."""
    findings: list[dict[str, object]] = []
    for first_line, content_lines in _iter_run_scalars(workflow_path):
        targeted_pkg: str | None = None
        for offset, line in enumerate(content_lines):
            tokens = _shell_tokens(line)
            for i, tok in enumerate(tokens):
                if tok in {"-p", "--package"} and i + 1 < len(tokens):
                    targeted_pkg = tokens[i + 1]
            for i, tok in enumerate(tokens):
                value: str | None = None
                if tok == "--features" and i + 1 < len(tokens):
                    value = tokens[i + 1]
                elif tok.startswith("--features="):
                    value = tok[len("--features="):]
                if value is None:
                    continue
                for item in value.split(","):
                    item = item.strip()
                    if not item:
                        continue
                    status, detail = classify_feature(
                        item, ws_members, bare, pkg_feats, targeted_pkg
                    )
                    findings.append(
                        {
                            "file": str(workflow_path.relative_to(REPO_ROOT)),
                            "line": first_line + offset,
                            "feature": item,
                            "status": status,
                            "detail": detail,
                        }
                    )
    return findings


# ---------------------------------------------------------------------------
# Tests.
# ---------------------------------------------------------------------------


def test_workflow_file_exists() -> None:
    assert WORKFLOW.is_file(), f"missing workflow: {WORKFLOW}"


def test_real_ci_main_workflow_has_no_stale_features(
    manifest: tuple[set[str], set[str], dict[str, set[str]]],
) -> None:
    """GREEN assertion for #3498.

    After removing the two ``-p terraphim_grep --features code-search``
    steps from ci-main.yml, the scanner must report zero stale feature
    selections. The qualified ``self_update/signatures`` and
    ``terraphim_automata/medical`` remain valid dep features — cargo
    resolves them offline (exit 0) and the respective packages declare
    those features in their manifests.
    """
    ws_members, bare, pkg_feats = manifest
    findings = scan_workflow(WORKFLOW, ws_members, bare, pkg_feats)
    stale = [f for f in findings if f["status"].startswith("stale_")]
    if stale:
        lines = [
            f"  - {f['file']}:{f['line']}: status={f['status']} "
            f"feature={f['feature']!r}  ({f['detail']})"
            for f in stale
        ]
        digest = "\n".join(lines)
        pytest.fail(
            "stale feature selections detected in ci-main.yml (#3498 GREEN):\n"
            f"{digest}\n"
        )


def test_qualified_dep_feature_self_update_signatures_is_valid(
    manifest: tuple[set[str], set[str], dict[str, set[str]]],
) -> None:
    """``self_update/signatures`` is a valid dep feature.

    ``self_update`` is a transitive git dependency (not a workspace
    member) but it declares ``signatures`` in its ``[features]`` table,
    and ``cargo metadata --features self_update/signatures`` resolves
    offline. Under the rule for qualified dep features this is valid.
    """
    ws_members, bare, pkg_feats = manifest
    assert "self_update" not in ws_members
    assert "signatures" in pkg_feats.get("self_update", set())
    status, detail = classify_feature(
        "self_update/signatures", ws_members, bare, pkg_feats, None
    )
    assert status == "valid_dep_feature", detail


def test_qualified_dep_feature_terraphim_automata_medical_is_valid(
    manifest: tuple[set[str], set[str], dict[str, set[str]]],
) -> None:
    """``terraphim_automata/medical`` is a valid dep feature.

    ``terraphim_automata`` is a registry dependency (not a workspace
    member) but it declares ``medical`` in its ``[features]`` table,
    and ``cargo metadata --features terraphim_automata/medical``
    resolves offline.
    """
    ws_members, bare, pkg_feats = manifest
    assert "terraphim_automata" not in ws_members
    assert "medical" in pkg_feats.get("terraphim_automata", set())
    status, detail = classify_feature(
        "terraphim_automata/medical", ws_members, bare, pkg_feats, None
    )
    assert status == "valid_dep_feature", detail


def test_qualified_dep_feature_wrong_feat_is_stale(
    manifest: tuple[set[str], set[str], dict[str, set[str]]],
) -> None:
    """A dep pkg that does not declare the named feature is stale."""
    ws_members, bare, pkg_feats = manifest
    assert "self_update" in pkg_feats
    feats = pkg_feats["self_update"]
    assert "signatures" in feats
    wrong = "definitely-not-a-feature-xyz"
    assert wrong not in feats
    status, detail = classify_feature(
        f"self_update/{wrong}", ws_members, bare, pkg_feats, None
    )
    assert status == "stale_qualified", detail


def test_qualified_workspace_feature_is_valid(
    manifest: tuple[set[str], set[str], dict[str, set[str]]],
) -> None:
    """A ``pkg/feat`` where pkg is a workspace member and pkg declares
    feat → ``valid_workspace_feature``."""
    ws_members, bare, pkg_feats = manifest
    # Pick the first workspace member that declares any feature.
    for pkg in sorted(ws_members):
        feats = pkg_feats.get(pkg, set())
        if not feats:
            continue
        feat = sorted(feats)[0]
        status, detail = classify_feature(
            f"{pkg}/{feat}", ws_members, bare, pkg_feats, None
        )
        assert status == "valid_workspace_feature", (pkg, feat, detail)
        return
    pytest.skip("no workspace member with features to assert against")


def test_bare_feature_in_workspace_is_valid(
    manifest: tuple[set[str], set[str], dict[str, set[str]]],
) -> None:
    """A bare feature declared by some workspace member is valid."""
    ws_members, bare, pkg_feats = manifest
    assert bare, "expected at least one bare workspace feature"
    feat = sorted(bare)[0]
    status, detail = classify_feature(
        feat, ws_members, bare, pkg_feats, None
    )
    assert status == "valid_workspace_feature", detail


def test_bare_feature_unknown_is_stale(
    manifest: tuple[set[str], set[str], dict[str, set[str]]],
) -> None:
    """A bare feature declared by no workspace member is stale_bare."""
    ws_members, bare, pkg_feats = manifest
    sentinel = "definitely-not-a-feature-xyz"
    assert sentinel not in bare
    status, detail = classify_feature(
        sentinel, ws_members, bare, pkg_feats, None
    )
    assert status == "stale_bare", detail


def test_dash_p_non_workspace_pkg_with_features_is_stale(
    manifest: tuple[set[str], set[str], dict[str, set[str]]],
) -> None:
    """``-p <non-workspace-pkg>`` with ``--features`` is stale_bare.

    Reproduces the terraphim_grep case: even when the bare feature name
    might otherwise look plausible, the hard gate fires because cargo
    refuses ``--features`` for packages outside the workspace.
    """
    ws_members, bare, pkg_feats = manifest
    assert "terraphim_grep" not in ws_members
    status, detail = classify_feature(
        "code-search", ws_members, bare, pkg_feats, "terraphim_grep"
    )
    assert status == "stale_bare", detail


def test_classify_against_real_workflow_lines(
    manifest: tuple[set[str], set[str], dict[str, set[str]]],
) -> None:
    """End-to-end: the scanner's line attribution matches the workflow.

    The workspace step with ``self_update/signatures,terraphim_automata/
    medical`` lives at line 273 of ci-main.yml. The two former
    ``-p terraphim_grep`` steps (lines 277 and 281 in the #3498
    baseline) have been removed, so the scanner must no longer report
    those (line, feature) pairs. This test pins the surviving line
    attribution so future workflow edits surface as a precise diff.
    """
    ws_members, bare, pkg_feats = manifest
    findings = scan_workflow(WORKFLOW, ws_members, bare, pkg_feats)
    by_line = {(f["line"], f["feature"]): f["status"] for f in findings}
    assert by_line.get((273, "self_update/signatures")) == "valid_dep_feature"
    assert by_line.get((273, "terraphim_automata/medical")) == "valid_dep_feature"
    # The two stale --features code-search steps were removed for #3498.
    assert (277, "code-search") not in by_line
    assert (281, "code-search") not in by_line


# ---------------------------------------------------------------------------
# Extractor unit tests (parity with the PR-only guard's parser tests).
# ---------------------------------------------------------------------------


def test_extractor_handles_quoted_comma_list() -> None:
    text = 'cargo nextest --features "self_update/signatures,terraphim_automata/medical"'
    found = {(s, l) for s, l, _ in _extract_with_lines(text)}
    assert ("self_update/signatures", 0) in found
    assert ("terraphim_automata/medical", 0) in found


def test_extractor_handles_space_form() -> None:
    found = {(s, l) for s, l, _ in _extract_with_lines("cargo check --features code-search")}
    assert ("code-search", 0) in {f[0:2] for f in found} or ("code-search", 0) in found


def test_extractor_skips_shell_comments() -> None:
    text = "cargo check --features zeta # historical --features zlob"
    items = [s for s, _l, _pkg in _extract_with_lines(text)]
    assert items == ["zeta"]


def test_extractor_skips_full_line_comments() -> None:
    items = [s for s, _l, _pkg in _extract_with_lines("# --features zlob\ncargo check")]
    assert items == []


# ---------------------------------------------------------------------------
# Internal helper used by extractor tests.
# ---------------------------------------------------------------------------


def _extract_with_lines(
    shell_text: str,
) -> list[tuple[str, int, str | None]]:
    """Mirror the scanner's per-line tokenisation for unit testing."""
    out: list[tuple[str, int, str | None]] = []
    targeted_pkg: str | None = None
    for offset, line in enumerate(shell_text.splitlines()):
        tokens = _shell_tokens(line)
        for i, tok in enumerate(tokens):
            if tok in {"-p", "--package"} and i + 1 < len(tokens):
                targeted_pkg = tokens[i + 1]
            value: str | None = None
            if tok == "--features" and i + 1 < len(tokens):
                value = tokens[i + 1]
            elif tok.startswith("--features="):
                value = tok[len("--features="):]
            if value is None:
                continue
            for item in value.split(","):
                item = item.strip()
                if item:
                    out.append((item, offset, targeted_pkg))
    return out
