"""Exercise the real private R24 bake transcript without copying it into Git."""

import os
import re
from pathlib import Path
import unittest

from core_bake import verify

TRAIN = "Running `/work/train/target/debug/train-check --train /work/train/release-train.toml --repo terraphim-core --workspace . --release`"


class MissingBake(unittest.TestCase):
    def test_no_inventory(self):
        for text in (
            "",
            "CORE_PHASE workspace 1.0\nCORE_PHASE automata 2.0\nCORE_PHASE done 3.0",
        ):
            with self.assertRaises(ValueError):
                verify(text)


@unittest.skipUnless(os.environ.get("CORE_BAKE_LOG"), "requires private CORE_BAKE_LOG")
class CoreBake(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.text = Path(os.environ["CORE_BAKE_LOG"]).read_text()
        cls.rows = [
            s for s in cls.text.splitlines() if s.strip().startswith("Executable ")
        ]

    def test_reference(self):
        self.assertEqual(len(self.rows), 59)
        self.assertIsNone(verify(self.text))
        self.assertIsNone(verify(self.text.replace("\n", "\r\n")))
        first, second = self.rows[:2]
        self.assertIsNone(
            verify(self.text.replace(first + "\n" + second, second + "\n" + first))
        )

    def test_every_executable_required_once(self):
        for row in self.rows:
            for replacement in (
                "",
                row + "\n" + row,
                row.replace("/work/target/", "/other/"),
            ):
                with self.subTest(row=row), self.assertRaises(ValueError):
                    verify(self.text.replace(row, replacement, 1))

    def test_same_target_different_feature_artifact(self):
        a, b = [row for row in self.rows if "deps/terraphim_automata-" in row]
        for old, new in ((a, b), (b, a)):
            with self.assertRaises(ValueError):
                verify(self.text.replace(old, new))
        renamed = re.sub(r"-[0-9a-f]{16}\)", "-0123456789abcdef)", a)
        self.assertIsNone(verify(self.text.replace(a, renamed)))
        with self.assertRaises(ValueError):
            verify(self.text.replace(a, renamed.replace("0123456789abcdef", "bad")))

    def test_train_check_only_during_train(self):
        quiet = "\n".join(
            line
            for line in self.text.splitlines()
            if not line.strip().startswith("Running `")
        )
        self.assertIsNone(
            verify(quiet.replace("CORE_PHASE fmt", TRAIN + "\nCORE_PHASE fmt"))
        )
        for marker in ("CORE_PHASE automata", "CORE_PHASE done", "CORE_CLEAN"):
            with self.assertRaises(ValueError):
                verify(quiet.replace(marker, TRAIN + "\n" + marker))

    def test_lane_boundaries_and_completion(self):
        for old, new in [
            ("CORE_PHASE automata", "CORE_PHASE workspace"),
            ("CORE_PHASE done", "CORE_PHASE other"),
            ("CORE_PHASE workspace", "CORE_PHASE workspace 1.00\nCORE_PHASE workspace"),
            ("Finished `test`", "Finished `dev`"),
            ("`test` profile [optimized]", "`test` profile [unoptimized]"),
            ("CORE_CLEAN", "CORE_ABORT"),
        ]:
            with self.subTest(old=old), self.assertRaises(ValueError):
                verify(self.text.replace(old, new, 1))

    def test_execution_and_failure_outside_and_inside_lanes(self):
        for row in (
            "Running tests/remote_loading.rs (target/debug/deps/remote_loading-abcd)",
            "running 0 tests",
            "test example ... ok",
            "test result: ok.",
            "Testing benchmark/1",
            "Success",
            "Doc-tests terraphim_types",
            "error: build failed",
            "FAILED",
            "failures:",
            "CORE_ABORT",
            "Executable malformed",
            "\x1b[32mRunning\x1b[0m tests/example.rs",
        ):
            for marker in (
                "CORE_PHASE fmt",
                "CORE_PHASE automata",
                "CORE_PHASE done",
                "CORE_CLEAN",
            ):
                with (
                    self.subTest(row=row, marker=marker),
                    self.assertRaises(ValueError),
                ):
                    verify(self.text.replace(marker, row + "\n" + marker))
