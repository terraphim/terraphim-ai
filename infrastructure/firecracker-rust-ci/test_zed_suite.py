"""Real R29 transcripts only. Set ZED_EVIDENCE_DIR to the private log directory."""

import hashlib
import json
import os
from pathlib import Path
import unittest

import zed_suite as zed

ROOT = Path(
    os.environ.get(
        "ZED_EVIDENCE_DIR",
        Path(__file__).resolve().parents[4]
        / "terraphim-ai/.docs/runner-checkpoints-r29",
    )
)
DIGEST = "26c1e449d9ce04ac08b7c4908f45d910fd5c0b07a0dcd4f9a7f65307678700f4"
FIRST = "config::tests::explicit_initialization_options_win"
SECOND = "config::tests::nothing_configured_sends_nothing"


@unittest.skipUnless((ROOT / "policy.log").is_file(), "requires R29 policy.log")
class Native(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = (ROOT / "policy.log").read_bytes().decode()

    def test_archived_inventory(self):
        cases, size = zed._reference(self.native)
        self.assertEqual(len(set(cases)), 75)
        self.assertEqual(
            hashlib.sha256(
                json.dumps(cases, separators=(",", ":")).encode()
            ).hexdigest(),
            DIGEST,
        )
        self.assertIn(FIRST, cases)
        self.assertIn(SECOND, cases)
        self.assertEqual(size, 357893)

    def test_pin_precedes_parsing(self):
        with self.assertRaisesRegex(ValueError, "wrong native transcript"):
            zed.compare(self.native + "\n", "")

    def test_reject_bad_reference_even_with_updated_pin(self):
        for old, new in (
            ("exit Some(0)", "exit Some(1)"),
            ("completed successfully", "failed"),
            (FIRST, SECOND),
            (" ... ok", " ... ignored"),
            ("75 passed", "74 passed"),
            ("running 0 tests", "running 1 test"),
            ("Doc-tests zed_terraphim", "Doc-tests other"),
            ("unittests src/lib.rs", "unittests src/main.rs"),
            ("I4 ok: no", "I4 violated:"),
            ("357893 bytes", "450001 bytes"),
            ("budget 450000", "budget 500000"),
            ("declares no capabilities", "declares capabilities"),
            ("." * 34, "." * 33 + "F"),
            ("Ran 34 tests", "Ran 33 tests"),
            ("Z OK\n", "Z OK (skipped=1)\n"),
        ):
            with self.subTest(old=old):
                self.assertIn(old, self.native)
                bad = self.native.replace(old, new, 1)
                with self.assertRaises(ValueError):
                    zed._reference(bad, hashlib.sha256(bad.encode()).hexdigest())

    @unittest.skipUnless((ROOT / "guest.log").is_file(), "requires R29 guest.log")
    def test_actual_guest(self):
        text = (ROOT / "guest.log").read_text()
        self.assertEqual(
            zed.compare(self.native, text),
            dict(
                tests=75,
                ignored=0,
                doctests=0,
                python_tests=34,
                wasm_bytes=357893,
                digest=DIGEST,
            ),
        )
        for old, new in (
            (FIRST, "config::tests::different_case"),
            ("357893 bytes", "357892 bytes"),
            ("running 0 tests", "running 1 test"),
            ("ZED_PHASE guards", "ZED_PHASE release"),
            ("ZED_PHASE done", "ZED_ABORT"),
            ("I5 ok:", "I5 violated:"),
            ("Ran 34 tests", "Ran 35 tests"),
            ("OK", "FAILED"),
        ):
            with self.subTest(old=old):
                self.assertIn(old, text)
                with self.assertRaises(ValueError):
                    zed.compare(self.native, text.replace(old, new, 1))
