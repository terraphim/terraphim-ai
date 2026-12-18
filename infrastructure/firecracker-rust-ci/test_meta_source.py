"""Offline Meta admission checks with the real local pilot Git objects."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import meta_source as source
import small_trial

REPO = Path(
    os.environ.get("META_REPO", Path(__file__).resolve().parents[3] / "meta-safe")
)
PIN = "5df7fa2afa5a3f370306b13a39989ac1f032a87c"
PARENT = "426cb9f081bece059a878c3dbdff55c15b115078"
SEALED = "fb729d30cf4be7a62484b4c351d55e1c3c66f3b4989b2b4d80a6328659c950c6"


class MetaSource(unittest.TestCase):
    def test_missing_objects_fail_closed(self):
        with tempfile.TemporaryDirectory() as folder:
            source._git(folder, "init", "--bare", "--quiet", "--template=")
            with self.assertRaises(subprocess.CalledProcessError):
                source.verify(folder)

    @unittest.skipUnless(REPO.is_dir(), "set META_REPO to the local Meta pilot")
    def test_exact_pilot_and_sealed_parent(self):
        self.assertEqual(source.REVISION, PIN)
        self.assertEqual(source.BLOB, "c55776a860f9682291f6a42484d30819106acd87")
        self.assertEqual(small_trial.REVISIONS["meta"], PARENT)
        self.assertEqual(small_trial.INPUTS["meta"]["src"], SEALED)
        self.assertEqual(source.verify(REPO), SEALED)

    @unittest.skipUnless(REPO.is_dir(), "set META_REPO to the local Meta pilot")
    def test_real_mismatches(self):
        earlier = "c29bd74a11ab68e1c3cac8d1b57cc06d9ba028c0"
        with self.assertRaisesRegex(ValueError, "parent"):
            source._verify(REPO, PIN, earlier, SEALED)
        with self.assertRaisesRegex(ValueError, "workflow delta"):
            source._verify(REPO, PARENT, earlier, SEALED)
        with self.assertRaisesRegex(ValueError, "source mismatch"):
            source._verify(REPO, PIN, PARENT, "0" * 64)
