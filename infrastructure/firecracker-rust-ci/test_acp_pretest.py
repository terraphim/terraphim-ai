"""Opt-in checks on real ACP transcripts retained by the benchmark."""

import os
from pathlib import Path
import re
import unittest

from acp_pretest import SUITES, check_builds
from acp_suite import compare


@unittest.skipUnless(os.environ.get("ACP_R18_LOGS"), "requires R18 laptop evidence")
class PretestEvidence(unittest.TestCase):
    def setUp(self):
        self.folder = Path(os.environ["ACP_R18_LOGS"])

    def read(self, name):
        return (self.folder / (name + ".log")).read_text()

    def test_executables_sealed_before_tests(self):
        log = self.read("prepare")
        check_builds(log, "prepare")
        for bad in (
            log.replace("Executable ", "missing ", 1),
            log + "test result: ok.",
        ):
            with self.assertRaises(ValueError):
                check_builds(bad, "prepare")

    def test_only_expected_rebuilds(self):
        for mode in ("same", "changed", "control"):
            with self.subTest(mode=mode):
                text = self.read(mode)
                tests = check_builds(text, mode)
                label = "same" if mode == "same" else "changed"
                result = compare(
                    self.read(label + "-4"), tests, dedup=label == "changed"
                )
                self.assertEqual(result["digest"], SUITES[label])
                with self.assertRaises(ValueError):
                    check_builds(text, "same" if mode != "same" else "changed")
                with self.assertRaises(ValueError):
                    check_builds(
                        text.replace(
                            "ACP_PHASE test ",
                            "   Compiling serde v1.0\nACP_PHASE test ",
                        ),
                        mode,
                    )

    def test_changed_cannot_pass_with_old_binaries_or_missing_test(self):
        native = self.read("changed-4")
        text = self.read("changed")
        with self.assertRaises(ValueError):
            compare(native, check_builds(self.read("same"), "same"), dedup=True)
        with self.assertRaises(ValueError):
            check_builds(
                re.sub(
                    r"Compiling terraphim-protocol-core ",
                    "Reused terraphim-protocol-core ",
                    text,
                ),
                "changed",
            )
        with self.assertRaises(ValueError):
            compare(native, text.replace("test dedup_conflict ... ok", ""), dedup=True)
