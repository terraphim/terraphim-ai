"""Verify the actual Zed bake and fresh-boot receipts, including negative cases."""

import unittest
from pathlib import Path

from test_zed_suite import ROOT
import zed_trial as trial
import zed_tools


class Staging(unittest.TestCase):
    def test_preserve_existing_tools(self):
        with self.assertRaises(ValueError):
            zed_tools.stage(Path(__file__).resolve().parent)


@unittest.skipUnless((ROOT / "bake.log").is_file(), "requires R29 bake.log")
class Guest(unittest.TestCase):
    def test_bake(self):
        text = (ROOT / "bake.log").read_text()
        self.assertGreater(trial.evidence(text, True)["build_events"], 4)
        for old, new in (
            ("ZED_CLEAN", "ZED_ABORT"),
            ("ZED_PHASE wasi", "ZED_PHASE clippy"),
            ("Executable unittests", "missing target"),
            ("Compiling zed-terraphim", "Compiling other"),
            (trial.WASM, "0" * 64),
        ):
            with self.subTest(old=old):
                self.assertIn(old, text)
                with self.assertRaises(ValueError):
                    trial.evidence(text.replace(old, new, 1), True)

    @unittest.skipUnless((ROOT / "guest.log").is_file(), "requires R29 guest.log")
    def test_replay(self):
        text = (ROOT / "guest.log").read_text()
        report = trial.evidence(text, False)
        self.assertEqual(report["build_events"], 0)
        bake = (ROOT / "bake.log").read_text()
        self.assertNotEqual(report["boot"], trial.evidence(bake, True)["boot"])
        for row in bake.splitlines():
            if row.strip().startswith(("Compiling ", "Checking ")):
                with self.assertRaisesRegex(ValueError, "unexpected Zed rebuild"):
                    trial.evidence(text + "\n" + row, False)
        with self.assertRaises(ValueError):
            trial.evidence(text, True)
