#!/usr/bin/env python3
"""Tests for scripts/ci-guard-no-stale-features.sh.

Scope: validates the PR workflow `.github/workflows/ci-pr.yml` only.
The guard parses both `--features NAME` and `--features=NAME` syntaxes,
including comma-separated lists like `--features "a,b,c"`, and confirms
each extracted feature name is declared by some workspace member.

Comment-only lines (whose first non-whitespace char is `#`) are skipped.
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
    # No ci-pr.yml at all -- guard should pass (nothing to check).
    proc = _run_guard(tmp_path)
    assert proc.returncode == 0, proc.stdout + proc.stderr