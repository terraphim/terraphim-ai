"""Offline Zed admission checks with the real local pilot Git objects."""

import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import zed_source as source
import zed_trial

REPO = Path(
    os.environ.get("ZED_REPO", Path(__file__).resolve().parents[3] / "zed-offline")
)
PIN = "930eb894abe8d9ab4ec1e6da22bc16e41f163a7a"
PARENT = "9111ad35ecd96663f8a9ab95050143ce88cbadf7"
SEALED = "552302c3e3371983885d686d073469f032fa1330aee3d4d733bc7ecdb30fc25d"


class ZedSource(unittest.TestCase):
    def test_missing_objects_fail_closed(self):
        with tempfile.TemporaryDirectory() as folder:
            source._git(folder, "init", "--bare", "--quiet", "--template=")
            with self.assertRaises(subprocess.CalledProcessError):
                source.verify(folder)

    @unittest.skipUnless(REPO.is_dir(), "set ZED_REPO to the local Zed pilot")
    def test_exact_pilot_and_sealed_parent(self):
        self.assertEqual(source.REVISION, PIN)
        self.assertEqual(source.BLOB, "aecf96f5a1923656d35c4dc8aa03cb58ffa51ac9")
        self.assertEqual(
            source.WORKFLOW_SHA256,
            "25124b2ab5e30472d9f05075c3903020b527876a1f6160f17a604060931d2fbf",
        )
        self.assertEqual(zed_trial.REVISION, PARENT)
        self.assertEqual(zed_trial.INPUTS["src"], SEALED)
        self.assertEqual(source.verify(REPO), SEALED)

    @unittest.skipUnless(REPO.is_dir(), "set ZED_REPO to the local Zed pilot")
    def test_real_mismatches(self):
        earlier = "07924fbf7b6e297156ad41fe69f0c05ee4a9672c"
        with self.assertRaisesRegex(ValueError, "parent"):
            source._verify(REPO, PIN, earlier, SEALED)
        with self.assertRaisesRegex(ValueError, "workflow delta"):
            source._verify(REPO, PARENT, earlier, SEALED)
        with self.assertRaisesRegex(ValueError, "source mismatch"):
            source._verify(REPO, PIN, PARENT, "0" * 64)
