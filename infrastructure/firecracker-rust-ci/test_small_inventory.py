"""Inventory mutations of real R27 parent transcripts; no live runners needed."""

import os
from pathlib import Path
import unittest

from small_inventory import check
import small_layer

ROOT = Path(
    os.environ.get(
        "SMALL_LAYER_DIR",
        Path(__file__).resolve().parents[4]
        / "terraphim-ai/.docs/runner-checkpoints-r27",
    )
)


def logs(project):
    folder = ROOT / project
    return (folder / "guest.log").read_text(), (
        folder / "native.log"
    ).read_bytes().decode()


class SmallInventory(unittest.TestCase):
    def test_unknown_project(self):
        with self.assertRaises(ValueError):
            check("other", "", "")


@unittest.skipUnless(
    ROOT.is_dir(), "set SMALL_LAYER_DIR to the R27 transcript directory"
)
class RealInventory(unittest.TestCase):
    def test_unchanged_matches_original_digest(self):
        for project, count in (("catalog", 22), ("meta", 29)):
            with self.subTest(project=project):
                text, native = logs(project)
                result = check(project, text, native)
                self.assertEqual(result, small_layer.compare(project, native, text))
                self.assertEqual((result["tests"], result["ignored"]), (count, 0))
                with self.assertRaises(ValueError):
                    check(project, text, native + "\n")

    def test_only_passing_additions(self):
        # Both projects have a real empty unit-test harness. Grow that harness
        # without disturbing the existing cases or their Cargo target headers.
        for project, count in (("catalog", 22), ("meta", 29)):
            with self.subTest(project=project):
                text, native = logs(project)
                extra = text.replace(
                    "running 0 tests", "running 1 test\ntest extra ... ok", 1
                ).replace(
                    "0 passed; 0 failed; 0 ignored", "1 passed; 0 failed; 0 ignored", 1
                )
                result = check(project, extra, native)
                self.assertEqual((result["tests"], result["ignored"]), (count + 1, 0))
                self.assertNotEqual(
                    result["digest"], small_layer.PINS[project]["inventory"]
                )
                ignored = extra.replace(
                    "test extra ... ok", "test extra ... ignored"
                ).replace(
                    "ok. 1 passed; 0 failed; 0 ignored",
                    "ok. 0 passed; 0 failed; 1 ignored",
                    1,
                )
                with self.assertRaisesRegex(ValueError, "only additional passing"):
                    check(project, ignored, native)
                with self.assertRaises(ValueError):
                    check(
                        project,
                        extra.replace("test extra ... ok", "test extra ... FAILED"),
                        native,
                    )

    def test_preserve_case_target_and_empty_harness(self):
        text, native = logs("catalog")
        a = "catalog_has_twenty_seven_entries"
        b = "ambiguous_aliases_refuse_even_when_windows_agree"
        swapped = text.replace(a, "@swap@").replace(b, a).replace("@swap@", b)
        for changed in (
            swapped,
            text.replace(a, "different_name"),
            text.replace("unittests src/lib.rs", "unittests src/other.rs"),
        ):
            with self.assertRaisesRegex(ValueError, "target-qualified"):
                check("catalog", changed, native)

    def test_exact_doc_and_eval(self):
        for project, old, new in (
            (
                "catalog",
                "doc/terraphim_model_catalog/index.html",
                "doc/other/index.html",
            ),
            ("meta", '"passed": 5', '"passed": 4'),
            ("meta", '"pass": true', '"pass": 1'),
        ):
            text, native = logs(project)
            self.assertIn(old, text)
            with self.subTest(old=old), self.assertRaises(ValueError):
                check(project, text.replace(old, new, 1), native)
