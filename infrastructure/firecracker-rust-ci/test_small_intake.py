"""Offline R27 auto-branch admission against real local Git objects."""

import os
from pathlib import Path
import tempfile
import unittest

import small_delta as delta
import small_intake as intake
import small_layer

ROOT = Path(__file__).resolve().parents[3]


class Policy(unittest.TestCase):
    def test_invalid_before_git(self):
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder)
            for project, revision in (
                ("other", "a" * 40),
                ("catalog", "HEAD"),
                ("meta", "0" * 40),
                ("meta", "a" * 39),
                ("meta", None),
            ):
                for action in (intake.stage, intake.fetch):
                    with self.assertRaises(ValueError):
                        action(root, project, revision, root / "dest")
            for dest in (root, root / "dangling"):
                if dest != root:
                    dest.symlink_to(root / "absent")
                with self.assertRaises(FileExistsError):
                    intake.fetch(root, "meta", "a" * 40, dest)
            self.assertFalse((root / "repo").exists())

    def test_frozen_paths_inventory_and_modes(self):
        old = ("100644", "a" * 40, 1)
        new = ("100644", "b" * 40, 1)
        for project in ("catalog", "meta"):
            paths = [
                "Cargo.toml",
                "Cargo.lock",
                "src/main.rs",
                "src/other.rs",
                "tests/fixtures/a.rs",
                "tests/../a.rs",
                "tests/golden.json",
                ".gitea/workflows/native-ci.yml",
                "data/other.json",
            ]
            if project == "meta":
                paths.extend(["src/lib.rs", "data/catalog.json"])
            base = dict.fromkeys(paths + ["tests/a.rs"], old)
            cases = [base | {path: new} for path in paths]
            cases.extend(
                [
                    {},
                    base | {"tests/new.rs": new},
                    base | {"tests/a.rs": ("100755", *new[1:])},
                ]
            )
            for candidate in cases:
                with self.assertRaisesRegex(ValueError, "frozen|file set|mode"):
                    intake._overlay(None, project, base, candidate, None)


class LocalGit(unittest.TestCase):
    def check_project(self, project, workflow, revision, name):
        key = project.upper() + "_DELTA_REPO"
        source = Path(os.environ.get(key, ROOT / f"{project}-delta"))
        if key not in os.environ and not source.is_dir():
            self.skipTest(f"set {key} for local auto history")
        pin = small_layer.PINS[project]
        with tempfile.TemporaryDirectory() as folder:
            root = Path(folder).resolve()
            repo = root / "bare"
            (repo / "objects").mkdir(parents=True, mode=0o700)
            git = intake._Git(repo, repo)
            objects = delta._git(
                source, "rev-parse", "--path-format=absolute", "--git-path", "objects"
            )
            (repo / "objects/info").mkdir(exist_ok=True)
            (repo / "objects/info/alternates").write_bytes(objects)
            git("update-ref", "refs/heads/intake", revision)
            dest = root / "overlay"
            for invalid in (pin["workflow"], pin["revision"]):
                with self.assertRaises(ValueError):
                    intake.stage(repo, project, invalid, dest)
            with self.assertRaisesRegex(ValueError, "stale"):
                intake._tip(repo, project, workflow, dest)
            self.assertFalse(dest.exists())
            empty = root / "empty"
            self.assertEqual(intake.stage(source, project, workflow, empty), [])
            self.assertEqual(list(empty.iterdir()), [])
            self.assertEqual(intake._tip(repo, project, revision, dest), [name])
            self.assertEqual(
                sorted(
                    p.relative_to(dest).as_posix()
                    for p in dest.rglob("*")
                    if p.is_file()
                ),
                [name],
            )
            self.assertEqual(
                (dest / name).read_bytes(),
                delta._git(source, "cat-file", "blob", revision + ":" + name),
            )
            self.assertEqual((dest / name).stat().st_mode, 0o100644)
            base = delta._entries(repo, pin["workflow"])
            current = delta._entries(repo, revision)
            path = f".gitea/workflows/{project}-shadow.yml"
            for wrong in (base[path], current[name], ("100755", *current[path][1:])):
                with self.assertRaises(ValueError):
                    intake._overlay(
                        repo, project, base, current | {path: wrong}, root / "bad"
                    )
                self.assertFalse((root / "bad").exists())
            mode, oid, size = current[name]
            with self.assertRaisesRegex(ValueError, "wrong Git blob"):
                intake._overlay(
                    repo,
                    project,
                    base,
                    current | {name: (mode, oid, size + 1)},
                    root / "partial",
                )
            self.assertFalse((root / "partial").exists())
            if project == "catalog":
                modified = current | {
                    p: current[name] for p in ("src/lib.rs", "data/catalog.json")
                }
                self.assertEqual(
                    intake._overlay(repo, project, base, modified, root / "more"),
                    ["data/catalog.json", "src/lib.rs", name],
                )

    def test_catalog(self):
        self.check_project(
            "catalog",
            "a3d3f5037a6caa9d7d77c8f79c4a14cf8c3bd981",
            "33240e99c86a55b579da84b8465887b2446ac200",
            "tests/lookup_contract.rs",
        )

    def test_meta(self):
        self.check_project(
            "meta",
            "b7222da0ca879d80b0227eb031cc3f675e26c5a9",
            "40780efd19270753bc535fd026f946261a3c1223",
            "tests/cli_contract.rs",
        )
