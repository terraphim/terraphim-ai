"""Regression checks from the two real KG pushes and R10 replay."""

import json
from pathlib import Path
import tempfile
import unittest

from kg_baked import baked_proof, fingerprint, LOCK, sha, VENDOR_DIGEST
import kg_baked
from kg_full_verify import ROOT_KEY, DEPS_KEY
from kg_test_reads import read_windows


class BakedTests(unittest.TestCase):
    def test_warm_receipt_only(self):
        # No disk paths exist here. Reuse must only read the bound audit JSON.
        receipt = {"root": {"key": ROOT_KEY}, "deps": {"key": DEPS_KEY}}
        binding = fingerprint([receipt, LOCK, sha(Path(kg_baked.__file__))])
        doc = dict(
            binding=binding,
            registry=370,
            git=1,
            vendor_digest=VENDOR_DIGEST,
            artifacts={".rlib": 299, ".rmeta": 520, ".so": 18, "vendor_entries": 371},
        )
        with tempfile.TemporaryDirectory() as directory:
            folder = Path(directory)
            with self.assertRaisesRegex(ValueError, "audit-full"):
                baked_proof(folder, receipt)
            self.assertFalse(list(folder.iterdir()))
            path = folder / f"baked-{binding}.json"
            path.write_text(json.dumps(doc))
            path.chmod(0o600)
            self.assertEqual(baked_proof(folder, receipt), doc)
            with self.assertRaisesRegex(ValueError, "audit-full"):
                baked_proof(folder, {**receipt, "kernel": [1, 2, 3, 4]})
            doc["artifacts"][".rlib"] -= 1
            path.write_text(json.dumps(doc))
            with self.assertRaisesRegex(ValueError, "invalid baked"):
                baked_proof(folder, receipt)

    def test_replay_57561_device_windows(self):
        # Observed vda/vdb deltas in bytes, normalized to start at zero.
        rows = [
            ("harness", "terraphim_codebase_eval-2016da7fb051a4e0", 0, 2908160),
            ("harness", "terraphim_kg_agents-bf30cce7bc13f3cd", 0, 1060864),
            ("harness", "terraphim_kg_linter-30d7ee67887ed4a6", 0, 1122304),
            ("harness", "terraphim_kg_linter-2764d9806ad21488", 0, 897024),
            ("harness", "basic-ff3789bc5f90a384", 1134592, 7385088),
            ("rustdoc", "terraphim_codebase_eval", 127971328, 30781440),
            ("rustdoc", "terraphim_kg_agents", 0, 65277952),
            ("rustdoc", "terraphim_kg_linter", 245760, 4071424),
        ]
        exes = [name for kind, name, *_ in rows if kind == "harness"]
        log = []
        a = b = 0
        for kind, name, root, work in rows:
            begin = f"{a} {b} 0"
            a += root // 512
            b += work // 512
            log.append(f"KG_SERIAL KG_TEST_READ {kind} {name} {begin} {a} {b} 0")
        log.append(
            f"KG_SERIAL KG_TEST_READ cargo test 0 0 0 {129384448 // 512} {137834496 // 512} 0"
        )
        data = read_windows("\n".join(log), exes)
        self.assertEqual(data["rustdoc"]["terraphim_codebase_eval"]["vda"], 127971328)
        log[0], log[1] = log[1], log[0]
        with self.assertRaisesRegex(ValueError, "overlapping"):
            read_windows("\n".join(log), exes)
