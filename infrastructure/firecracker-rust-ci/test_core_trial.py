"""Opt-in Core guest evidence checks on real bake and warm serial logs."""

import os
from pathlib import Path
import unittest

from core_trial import evidence


class CoreTrial(unittest.TestCase):
    def check_transcript(self, variable, *, bake):
        text = Path(os.environ[variable]).read_text(errors="replace")
        report = evidence(text, bake)
        self.assertEqual(
            [name for name, _ in report["phases"]],
            ["train", "fmt", "clippy", "build", "workspace", "automata", "done"],
        )
        boot = "CORE_BOOT " + report["boot"]
        self.assertIn(boot, text.splitlines())
        for marker in (
            boot,
            "CORE_CLEAN",
            "train-check: terraphim-core OK: 6 crates at 3.0.0",
            "CORE_PHASE build ",
            "CORE_PHASE automata ",
            "CORE_PHASE done ",
        ):
            with self.subTest(missing=marker), self.assertRaises(ValueError):
                evidence(text.replace(marker, ""), bake)
        for extra in (boot, "CORE_CLEAN", "CORE_ABORT"):
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                evidence(text + "\n" + extra + "\n", bake)
        with self.assertRaises(ValueError):
            evidence(
                text.replace("CORE_PHASE workspace ", "CORE_PHASE automata "), bake
            )
        with self.assertRaises(ValueError):
            evidence(text, not bake)
        return text, report

    @unittest.skipUnless(os.environ.get("CORE_BAKE_LOG"), "requires CORE_BAKE_LOG")
    def test_bake(self):
        text, report = self.check_transcript("CORE_BAKE_LOG", bake=True)
        self.assertGreater(report["build_events"], 0)
        with self.assertRaises(ValueError):
            evidence(text.replace("terraphim_automata", "other_package"), True)
        with self.assertRaises(ValueError):
            evidence(text + "\ntest result: ok.\n", True)

    @unittest.skipUnless(os.environ.get("CORE_GUEST_LOG"), "requires CORE_GUEST_LOG")
    def test_warm(self):
        text, report = self.check_transcript("CORE_GUEST_LOG", bake=False)
        self.assertEqual(report["build_events"], 0)
        for action in ("Checking serde", "Compiling terraphim_automata"):
            with self.subTest(action=action), self.assertRaises(ValueError):
                evidence(
                    text.replace(
                        "CORE_PHASE done ", f"   {action} v1.0\nCORE_PHASE done "
                    ),
                    False,
                )
