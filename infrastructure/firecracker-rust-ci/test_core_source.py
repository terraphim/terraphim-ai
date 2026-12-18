"""Offline checks for the pinned Core export. Set CORE_REPO to a local worktree."""

import hashlib
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import core_source

PIN = "adc65e679d62120e7b50a27764cce532ec9ad996"


class CoreSource(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.dest = self.root / "project"
        self.repo = self.root / "empty"
        subprocess.run(
            ["/usr/bin/git", "init", "--quiet", "--template=", self.repo],
            check=True,
            timeout=10,
            env={"PATH": "/usr/bin:/bin", "HOME": tmp.name, "GIT_CONFIG_NOSYSTEM": "1"},
        )

    def test_missing_revision_does_not_export(self):
        with self.assertRaises(subprocess.CalledProcessError):
            core_source.stage(self.repo, self.dest)
        self.assertFalse(self.dest.exists())

    def test_existing_destination_is_never_reused(self):
        self.dest.mkdir()
        with self.assertRaises(FileExistsError):
            core_source.stage(self.repo, self.dest)
        self.assertEqual(list(self.dest.iterdir()), [])

    def test_no_export_inside_source(self):
        with self.assertRaises(ValueError):
            core_source.stage(self.repo, self.repo / "export")
        self.assertFalse((self.repo / "export").exists())

    @unittest.skipUnless(
        os.getenv("CORE_REPO"), "requires local terraphim-core objects"
    )
    def test_real_workflow_and_exact_tracked_tree(self):
        repo = Path(os.environ["CORE_REPO"]).resolve(strict=True)
        env = dict(
            PATH="/usr/bin:/bin",
            HOME=str(self.root),
            GIT_CONFIG_NOSYSTEM="1",
            GIT_NO_LAZY_FETCH="1",
            GIT_ALLOW_PROTOCOL="",
            GIT_NO_REPLACE_OBJECTS="1",
        )
        records = subprocess.check_output(
            ["/usr/bin/git", "ls-tree", "-rz", PIN], cwd=repo, env=env, timeout=15
        )
        expected = {}
        for record in records.rstrip(b"\0").split(b"\0"):
            header, name = record.split(b"\t", 1)
            mode, kind, oid = header.decode().split()
            self.assertEqual(kind, "blob")
            expected[name.decode()] = (int(mode, 8), oid)
        self.assertIn("Cargo.lock", expected)
        self.assertIsNone(core_source.stage(repo, self.dest))
        self.assertFalse((self.dest / ".git").exists())
        actual = {}
        for path in self.dest.rglob("*"):
            self.assertFalse(path.is_symlink())
            if path.is_file():
                data = path.read_bytes()
                digest = hashlib.sha1(f"blob {len(data)}\0".encode() + data).hexdigest()
                actual[path.relative_to(self.dest).as_posix()] = (
                    path.stat().st_mode,
                    digest,
                )
        self.assertEqual(actual, expected)
