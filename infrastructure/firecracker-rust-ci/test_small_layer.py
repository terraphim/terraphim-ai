"""Opt-in checks on the actual changed-source bake, replay and native transcripts."""

import os
from pathlib import Path
import re
import unittest


@unittest.skipUnless(os.environ.get("SMALL_LAYER_DIR"), "requires SMALL_LAYER_DIR")
class SmallLayer(unittest.TestCase):
    def check_project(self, project, package, count, case, stale):
        import small_layer

        folder = Path(os.environ["SMALL_LAYER_DIR"]) / project
        bake = (folder / "bake.log").read_text(errors="replace")
        guest = (folder / "guest.log").read_text(errors="replace")
        native = (folder / "native.log").read_bytes().decode()

        cold = small_layer.inspect(project, bake, True)
        warm = small_layer.inspect(project, guest, False)
        self.assertGreater(cold["build_events"], 0)
        self.assertEqual(warm["build_events"], 0)
        self.assertNotEqual(cold["boot"], warm["boot"])
        for text, report, preparing in ((bake, cold, True), (guest, warm, False)):
            self.assertIn("SMALL_BOOT " + report["boot"], text.splitlines())
            phases = [name for name, _ in report["phases"]]
            self.assertEqual(phases, re.findall(r"^SMALL_PHASE (\w+) ", text, re.M))
            self.assertEqual(phases[-1], "done")
            for marker in ("SMALL_PHASE done", "SMALL_CLEAN"):
                with (
                    self.subTest(bake=preparing, missing=marker),
                    self.assertRaises(ValueError),
                ):
                    small_layer.inspect(project, text.replace(marker, "", 1), preparing)

        build = next(
            line
            for line in bake.splitlines()
            if line.strip().startswith(f"Compiling {package} ")
        )
        for label, text, preparing in (
            (
                "missing compilation",
                re.sub(r"(?m)^[ \t]*Compiling .*\n", "", bake),
                True,
            ),
            (
                "dependency",
                bake.replace(build, "   Compiling serde v1.0.0\n" + build, 1),
                True,
            ),
            (
                "wrong package",
                bake.replace(build, build.replace(package, "other-package"), 1),
                True,
            ),
            (
                "warm rebuild",
                guest.replace("SMALL_PHASE done", build + "\nSMALL_PHASE done", 1),
                False,
            ),
        ):
            with self.subTest(mutation=label), self.assertRaises(ValueError):
                small_layer.inspect(project, text, preparing)

        for text in (native, guest):
            self.assertIn(f"test {case} ... ok", text)
        result = small_layer.compare(project, native, guest)
        self.assertEqual(result["tests"], count)
        with self.assertRaises(ValueError):
            small_layer.compare(project, native, guest.replace(case, stale, 1))

    def test_catalog(self):
        self.check_project(
            "catalog",
            "terraphim-model-catalog",
            22,
            "catalog_has_twenty_seven_entries",
            "catalog_has_fifteen_entries",
        )

    def test_meta(self):
        self.check_project(
            "meta",
            "terraphim-meta-skill",
            29,
            "eval_rejects_nonfinite_and_out_of_range_min_pass",
            "missing_threshold_regression",
        )

    def test_real_provider_pairs_are_not_the_original_pilots(self):
        import json
        import catalog_pair
        import meta_pair

        for pair, runner in [(catalog_pair.PAIR, 53), (meta_pair.PAIR, 54)]:
            root = Path(os.environ["SMALL_LAYER_DIR"]) / pair.project / "live"
            expected = json.loads((root / "pair.json").read_text())
            for kind in ("native", "shadow"):
                run, job = json.loads((root / f"{kind}.json").read_text())
                shadow = kind == "shadow"
                args = (
                    run,
                    dict(total_count=1, jobs=[job]),
                    expected[kind]["run"],
                    runner if shadow else 31,
                )
                self.assertEqual(
                    pair.assignment(*args, shadow=shadow, layer=True), expected[kind]
                )
                with self.assertRaises(ValueError):
                    pair.assignment(*args, shadow=shadow)
            args = tuple(
                (root / f"{kind}.log").read_bytes().decode()
                for kind in ("native", "shadow", "guest")
            ) + (expected["shadow"],)
            actual = pair.verify_logs(*args, layer=True)
            self.assertEqual(actual, {k: expected[k] for k in actual})
            with self.assertRaises(ValueError):
                pair.verify_logs(*args)
