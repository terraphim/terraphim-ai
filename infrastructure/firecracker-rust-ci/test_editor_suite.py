"""R31 editor inventory controls using private Cargo transcripts, never canned logs."""

import os
from pathlib import Path
import re
import unittest

import editor_suite

ROOT = Path(
    os.environ.get(
        "EDITOR_EVIDENCE_DIR",
        Path(__file__).resolve().parents[4]
        / "terraphim-ai/.docs/runner-checkpoints-r31",
    )
)
EXPECTED = dict(
    passed=684,
    ignored=0,
    harnesses=108,
    digest="ee72420cbc2a3d49f48136fbe8d098497a9f465da5d51d8e0a599959e2b3979f",
)
FIRST = "indicators_fixture_matches_its_golden_file"
SECOND = "native_shared_browser_scenario"


@unittest.skipUnless((ROOT / "native.log").is_file(), "requires R31 native.log")
class EditorSuite(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = (ROOT / "native.log").read_text()

    def block(self, text, target):
        start = text.index(target)
        start = text.rfind("\n", 0, start) + 1
        end = text.index("\n", text.index("test result:", start)) + 1
        return text[start:end]

    def reject(self, text, old, new):
        self.assertIn(old, text)
        bad = text.replace(old, new, 1)
        self.assertNotEqual(text, bad)
        with self.assertRaises(ValueError):
            editor_suite.compare(self.native, bad)

    def test_native_inventory_and_benign_variations(self):
        self.assertEqual(editor_suite.compare(self.native, self.native), EXPECTED)
        # Cargo's output location, executable hash and parallel completion order vary.
        lines = self.native.splitlines()
        cases = [
            i for i, line in enumerate(lines) if line.startswith("test document::")
        ]
        i, j = cases[:2]
        lines[i], lines[j] = lines[j], lines[i]
        other = re.sub(
            r"\([^()\n]*/deps/([\w-]+)-[0-9a-f]{16}\)",
            r"(/work/target/debug/deps/\1-abcdef0123456789)",
            "\n".join(lines),
        )
        self.assertIn(
            "/work/target/debug/deps/terraphim_editor-abcdef0123456789", other
        )
        self.assertEqual(editor_suite.compare(self.native, other), EXPECTED)

    def check_identity(self, text):
        # Same passing totals, even the same global case set, but different owners.
        self.assertEqual(text.count(FIRST), 1)
        self.assertEqual(text.count(SECOND), 1)
        swapped = (
            text.replace(FIRST, "__swap__")
            .replace(SECOND, FIRST)
            .replace("__swap__", SECOND)
        )
        with self.assertRaises(ValueError):
            editor_suite.compare(self.native, swapped)
        for old, new in (
            (FIRST, "different_golden_file"),
            ("Running tests/word_count.rs", "Running tests/other.rs"),
            ("Doc-tests terraphim_lab", "Doc-tests terraphim_other"),
            ("article::article_for (line 20)", "article::article_for (line 21)"),
            ("Running unittests src/lib.rs", "Running unittests src/main.rs"),
        ):
            with self.subTest(old=old):
                self.reject(text, old, new)
        for target in ("Running tests/web.rs", "Doc-tests terraphim_editor"):
            with self.subTest(target=target):
                empty = self.block(text, target)
                self.assertIn("running 0 tests", empty)
                self.reject(text, empty, "")
                self.reject(text, empty, empty + empty)
        single = self.block(text, "Running tests/indicators_fixture.rs")
        ignored = single.replace(" ... ok", " ... ignored, disabled").replace(
            "1 passed; 0 failed; 0 ignored", "0 passed; 0 failed; 1 ignored"
        )
        self.reject(text, single, ignored)

    def test_native_identity_controls(self):
        self.check_identity(self.native)

    def test_reject_malformed_even_on_both_sides(self):
        text = self.native
        single = self.block(text, "Running tests/indicators_fixture.rs")
        case = f"test {FIRST} ... ok"
        duplicate = (
            single.replace("running 1 test", "running 2 tests")
            .replace(case, case + "\n" + case)
            .replace("1 passed", "2 passed")
        )
        for old, new in (
            (single, duplicate),
            (case, case.replace("ok", "FAILED")),
            (case, ""),
            (case, "EDITOR_ABORT\n" + case),
            (case, "error: test failed\n" + case),
            ("running 110 tests", "running 109 tests"),
            ("110 passed", "109 passed"),
            ("0 filtered out", "1 filtered out"),
            ("0 failed", "1 failed"),
            ("EDITOR_PHASE wasm", "EDITOR_PHASE done"),
            ("EDITOR_PHASE test", "EDITOR_PHASE test 1 2\nEDITOR_PHASE test"),
        ):
            with self.subTest(control=old[:35], change=new[:35]):
                self.assertIn(old, text)
                bad = text.replace(old, new, 1)
                with self.assertRaises(ValueError):
                    editor_suite.compare(bad, bad)

    @unittest.skipUnless((ROOT / "guest.log").is_file(), "requires R31 guest.log")
    def test_actual_guest(self):
        guest = (ROOT / "guest.log").read_text()
        self.assertEqual(editor_suite.compare(self.native, guest), EXPECTED)
        self.check_identity(guest)


@unittest.skipUnless(
    (ROOT / "browser-all.log").is_file(), "requires R31 browser-all.log"
)
class Browser(unittest.TestCase):
    def test_real_headless_summary(self):
        text = (ROOT / "browser-all.log").read_text()
        self.assertEqual(editor_suite.browser(text), dict(binaries=59, passed=181))
        for old, new in [
            ("web_bench: ok", "web_bench: SKIPPED"),
            ("web_shortcuts:", "web_other:"),
            ("4 passed;", "3 passed;"),
            ("0 ignored;", "1 ignored;"),
        ]:
            with self.subTest(old=old):
                self.assertIn(old, text)
                with self.assertRaises(ValueError):
                    editor_suite.browser(text.replace(old, new))
