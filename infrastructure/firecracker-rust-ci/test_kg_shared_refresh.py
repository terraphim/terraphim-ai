"""Offline dependency comparisons using disposable, unreferenced Git objects."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from kg_shared_refresh import refresh_request

ROOT = {"Cargo.toml": b"[workspace]\n"}


class RefreshTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.repo = Path(folder.name)
        self.git("init", "--bare", "--quiet", "--template=")
        self.base = self.revision(ROOT)

    def git(self, *args, data=b""):
        return (
            subprocess.check_output(
                ["/usr/bin/git", "-C", self.repo, *args],
                input=data,
                env={
                    "PATH": "/usr/bin",
                    "GIT_CONFIG_GLOBAL": os.devnull,
                    "GIT_CONFIG_NOSYSTEM": "1",
                },
            )
            .decode()
            .strip()
        )

    def revision(self, files, mode="100644"):
        def tree(entries):
            rows = []
            dirs = {}
            for path, raw in entries.items():
                name, sep, rest = path.partition("/")
                if sep:
                    dirs.setdefault(name, {})[rest] = raw
                else:
                    oid = self.git("hash-object", "-w", "--stdin", data=raw)
                    rows.append(f"{mode} blob {oid}\t{name}\0")
            for name, children in dirs.items():
                rows.append(f"040000 tree {tree(children)}\t{name}\0")
            return self.git("mktree", "-z", data="".join(rows).encode())

        author = "Fixture <test@example.invalid> 1000000000 +0000"
        raw = f"tree {tree(files)}\nauthor {author}\ncommitter {author}\n\nfixture\n"
        return self.git(
            "hash-object", "-t", "commit", "-w", "--stdin", data=raw.encode()
        )

    def test_lockless_source_edit_does_not_request_refresh(self):
        before = self.revision({**ROOT, "src/main.rs": b"before"})
        after = self.revision({**ROOT, "src/main.rs": b"after"})
        report = refresh_request(self.repo, before, after)
        self.assertFalse(report["refresh_required"])
        self.assertEqual(report["changed_manifests"], [])
        self.assertEqual(report["actions"], [])
        self.assertEqual(report["baseline_digest"], report["candidate_digest"])

    def test_manifest_add_remove_modify_is_ordered_and_bound_to_raw_bytes(self):
        before = self.revision({**ROOT, "crates/old/Cargo.toml": b"old"})
        after = self.revision(
            {"Cargo.toml": b"[workspace]\r\n", "crates/new/Cargo.toml": b"new"}
        )
        report = refresh_request(self.repo, before, after)
        self.assertTrue(report["refresh_required"])
        self.assertEqual((report["baseline"], report["candidate"]), (before, after))
        self.assertNotEqual(report["baseline_digest"], report["candidate_digest"])
        self.assertIn("operator lock", " ".join(report["actions"]))
        self.assertEqual(
            report["changed_manifests"],
            [
                dict(
                    path="Cargo.toml",
                    baseline_sha256=hashlib.sha256(ROOT["Cargo.toml"]).hexdigest(),
                    candidate_sha256=hashlib.sha256(b"[workspace]\r\n").hexdigest(),
                ),
                dict(
                    path="crates/new/Cargo.toml",
                    baseline_sha256=None,
                    candidate_sha256=hashlib.sha256(b"new").hexdigest(),
                ),
                dict(
                    path="crates/old/Cargo.toml",
                    baseline_sha256=hashlib.sha256(b"old").hexdigest(),
                    candidate_sha256=None,
                ),
            ],
        )

    def test_tracked_lock_is_not_silently_adopted(self):
        after = self.revision({**ROOT, "Cargo.lock": b"not approved"})
        report = refresh_request(self.repo, self.base, after)
        self.assertTrue(report["refresh_required"])
        self.assertIn("Cargo.lock", " ".join(report["actions"]))
        self.assertEqual(report["changed_manifests"][0]["path"], "Cargo.lock")
        self.assertNotIn("not approved", json.dumps(report))
        unchanged = refresh_request(self.repo, after, after)
        self.assertFalse(unchanged["refresh_required"])
        self.assertTrue(unchanged["tracked_lock_conflict"])
        self.assertEqual(unchanged["actions"], report["actions"])

    def test_seed_target_presence_and_cargo_configuration(self):
        for path in ("crates/member/src/main.rs", ".cargo/config.toml"):
            with self.subTest(path=path):
                after = self.revision({**ROOT, path: b"added"})
                report = refresh_request(self.repo, self.base, after)
                self.assertTrue(report["refresh_required"])
                self.assertIn(path, json.dumps(report))

    def test_rejects_unresolved_or_unsafe_inputs(self):
        blob = self.git("hash-object", "-w", "--stdin", data=b"object")
        for bad in (
            "HEAD",
            "--help",
            "f" * 40,
            blob,
            self.revision(ROOT, "120000"),
            self.revision({"README": b"missing root"}),
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                refresh_request(self.repo, self.base, bad)
        with self.assertRaises(ValueError):
            refresh_request(self.repo / "objects", self.base, self.base)

    def test_cli_is_deterministic_and_rejects_invalid_input_without_json(self):
        cmd = [
            sys.executable,
            "-B",
            Path(__file__).with_name("kg_shared_refresh.py"),
            self.repo,
            self.base,
        ]
        result = subprocess.run(cmd + [self.base], capture_output=True, check=True)
        self.assertEqual(
            json.loads(result.stdout), refresh_request(self.repo, self.base, self.base)
        )
        error = subprocess.run(cmd + ["HEAD"], capture_output=True)
        self.assertNotEqual(error.returncode, 0)
        self.assertEqual(error.stdout, b"")
        self.assertNotIn(b"Traceback", error.stderr)
