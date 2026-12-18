"""Opt in with SMALL_EVIDENCE_DIR containing Catalog bake and guest logs."""

import os
from pathlib import Path
import unittest
import tempfile

from small_trial import evidence, policy


class Policy(unittest.TestCase):
    def test_catalog_policy(self):
        repo = Path(__file__).resolve().parents[3] / "catalog-shadow"
        if not (repo / "Cargo.lock").is_file():
            self.skipTest("requires pinned Catalog pilot")
        policy(repo)
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp)
            manifest = (repo / "Cargo.toml").read_text()
            lock = (repo / "Cargo.lock").read_text()
            (src / "Cargo.toml").write_text(manifest)
            (src / "Cargo.lock").write_text(
                lock.replace('name = "serde"', 'name = "ring"')
            )
            with self.assertRaisesRegex(ValueError, "ring dependency"):
                policy(src)
            (src / "Cargo.lock").write_text(lock)
            (src / "Cargo.toml").write_text(manifest.replace('"forbid"', '"allow"'))
            with self.assertRaisesRegex(ValueError, "unsafe Rust"):
                policy(src)


PHASES = {
    "meta": ["fmt", "clippy", "build", "test", "eval", "done"],
    "catalog": ["fmt", "clippy", "test", "doc", "done"],
}


@unittest.skipUnless(
    os.environ.get("SMALL_EVIDENCE_DIR"), "requires SMALL_EVIDENCE_DIR"
)
class SmallTrial(unittest.TestCase):
    def check_log(self, name, *, bake):
        stage = "bake" if bake else "guest"
        path = Path(os.environ["SMALL_EVIDENCE_DIR"]) / f"{name}-{stage}.log"
        text = path.read_text(errors="replace")
        report = evidence(name, text, bake)
        self.assertEqual([p for p, _ in report["phases"]], PHASES[name])
        lines = text.splitlines()
        self.assertIn("SMALL_BOOT " + report["boot"], lines)
        self.assertEqual(lines.count("SMALL_CLEAN"), 1)

        # Reorder two real markers without changing their counts; separately
        # drop the project-specific doc/eval marker and require rejection.
        i, j = (
            next(
                i
                for i, line in enumerate(lines)
                if line.startswith("SMALL_PHASE " + phase + " ")
            )
            for phase in PHASES[name][-3:-1]
        )
        swapped = lines.copy()
        swapped[i], swapped[j] = swapped[j], swapped[i]
        for change in (swapped, lines[:j] + lines[j + 1 :]):
            with self.assertRaisesRegex(ValueError, "incomplete"):
                evidence(name, "\n".join(change), bake)

        if bake:
            self.assertGreater(report["build_events"], 0)
            with self.assertRaisesRegex(ValueError, "missing prebuilt targets"):
                evidence(name, text.replace("Executable ", ""), True)
        else:
            self.assertEqual(report["build_events"], 0)
            for action in ("Checking", "Compiling", "Documenting"):
                with (
                    self.subTest(action=action),
                    self.assertRaisesRegex(ValueError, "warm rebuild"),
                ):
                    evidence(
                        name,
                        "\n".join(
                            lines[:j] + [f"   {action} serde v1.0.0"] + lines[j:]
                        ),
                        False,
                    )

    def test_catalog_bake(self):
        self.check_log("catalog", bake=True)

    def test_catalog_guest(self):
        self.check_log("catalog", bake=False)

    def test_meta_bake(self):
        self.check_log("meta", bake=True)

    def test_meta_guest(self):
        self.check_log("meta", bake=False)
