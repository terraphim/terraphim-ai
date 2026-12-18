"""Exercise the real Catalog cutover trees and reject unreviewed changes."""

import json
import os
from pathlib import Path
import subprocess
import sys
import unittest

import catalog_cutover as cutover

REPO = Path(
    os.environ.get(
        "CATALOG_REPO", Path(__file__).resolve().parents[3] / "catalog-shadow"
    )
)
PROPOSED = "5b2c313f2aa1ee74370e6aeb3a421303680b609d"


class Admission(unittest.TestCase):
    def test_reject_expressions_before_git(self):
        for value in ("", "--help", "HEAD~1", "main:Cargo.toml", "x" * 40, "a" * 41):
            with self.subTest(value=value), self.assertRaises(ValueError):
                cutover.qualify(Path("missing-repo"), value)


@unittest.skipUnless((REPO / ".git").exists(), "requires local Catalog cutover objects")
class Cutover(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.original = cutover._tree(REPO, cutover.BASE)
        cls.proposed = cutover._tree(REPO, PROPOSED)

    def test_cli(self):
        out = subprocess.check_output(
            [sys.executable, "-B", cutover.__file__, REPO, PROPOSED], timeout=20
        )
        report = json.loads(out)
        self.assertEqual(report["sha"], PROPOSED)
        self.assertEqual(
            report["baked_sha"], "7dffdcb96d83b248aaa834c857dac0a7d2656f8a"
        )
        self.assertEqual(
            report["baked_source"],
            "a14fa1700f27db7819a3ac42fe03e7f5abde62faf564259b327127d4a6b3fdd2",
        )
        self.assertEqual(report["project_files"], 9)
        self.assertEqual(
            report["project_digest"],
            "ed3a538a0bea3f22d4224492708e1c6af40ba2c360eb29a42ce59ad2e0313a2d",
        )

    def test_unmodified_shadow_and_earlier_native_refused(self):
        for pin in (cutover.BASE, "7fa0ebc"):
            with self.assertRaises(ValueError):
                cutover.qualify(REPO, pin)

    def test_content_modes_and_inventory(self):
        for name, (mode, body) in self.proposed.items():
            for entry in (
                (mode, body + b"\n"),
                ("100755", body),
                ("120000", body),
                None,
            ):
                tree = self.proposed.copy()
                if entry is None:
                    del tree[name]
                else:
                    tree[name] = entry
                with self.subTest(name=name), self.assertRaises(ValueError):
                    cutover._check(self.original, tree)
        for name in (".cargo/config.toml", ".gitea/workflows/extra.yml"):
            with self.assertRaises(ValueError):
                cutover._check(self.original, self.proposed | {name: ("100644", b"")})

    def test_only_reviewed_routes_and_commands(self):
        for name, old, new in (
            (cutover.SHADOW, b"branches: [main]", b"branches: [main, other]"),
            (cutover.SHADOW, b"terraphim-catalog-shadow", b"terraphim-native"),
            (cutover.SHADOW, b"small_trial.py catalog", b"small_trial.py meta"),
            (cutover.NATIVE, b"branches-ignore: [main]", b"branches: [main]"),
            (cutover.NATIVE, b"  pull_request:\n", b""),
            (cutover.NATIVE, b"  workflow_dispatch:\n", b""),
            (cutover.NATIVE, b"terraphim-native", b"terraphim-catalog-shadow"),
        ):
            mode, body = self.proposed[name]
            self.assertIn(old, body)
            with self.subTest(old=old), self.assertRaises(ValueError):
                cutover._check(
                    self.original,
                    self.proposed | {name: (mode, body.replace(old, new))},
                )

    def test_baked_digest_is_not_inferred_from_candidate(self):
        drift = {"src/lib.rs": ("100644", b"changed")}
        with self.assertRaises(ValueError):
            cutover._check(self.original | drift, self.proposed | drift)
