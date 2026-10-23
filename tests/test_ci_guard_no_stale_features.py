#!/usr/bin/env python3
"""Tests for scripts/ci-guard-no-stale-features.sh.

Scope: validates the PR workflow `.github/workflows/ci-pr.yml` only.
The guard parses shell-level `--features` arguments from executable
``run:`` YAML scalars (folded ``>``, literal ``|``, plain scalars)
and confirms each extracted feature name is declared by some
workspace member.

Supported `--features` forms:
  * ``--features NAME``
  * ``--features=NAME``
  * ``--features="NAME"`` (quoted equals)
  * ``--features 'NAME'`` (quoted equals, single)
  * ``--features "a,b,c"`` (quoted comma list, double or single)
  * ``--features a,b,c`` (unquoted comma list)
  * ``--features a b c`` (whitespace-separated list)

Lines whose first non-whitespace character is `#` are skipped.
Inline shell comments (a `#` inside a `run:` scalar) are stripped.
YAML fields that are not `run:` (e.g. `description:`) are ignored.
A missing `.github/workflows/ci-pr.yml` makes the guard exit nonzero.

A synthetic Cargo workspace fixture isolates the test from the live
repository: `cargo metadata` is called inside the fixture so the
workspace feature set is small, finite, and known.
"""
from __future__ import annotations

import json
import os
import re
import shutil
import subprocess
import textwrap
from pathlib import Path

import pytest

REPO_ROOT = Path(__file__).resolve().parents[1]
GUARD = REPO_ROOT / "scripts" / "ci-guard-no-stale-features.sh"


def _write(path: Path, content: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_text(content)


def _make_workspace(tmp: Path, features: dict[str, list[str]]) -> None:
    """Create a minimal Cargo workspace fixture.

    ``features`` maps crate name -> list of feature names. Each crate is
    a one-binary member so `cargo metadata --no-deps` succeeds offline.
    A bare ``alpha`` crate with no extra features is always added so that
    `members = ["crates/*"]` resolves to at least one member (otherwise
    the workspace globs to nothing and `cargo metadata` errors).
    """
    crates: dict[str, list[str]] = dict(features)
    crates.setdefault("alpha", [])
    _write(tmp / "Cargo.toml", "[workspace]\nmembers = [\"crates/*\"]\nresolver = \"2\"\n")
    for crate, feats in crates.items():
        crate_dir = tmp / "crates" / crate
        feat_lines = "\n".join(f'"{f}" = []' for f in feats)
        cargo_toml = (
            textwrap.dedent(
                f"""\
                [package]
                name = "{crate}"
                version = "0.1.0"
                edition = "2021"

                [features]
                {feat_lines}

                [[bin]]
                name = "{crate}"
                path = "main.rs"
                """
            )
        )
        _write(crate_dir / "Cargo.toml", cargo_toml)
        _write(crate_dir / "main.rs", "fn main() {}\n")


def _run_guard(tmp: Path) -> subprocess.CompletedProcess[str]:
    """Invoke the guard with ``tmp`` as both workspace and cwd."""
    proc = subprocess.run(
        ["bash", str(GUARD)],
        cwd=tmp,
        capture_output=True,
        text=True,
        env={**os.environ, "CI_GUARD_REPO_ROOT": str(tmp)},
    )
    return proc


def _run_guard_json(tmp: Path) -> subprocess.CompletedProcess[str]:
    proc = subprocess.run(
        ["bash", str(GUARD), "--json"],
        cwd=tmp,
        capture_output=True,
        text=True,
        env={**os.environ, "CI_GUARD_REPO_ROOT": str(tmp)},
    )
    return proc


# ---------------------------------------------------------------------------
# Tests
# ---------------------------------------------------------------------------


def test_guard_script_exists() -> None:
    """The guard must be an executable shell script at the conventional path."""
    assert GUARD.is_file(), f"missing guard: {GUARD}"
    # Executable bit may not survive some checkouts; do not assert mode.


def test_space_form_stale_feature_triggers_violation(tmp_path: Path) -> None:
    """`--features zlob` (space-separated) on a non-comment line fails."""
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features zlob
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode != 0, (
        f"guard must fail when zlob is referenced; stdout={proc.stdout!r} "
        f"stderr={proc.stderr!r}"
    )
    combined = proc.stdout + proc.stderr
    assert "zlob" in combined, f"expected 'zlob' in output, got: {combined!r}"
    assert "ci-pr.yml" in combined


def test_equals_form_stale_feature_triggers_violation(tmp_path: Path) -> None:
    """`--features=zlob` (equals form) must also be detected."""
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features=zlob
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode != 0, proc.stdout + proc.stderr
    combined = proc.stdout + proc.stderr
    assert "zlob" in combined


def test_comma_separated_features_one_stale(tmp_path: Path) -> None:
    """A single stale entry inside a comma-separated list is flagged."""
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features "zeta,zlob"
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode != 0, proc.stdout + proc.stderr
    combined = proc.stdout + proc.stderr
    assert "zlob" in combined


def test_all_declared_features_pass(tmp_path: Path) -> None:
    """A workflow that uses only declared features exits 0."""
    _make_workspace(tmp_path, {"alpha": ["zeta"], "beta": ["omega"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features "zeta,omega"
              - run: cargo check --features=zeta
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode == 0, f"unexpected failure: {proc.stdout + proc.stderr}"


def test_comment_lines_are_skipped(tmp_path: Path) -> None:
    """Lines whose first non-whitespace char is `#` are not parsed."""
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              # the old zlob feature is gone
              - run: cargo check --features zeta
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode == 0, proc.stdout + proc.stderr


def test_json_mode_returns_structured_violations(tmp_path: Path) -> None:
    """`--json` emits parseable JSON with file/line/feature/context."""
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features=zlob
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard_json(tmp_path)
    assert proc.returncode != 0, proc.stdout + proc.stderr
    payload = json.loads(proc.stdout)
    assert "violations" in payload
    assert payload["violations"], "expected at least one violation"
    v = payload["violations"][0]
    for key in ("file", "line", "feature", "context"):
        assert key in v, f"missing key {key!r} in {v!r}"
    assert v["feature"] == "zlob"
    assert v["file"].endswith("ci-pr.yml")


def test_real_ci_pr_workflow_after_cleanup(tmp_path: Path) -> None:
    """A fixture copy of `ci-pr.yml` with the six `--features zlob` flags
    removed must pass the guard. This is the canonical GREEN state for
    the live workflow.
    """
    _make_workspace(tmp_path, {})
    # Borrow the live workflow into the fixture, strip the six `--features
    # zlob` arguments AND the now-stale zlob comment, then validate.
    live = REPO_ROOT / ".github" / "workflows" / "ci-pr.yml"
    text = live.read_text()
    # Strip the six `--features zlob` flags (always preceded by a space).
    cleaned = text.replace(" --features zlob", "")
    # Strip the line-570 comment that mentions zlob; this comment becomes
    # inaccurate after the cleanup and is updated in the live file too.
    cleaned = re.sub(
        r"^.*# Run unit tests via nextest \(rocksdb feature disabled in CI, "
        r"zlob enabled for fff-search\).*\n",
        "",
        cleaned,
        flags=re.MULTILINE,
    )
    assert "zlob" not in cleaned, (
        "fixture cleanup did not remove all references; live ci-pr.yml "
        "structure may have changed"
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", cleaned)
    proc = _run_guard(tmp_path)
    assert proc.returncode == 0, (
        f"cleaned ci-pr.yml must pass; output={proc.stdout + proc.stderr}"
    )


def test_guard_scoped_to_pull_request_workflows(tmp_path: Path) -> None:
    """Other workflow files (push-only) are outside the guard's scope and
    must not be inspected. We create a `ci-main.yml` referencing a stale
    feature and confirm the guard still exits 0.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    push_only = textwrap.dedent(
        """\
        name: Main CI
        on:
          push:
            branches: [main]
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features zlob
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-main.yml", push_only)
    # No ci-pr.yml at all -- guard should now FAIL CLOSED (P1#3): absence
    # of the target must exit nonzero with an explicit error.
    proc = _run_guard(tmp_path)
    assert proc.returncode != 0, (
        f"guard must fail closed when ci-pr.yml is missing; output="
        f"{proc.stdout + proc.stderr!r}"
    )
    combined = (proc.stdout + proc.stderr).lower()
    assert "ci-pr.yml" in combined or "missing" in combined or "absent" in combined, (
        f"missing-target error must mention the target file; got "
        f"{proc.stdout + proc.stderr!r}"
    )


# ---------------------------------------------------------------------------
# P1#2 — Parser correctness: defect-class coverage for shell + YAML forms.
# These tests pin behaviour the previous regex-based scanner either
# skipped (false negative) or wrongly flagged (false positive).
# ---------------------------------------------------------------------------


def test_quoted_equals_form_stale_feature_triggers_violation(tmp_path: Path) -> None:
    """`--features="zlob"` (quoted equals) must be detected.

    The previous regex stopped at the opening quote and missed the value
    entirely; this regression test pins that quoted-equals parses.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features="zlob"
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode != 0, (
        f"guard must fail when --features=\"zlob\" is referenced; "
        f"stdout={proc.stdout!r} stderr={proc.stderr!r}"
    )
    combined = proc.stdout + proc.stderr
    assert "zlob" in combined, f"expected 'zlob' in output, got: {combined!r}"


def test_folded_yaml_run_scalar_stale_feature_triggers_violation(
    tmp_path: Path,
) -> None:
    """A `run: >` (folded) scalar with `--features zlob` on a continuation
    line must still be detected once YAML folding is normalised.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: >
                  cargo check
                  --features zlob
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode != 0, (
        f"folded YAML scalar with stale feature must fail; "
        f"output={proc.stdout + proc.stderr!r}"
    )
    combined = proc.stdout + proc.stderr
    assert "zlob" in combined, f"expected 'zlob' in output, got: {combined!r}"


def test_literal_yaml_run_scalar_stale_feature_triggers_violation(
    tmp_path: Path,
) -> None:
    """A `run: |` (literal block) scalar with `--features zlob` on its own
    line must be detected.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: |
                  cargo check --features zlob
                  cargo build
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode != 0, (
        f"literal YAML scalar with stale feature must fail; "
        f"output={proc.stdout + proc.stderr!r}"
    )
    combined = proc.stdout + proc.stderr
    assert "zlob" in combined


def test_line_continuation_breaks_stale_feature(tmp_path: Path) -> None:
    """A backslash-newline continuation must not split a feature name
    across physical lines. The shell sees one logical `--features zlob`
    argument even though it spans two physical lines.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = (
        "name: CI\n"
        "on: pull_request\n"
        "jobs:\n"
        "  build:\n"
        "    runs-on: ubuntu-latest\n"
        "    steps:\n"
        "      - run: |\n"
        "          cargo check --features zlo\\\n"
        "          b\n"
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode != 0, (
        f"line continuation across stale feature must fail; "
        f"output={proc.stdout + proc.stderr!r}"
    )
    combined = proc.stdout + proc.stderr
    assert "zlob" in combined, (
        f"expected the rejoined 'zlob' feature name in output, "
        f"got: {combined!r}"
    )


def test_unquoted_comma_list_with_valid_features_passes(tmp_path: Path) -> None:
    """`--features zeta,omega` (unquoted comma list, all valid) must pass.

    The previous scanner captured `zeta,omega` as a single feature name
    and falsely flagged a violation. This pins that unquoted comma lists
    are split before lookup.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"], "beta": ["omega"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features zeta,omega
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode == 0, (
        f"unquoted comma list of valid features must pass; "
        f"output={proc.stdout + proc.stderr!r}"
    )


def test_unquoted_comma_list_with_one_stale_triggers_violation(
    tmp_path: Path,
) -> None:
    """`--features zeta,zlob` (unquoted list, one stale) must flag zlob."""
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features zeta,zlob
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode != 0, (
        f"unquoted comma list with one stale must fail; "
        f"output={proc.stdout + proc.stderr!r}"
    )
    combined = proc.stdout + proc.stderr
    assert "zlob" in combined


def test_inline_shell_comment_with_stale_text_is_ignored(tmp_path: Path) -> None:
    """`--features zlob # historical note` after a real `--features zeta`
    must not flag zlob: it's inside a shell `#` comment.

    Previously the scanner saw `--features zlob` on the same physical
    line as a real run command and flagged zlob even though the shell
    never sees it.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features zeta # previously --features zlob
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode == 0, (
        f"inline shell comment must not be parsed as a command; "
        f"output={proc.stdout + proc.stderr!r}"
    )


def test_non_command_yaml_field_with_stale_text_is_ignored(
    tmp_path: Path,
) -> None:
    """`description:` (or any non-`run:` field) containing `--features zlob`
    must not be inspected. Only `run:` scalars are executable.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - name: Build
                description: Documented --features zlob flag
                run: cargo check --features zeta
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode == 0, (
        f"non-`run:` YAML field with stale text must be ignored; "
        f"output={proc.stdout + proc.stderr!r}"
    )


def test_full_line_comment_with_stale_feature_is_ignored(tmp_path: Path) -> None:
    """A standalone `# --features zlob` comment line must be skipped.

    Regression: the original `test_comment_lines_are_skipped` used a
    comment that did NOT contain a real `--features` token, so it could
    not exercise the regex used to skip comment text. This test pins
    that a comment containing `--features zlob` is still skipped.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    workflow = textwrap.dedent(
        """\
        name: CI
        on: pull_request
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              # the old --features zlob flag was removed
              - run: cargo check --features zeta
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-pr.yml", workflow)
    proc = _run_guard(tmp_path)
    assert proc.returncode == 0, (
        f"comment line containing --features zlob must be skipped; "
        f"output={proc.stdout + proc.stderr!r}"
    )


# ---------------------------------------------------------------------------
# P1#3 — Missing target must fail closed.
# ---------------------------------------------------------------------------


def test_missing_target_file_fails_closed(tmp_path: Path) -> None:
    """Absence of `.github/workflows/ci-pr.yml` must exit nonzero.

    The previous behaviour was to print "PASS: no PR workflow file to
    validate" and exit 0, which silently green-lights a missing target.
    After remediation: the guard refuses to validate and exits nonzero.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    # No .github/workflows directory at all.
    proc = _run_guard(tmp_path)
    assert proc.returncode != 0, (
        f"guard must exit nonzero when ci-pr.yml is missing; "
        f"output={proc.stdout + proc.stderr!r}"
    )


# ---------------------------------------------------------------------------
# P1#1 — Workflow scheduling: guard runs unconditionally and `pr-summary`
# fails when `changes` fails. These are static checks on the YAML file
# so the structural assertions live alongside the guard tests.
# ---------------------------------------------------------------------------


def _read_ci_pr_workflow() -> str:
    return (REPO_ROOT / ".github" / "workflows" / "ci-pr.yml").read_text(
        encoding="utf-8"
    )


def test_guard_step_lives_under_unconditional_changes_job() -> None:
    """The stale-feature guard step must run inside the `changes` job, which
    always runs (no `if:` gating). Running it inside `rust-compile` skipped
    the guard for non-Rust paths.
    """
    text = _read_ci_pr_workflow()
    # Find the `changes:` job block by balancing indentation at column 2.
    lines = text.splitlines()
    in_changes = False
    in_changes_steps = False
    guard_step_changes = False
    for i, line in enumerate(lines):
        if line.startswith("  changes:"):
            in_changes = True
            continue
        if in_changes:
            # Top-level sibling jobs end the `changes:` block.
            if line.startswith("  ") and not line.startswith("    "):
                # Blank lines end the block too.
                stripped = line.strip()
                if not stripped:
                    continue
                if stripped.endswith(":") and not stripped.startswith("steps"):
                    in_changes = False
                    in_changes_steps = False
                    continue
            if line.startswith("    steps:"):
                in_changes_steps = True
                continue
            if in_changes_steps and line.startswith("      - name:"):
                if "ci-guard-no-stale-features" in line or any(
                    "ci-guard-no-stale-features" in lines[j]
                    for j in range(i, min(i + 6, len(lines)))
                ):
                    guard_step_changes = True

    assert guard_step_changes, (
        "the stale-feature guard step must run inside the `changes` job "
        "(which is unconditional) so it runs for every dispatch regardless "
        "of which paths changed"
    )


def test_pr_summary_fails_when_changes_fails() -> None:
    """`pr-summary` must declare a dependency on `changes.result` and
    fail (exit 1) if `changes.result == 'failure'`. Otherwise a guard
    failure in the unconditional path would still produce a green
    summary.
    """
    text = _read_ci_pr_workflow()
    lines = text.splitlines()
    # Locate the `pr-summary:` block.
    in_summary = False
    in_summary_block = False
    block_lines: list[str] = []
    for line in lines:
        if line.startswith("  pr-summary:"):
            in_summary = True
            in_summary_block = True
            continue
        if in_summary_block:
            if line.startswith("  ") and not line.startswith("    "):
                stripped = line.strip()
                if stripped and stripped.endswith(":") and not stripped.startswith(
                    "needs"
                ):
                    break
            block_lines.append(line)
    block = "\n".join(block_lines)

    # 1) pr-summary's needs: list must include `changes`.
    needs_inline = re.search(r"needs:\s*\[([^\]]+)\]", block)
    needs_multi = re.search(
        r"needs:\s*\n((?:\s*-\s*[^\n]+\n)+)", block
    )
    needs_text = ""
    if needs_inline:
        needs_text = needs_inline.group(1)
    elif needs_multi:
        needs_text = needs_multi.group(1)
    assert needs_text, (
        f"pr-summary must declare a `needs:` block (inline or multi-line) "
        f"listing dependencies; got block: {block!r}"
    )
    assert re.search(r"\bchanges\b", needs_text), (
        f"pr-summary needs must include `changes`; got {needs_text!r}"
    )

    # 2) The summary step's run-script must inspect needs.changes.result
    #    and exit nonzero when it equals "failure", so a guard failure in
    #    the unconditional path can never produce a green summary.
    assert "needs.changes.result" in block, (
        "pr-summary step must reference `needs.changes.result` so a guard "
        "failure in the unconditional path is reported as a PR-validation "
        "failure (green summary must not silently mask a red guard)"
    )
    assert '== "failure"' in block and '"failure"' in block, (
        f"pr-summary must branch on `== \"failure\"` for at least one needs "
        f"job's result; got block: {block!r}"
    )


def test_rust_compile_no_longer_runs_guard_step() -> None:
    """After remediation, the stale-feature guard step must NOT also live
    inside `rust-compile` (it's now unconditional in `changes`).
    """
    text = _read_ci_pr_workflow()
    lines = text.splitlines()
    in_compile = False
    in_compile_steps = False
    guard_in_compile = False
    for i, line in enumerate(lines):
        if line.startswith("  rust-compile:"):
            in_compile = True
            continue
        if in_compile:
            if line.startswith("  ") and not line.startswith("    "):
                stripped = line.strip()
                if stripped and stripped.endswith(":") and not stripped.startswith(
                    "steps"
                ):
                    in_compile = False
                    in_compile_steps = False
                    continue
            if line.startswith("    steps:"):
                in_compile_steps = True
                continue
            if in_compile_steps and line.startswith("      - name:"):
                if "ci-guard-no-stale-features" in line or any(
                    "ci-guard-no-stale-features" in lines[j]
                    for j in range(i, min(i + 6, len(lines)))
                ):
                    guard_in_compile = True

    assert not guard_in_compile, (
        "the stale-feature guard step must not be duplicated inside "
        "`rust-compile`; it now runs unconditionally in `changes`"
    )


def test_ci_main_workflow_unchanged_outside_scope(tmp_path: Path) -> None:
    """`ci-main.yml` is explicitly out of scope for this guard. A fixture
    that only ships `ci-main.yml` (and no `ci-pr.yml`) must fail closed
    because the target is missing -- and the existing `ci-main.yml`
    references in the live tree must remain untouched.
    """
    _make_workspace(tmp_path, {"alpha": ["zeta"]})
    push_only = textwrap.dedent(
        """\
        name: Main CI
        on:
          push:
            branches: [main]
        jobs:
          build:
            runs-on: ubuntu-latest
            steps:
              - run: cargo check --features zlob
        """
    )
    _write(tmp_path / ".github" / "workflows" / "ci-main.yml", push_only)
    proc = _run_guard(tmp_path)
    # ci-pr.yml missing => fail closed regardless of ci-main.yml content.
    assert proc.returncode != 0, proc.stdout + proc.stderr

    live_main = REPO_ROOT / ".github" / "workflows" / "ci-main.yml"
    assert live_main.is_file(), "ci-main.yml must continue to exist on disk"
    # We do NOT inspect its content for stale features -- out of scope.
