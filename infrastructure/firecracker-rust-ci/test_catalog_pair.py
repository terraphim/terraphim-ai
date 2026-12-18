"""Replay the real R25 native dispatch and automatic shadow job."""

import json
import os
from pathlib import Path
import unittest

from catalog_pair import verify_logs


@unittest.skipUnless(
    os.getenv("CATALOG_JOB_EVIDENCE"), "private provider logs required"
)
class CatalogPair(unittest.TestCase):
    def test_exact_boot_and_target_inventory(self):
        root = Path(os.environ["CATALOG_JOB_EVIDENCE"])
        expected = json.loads((root / "live-pair.json").read_text())
        native = (root / "57713.log").read_text()
        shadow = (root / "57709.log").read_text()
        guest = (root / "live-57709.log").read_text()
        job = expected["shadow"]
        result = verify_logs(native, shadow, guest, job)
        self.assertEqual(result, {k: expected[k] for k in result})
        for change in (
            (native, shadow, (root / "catalog-warm.log").read_text()),
            (native, shadow.replace('"tests":22', '"tests":21'), guest),
            (native.replace("embedded_catalog_parses", "wrong_case"), shadow, guest),
            (native, shadow, guest.replace("SMALL_CLEAN", "SMALL_ABORT")),
        ):
            with self.assertRaises(ValueError):
                verify_logs(*change, job)
