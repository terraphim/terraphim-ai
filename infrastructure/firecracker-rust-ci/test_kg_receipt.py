"""Warm-cache validation must use metadata, never the contents of the disks."""

import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest

from kg_workspace import ROOT_MB, WORK_MB, layer_proof, load_receipt


INPUTS = "a" * 64
ROOT = "b" * 64
DEPS = "c" * 64


class ReceiptTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cache = Path(tmp.name).resolve()
        self.path = self.cache / "receipt.json"
        self.root = self.cache / f"root-{ROOT}"
        self.deps = self.cache / f"deps-{DEPS}"
        self.receipt = {
            "schema": "kg-cache-v1",
            "inputs": INPUTS,
            "root": self.layer("root", ROOT, ROOT_MB),
            "deps": self.layer("deps", DEPS, WORK_MB),
            "kernel": [1, 2, 3, 4],
        }
        self.publish(self.receipt)

    def sparse(self, path, mb):
        # Extend the logical length only. No image builder, writes or disk hashes.
        with path.open("xb") as stream:
            stream.truncate(mb << 20)
        path.chmod(0o400)
        self.assertEqual(path.stat().st_blocks, 0)

    def layer(self, name, key, mb):
        folder = self.cache / f"{name}-{key}"
        folder.mkdir(mode=0o700)
        self.sparse(folder / "disk.ext4", mb)
        # Deliberately not the digest of a zero-filled image: the warm path must
        # trust the provisioned digest only while the recorded identity matches.
        meta = {"key": key, "sha256": "d" * 64, "size_mib": mb, "build": {}}
        manifest = folder / "manifest.json"
        manifest.write_text(json.dumps(meta), encoding="utf-8")
        manifest.chmod(0o600)
        proof = layer_proof(self.cache, name, key, mb)
        info = (folder / "disk.ext4").stat()
        self.assertEqual(proof["key"], key)
        self.assertEqual(proof["sha256"], meta["sha256"])
        self.assertEqual(
            proof["manifest"], hashlib.sha256(manifest.read_bytes()).hexdigest()
        )
        self.assertEqual(
            proof["identity"],
            [info.st_dev, info.st_ino, info.st_size, info.st_ctime_ns],
        )
        return proof

    def publish(self, receipt):
        self.path.write_text(json.dumps(receipt), encoding="utf-8")
        self.path.chmod(0o600)

    def test_reuse_private_receipt_with_sparse_layers(self):
        self.assertEqual((ROOT_MB, WORK_MB), (1536, 4096))
        expected = json.loads(self.path.read_text(encoding="utf-8"))
        for _ in range(2):
            self.assertEqual(load_receipt(self.path, INPUTS), expected)
        for folder in (self.root, self.deps):
            self.assertEqual((folder / "disk.ext4").stat().st_blocks, 0)

    def test_wrong_inputs_schema_or_missing_layer(self):
        with self.assertRaises(ValueError):
            load_receipt(self.path, "f" * 64)
        for field, value in (
            ("schema", "kg-cache-v2"),
            ("inputs", "a" * 63),
            ("kernel", [1, 2, 3]),
        ):
            with self.subTest(field=field):
                self.publish({**self.receipt, field: value})
                with self.assertRaises(ValueError):
                    load_receipt(self.path, INPUTS)
        for field in ("root", "deps"):
            with self.subTest(missing=field):
                self.publish({k: v for k, v in self.receipt.items() if k != field})
                with self.assertRaises(ValueError):
                    load_receipt(self.path, INPUTS)

    def test_reject_keys_before_path_lookup(self):
        for name in ("root", "deps"):
            for key in ("../outside", "A" * 64, "a" * 63, "f" * 65, "0" * 64 + "\n"):
                with self.subTest(name=name, key=key):
                    proof = {**self.receipt[name], "key": key}
                    self.publish({**self.receipt, name: proof})
                    # A filesystem lookup would raise FileNotFoundError instead.
                    with self.assertRaises(ValueError):
                        load_receipt(self.path, INPUTS)

    def test_manifest_byte_change_invalidates_receipt(self):
        manifest = self.root / "manifest.json"
        with manifest.open("a", encoding="utf-8") as stream:
            stream.write("\n")
        with self.assertRaises(ValueError):
            load_receipt(self.path, INPUTS)

    def test_same_size_new_inode_is_not_a_hit(self):
        disk = self.deps / "disk.ext4"
        disk.rename(self.deps / "old.ext4")
        self.sparse(disk, WORK_MB)
        with self.assertRaises(ValueError):
            load_receipt(self.path, INPUTS)

    def test_wrong_size_or_writable_disk_cannot_be_proven(self):
        disk = self.root / "disk.ext4"
        disk.chmod(0o600)
        with self.assertRaises(ValueError):
            layer_proof(self.cache, "root", ROOT, ROOT_MB)
        os.truncate(disk, (ROOT_MB - 1) << 20)
        disk.chmod(0o400)
        with self.assertRaises(ValueError):
            layer_proof(self.cache, "root", ROOT, ROOT_MB)

    def test_manifest_must_describe_the_requested_layer(self):
        path = self.deps / "manifest.json"
        original = json.loads(path.read_text(encoding="utf-8"))
        for field, value in (("key", ROOT), ("sha256", "BAD"), ("size_mib", ROOT_MB)):
            with self.subTest(field=field):
                path.write_text(
                    json.dumps({**original, field: value}), encoding="utf-8"
                )
                with self.assertRaises(ValueError):
                    layer_proof(self.cache, "deps", DEPS, WORK_MB)

    def test_unsafe_receipt(self):
        self.path.chmod(0o644)
        with self.assertRaises(ValueError):
            load_receipt(self.path, INPUTS)
        self.path.chmod(0o600)
        other = self.cache / "other.json"
        os.link(self.path, other)
        with self.assertRaises(ValueError):
            load_receipt(self.path, INPUTS)
        self.path.unlink()
        self.path.symlink_to(other)
        with self.assertRaises((ValueError, OSError)):
            load_receipt(self.path, INPUTS)

    def test_oversize_valid_json_is_refused(self):
        # Trailing whitespace keeps this valid JSON so only the size bound rejects it.
        with self.path.open("a", encoding="utf-8") as stream:
            stream.write(" " * (128 << 10))
        with self.assertRaises(ValueError):
            load_receipt(self.path, INPUTS)
