"""Source policy plus offline checks on the two real small-project histories."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import small_delta as delta
import small_trial

ROOT = Path(__file__).resolve().parents[3]
CATALOG = Path(os.environ.get("CATALOG_DELTA_REPO", ROOT / "catalog-delta"))
META = Path(os.environ.get("META_DELTA_REPO", ROOT / "meta-delta"))
OLD = ("100644", "a" * 40, 5)
NEW = ("100644", "b" * 40, 5)


class Policy(unittest.TestCase):
    def test_invalid_assignment_precedes_any_git_read(self):
        for project, sha in [
            ("other", "a" * 40),
            ("meta", "HEAD"),
            ("meta", None),
            ("catalog", "0" * 39),
            ("meta", "A" * 40),
            ("catalog", "1" * 40 + "\n"),
            ("meta", "--help"),
        ]:
            with self.subTest(sha=sha), self.assertRaises(ValueError):
                delta.stage(Path("missing"), project, sha, Path("unused"))

    def test_nested_existing_rust_files_only(self):
        base = {
            "tests/nested/b.rs": OLD,
            "src/a/b.rs": OLD,
            "src/lib.rs": OLD,
            "Cargo.lock": OLD,
        }
        changed = {"tests/nested/b.rs": NEW, "src/a/b.rs": NEW}
        for project in ("catalog", "meta"):
            self.assertEqual(
                delta._changes(project, base, base | changed), sorted(changed)
            )
            for bad in (
                base,
                base | {"src/new.rs": NEW},
                changed,
                base | {"src/lib.rs": ("100755", *OLD[1:])},
                base | changed | {"Cargo.lock": NEW},
            ):
                with self.assertRaises(ValueError):
                    delta._changes(project, base, bad)

    def test_frozen_inputs(self):
        for path in (
            "Cargo.toml",
            "build.rs",
            ".cargo/config.toml",
            ".gitea/workflows/native-ci.yml",
            "scripts/ci-eval.sh",
            "tests/fixtures/corpus/alpha/SKILL.md",
            "goldens/queries.json",
            "data/other.json",
            "src/../lib.rs",
            "/tests/test.rs",
            "src/main.rs\n",
        ):
            with self.subTest(path=path), self.assertRaises(ValueError):
                delta._changes("catalog", {path: OLD}, {path: NEW})
        path = "data/catalog.json"
        with self.assertRaises(ValueError):
            delta._changes("meta", {path: OLD}, {path: NEW})
        self.assertEqual(delta._changes("catalog", {path: OLD}, {path: NEW}), [path])

    def test_only_reviewed_workflow_delta(self):
        for project in ("catalog", "meta"):
            path = f".gitea/workflows/{project}-shadow.yml"
            base = {"src/lib.rs": OLD}
            if project == "catalog":
                base[path] = OLD
            after = base | {path: NEW}
            self.assertEqual(delta._workflow_tree(project, base, after), NEW)
            for bad in (
                base,
                after | {"src/lib.rs": NEW},
                after | {"extra": NEW},
                after | {path: ("100755", *NEW[1:])},
                {path: NEW},
            ):
                with self.assertRaises(ValueError):
                    delta._workflow_tree(project, base, bad)

    def test_destination_must_be_new(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            dest = root / "existing"
            dest.symlink_to(root / "missing")
            for path in (root, dest):
                with self.assertRaises(FileExistsError):
                    delta.stage(Path("missing"), "catalog", "a" * 40, path)
            self.assertTrue(dest.is_symlink())


class LocalGit(unittest.TestCase):
    def check_overlay(self, repo, project, revision, paths, workflow):
        if not repo.is_dir() and project.upper() + "_DELTA_REPO" not in os.environ:
            self.skipTest(f"requires local {project} delta objects")
        with tempfile.TemporaryDirectory() as tmp:
            dest = Path(tmp) / "overlay"
            self.assertEqual(delta.stage(repo, project, revision, dest), paths)
            self.assertEqual(
                sorted(
                    p.relative_to(dest).as_posix()
                    for p in dest.rglob("*")
                    if p.is_file()
                ),
                paths,
            )
            for name in paths:
                expected = subprocess.check_output(
                    ["/usr/bin/git", "cat-file", "blob", revision + ":" + name],
                    cwd=repo,
                    timeout=10,
                    env=dict(
                        PATH="/usr/bin:/bin",
                        GIT_CONFIG_NOSYSTEM="1",
                        GIT_CONFIG_GLOBAL=os.devnull,
                        GIT_ALLOW_PROTOCOL="",
                        GIT_NO_LAZY_FETCH="1",
                        GIT_NO_REPLACE_OBJECTS="1",
                    ),
                )
                self.assertEqual((dest / name).read_bytes(), expected)
                self.assertEqual((dest / name).stat().st_mode, 0o100644)
            bad = dest.parent / "bad"
            self.assertEqual(delta.verify_workflow(repo, project), workflow)
            for sha in (small_trial.REVISIONS[project], workflow):
                with self.subTest(sha=sha), self.assertRaises(ValueError):
                    delta.stage(repo, project, sha, bad)
                self.assertFalse(bad.exists())

    def test_catalog(self):
        self.check_overlay(
            CATALOG,
            "catalog",
            "d08a94dfa377853e4d8d5b1d001e8fb888def2b0",
            ["data/catalog.json", "tests/catalog_invariants.rs"],
            "ae880f4747ea4d68d0e4e041c13f9dc599b44b18",
        )

    def test_meta(self):
        self.check_overlay(
            META,
            "meta",
            "614e45008be1ddb8b42a7f1c4eaa295637b81ad7",
            ["tests/cli_contract.rs"],
            "03eb226affa3818876c8906874741d06052251dc",
        )
