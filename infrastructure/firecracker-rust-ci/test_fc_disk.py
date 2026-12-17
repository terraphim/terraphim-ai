import json
from pathlib import Path
import tempfile
import unittest

from fc_disk import proof, verified_root


class ToolchainTests(unittest.TestCase):
    def setUp(self):
        folder = tempfile.TemporaryDirectory()
        self.addCleanup(folder.cleanup)
        self.base = Path(folder.name).resolve()
        self.root = self.base / "root.ext4"
        self.root.write_bytes(b"verified")
        self.root.chmod(0o400)
        self.script = self.base / "guest.sh"
        self.script.write_bytes(b"fixed")
        self.receipt = self.base / "identity.json"
        self.receipt.write_text(json.dumps(proof(self.root, self.script)))
        self.receipt.chmod(0o600)

    def test_warm_check_rejects_replaced_disk_even_with_same_bytes(self):
        self.assertEqual(verified_root(self.base, self.script)[0], self.root)
        other = self.base / "replacement"
        other.write_bytes(self.root.read_bytes())
        other.chmod(0o400)
        other.replace(self.root)
        with self.assertRaises(ValueError):
            verified_root(self.base, self.script)

    def test_never_reseal_on_script_change(self):
        raw = self.receipt.read_bytes()
        self.script.write_bytes(b"changed")
        with self.assertRaises(ValueError):
            verified_root(self.base, self.script)
        self.assertEqual(self.receipt.read_bytes(), raw)

    def test_refuse_public_receipt_or_writable_disk(self):
        self.receipt.chmod(0o644)
        with self.assertRaises(ValueError):
            verified_root(self.base, self.script)
        self.receipt.chmod(0o600)
        self.root.chmod(0o600)
        with self.assertRaises(ValueError):
            verified_root(self.base, self.script)
