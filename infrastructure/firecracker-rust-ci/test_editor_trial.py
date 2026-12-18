"""R31: reject incomplete offline compilation and replay evidence."""

import hashlib
import unittest
from contextlib import chdir
from pathlib import Path
import shutil
import sys
import subprocess
import tempfile

import editor_trial as trial
from test_editor_suite import EXPECTED, ROOT


@unittest.skipUnless((ROOT / "native.log").is_file(), "requires R31 native.log")
class EditorTrial(unittest.TestCase):
    def test_wasm_targets(self):
        raw = (ROOT / "native.log").read_bytes()
        self.assertEqual(hashlib.sha256(raw).hexdigest(), trial.NATIVE)
        native = raw.decode()
        self.assertEqual(len(trial.wasm(native)), 70)
        marker = "Executable tests/web.rs"
        self.assertIn(marker, native)
        for new in (
            "missing",
            "Executable tests/web_shortcuts.rs",
            "Executable tests/renamed.rs",
        ):
            with self.subTest(new=new), self.assertRaises(ValueError):
                trial.compare(native, native.replace(marker, new))

    @unittest.skipUnless((ROOT / "guest.log").is_file(), "requires R31 guest.log")
    def test_sealed_and_warm(self):
        bake = (ROOT / "bake.log").read_text()
        guest = (ROOT / "guest.log").read_text()
        native = (ROOT / "native.log").read_text()
        cold = trial.evidence(bake, True)
        warm = trial.evidence(guest, False)
        self.assertNotEqual(cold["boot"], warm["boot"])
        self.assertGreater(cold["build_events"], 0)
        self.assertEqual(warm["build_events"], 0)
        self.assertEqual(trial.compare(native, guest), EXPECTED)
        for text, is_bake, old, new in [
            (bake, True, "Compiling terraphim_lab ", "Compiling other "),
            (guest, False, "EDITOR_CLEAN", "EDITOR_ABORT"),
            (guest, False, "EDITOR_PHASE wasm", "EDITOR_PHASE test"),
            (
                guest,
                False,
                "EDITOR_CLEAN",
                "   Compiling terraphim_lab v3.0.0\nEDITOR_CLEAN",
            ),
        ]:
            with self.subTest(old=old):
                self.assertIn(old, text)
                with self.assertRaises(ValueError):
                    trial.evidence(text.replace(old, new), is_bake)


class Staging(unittest.TestCase):
    def test_default_reflink(self):
        self.assertEqual(trial.core._copy_mode(False), "--reflink=always")
        for lane in ("zed", "meta", "catalog", None):
            with (
                self.subTest(lane=lane),
                self.assertRaisesRegex(ValueError, "scratch lane"),
            ):
                trial.core.run_candidate(
                    True, None, None, None, None, None, None, marker=lane, scratch=True
                )

    @unittest.skipUnless(sys.platform == "linux", "Linux filesystem check")
    def test_scratch_boundary(self):
        with tempfile.TemporaryDirectory(dir=Path.cwd()) as tmp, chdir(tmp):
            if (
                subprocess.check_output(
                    ["/usr/bin/stat", "-f", "-c", "%T", "."], text=True
                ).strip()
                != "tmpfs"
            ):
                with self.assertRaisesRegex(ValueError, "tmpfs"):
                    trial.core._copy_mode(True)
            Path(tmp).chmod(0o755)
            with self.assertRaisesRegex(ValueError, "unsafe directory"):
                trial.core._copy_mode(True)

    def test_member_policy(self):
        source = Path(__file__).resolve().parents[3] / "editor-offline"
        if not (source / "Cargo.lock").is_file():
            self.skipTest("requires Editor worktree")
        with tempfile.TemporaryDirectory() as tmp:
            src = Path(tmp)
            for rel in [
                Path("Cargo.lock"),
                Path("Cargo.toml"),
                *(Path("crates") / m / "Cargo.toml" for m in trial.MEMBERS),
            ]:
                (src / rel).parent.mkdir(parents=True, exist_ok=True)
                shutil.copyfile(source / rel, src / rel)
            trial.policy(src)
            for member in trial.MEMBERS:
                manifest = src / "crates" / member / "Cargo.toml"
                original = manifest.read_text()
                manifest.write_text(original.replace('"forbid"', '"allow"'))
                with self.assertRaisesRegex(ValueError, "unsafe Rust"):
                    trial.policy(src)
                manifest.write_text(original)
