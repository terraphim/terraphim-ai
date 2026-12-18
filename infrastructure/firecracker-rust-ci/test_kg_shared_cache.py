"""Metadata-only selection tests plus a real Linux reflink/ext4 publication test."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import kg_shared_cache as shared

BINDING = "1" * 64
A = "a" * 40
B = "b" * 40


class SharedCacheTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        self.cache = self.root / "cache"
        self.cache.mkdir(mode=0o700)
        self.pointer = self.cache / "current.json"
        self.disk = self.cache / shared.SLOTS[0]
        self.saved = self.root / "checkpoint.ext4"

    def sparse(self, path):
        with path.open("xb") as stream:
            stream.truncate(4 << 30)
        path.chmod(0o400)

    def receipt(self):
        # This sparse file is not ext4. Selection must not run fsck or scan it.
        self.sparse(self.disk)
        record = shared._record(BINDING, A, self.disk)
        self.pointer.write_text(json.dumps(record))
        self.pointer.chmod(0o600)
        return record

    def test_seed_exact_and_changed_revision(self):
        self.assertEqual(shared.select(self.cache, BINDING, A), (None, "seed"))
        self.receipt()
        self.assertEqual(shared.select(self.cache, BINDING, A), (self.disk, "binary"))
        self.assertEqual(shared.select(self.cache, BINDING, B), (self.disk, "cache"))
        with self.assertRaises(ValueError):
            shared.select(self.cache, "2" * 64, A)

    def test_private_directory_and_keys_even_on_miss(self):
        alias = self.root / "alias"
        alias.symlink_to(self.cache)
        for folder, binding, revision in [
            (alias, BINDING, A),
            (self.cache, "", A),
            (self.cache, BINDING, "HEAD"),
        ]:
            with self.assertRaises(ValueError):
                shared.select(folder, binding, revision)
        self.cache.chmod(0o755)
        with self.assertRaises(ValueError):
            shared.select(self.cache, BINDING, A)

    def test_pointer_drift_and_missing_pointer(self):
        record = self.receipt()
        for key, value in [
            ("revision", B),
            ("disk", "../checkpoint.ext4"),
            ("identity", []),
            ("schema", "old"),
        ]:
            self.pointer.write_text(json.dumps({**record, key: value}))
            with self.assertRaises(ValueError):
                shared.select(self.cache, BINDING, B)
        self.pointer.unlink()
        with self.assertRaises(ValueError):
            shared.select(self.cache, BINDING, A)
        self.pointer.symlink_to(self.root / "missing")
        with self.assertRaises(ValueError):
            shared.select(self.cache, BINDING, A)

    def test_same_size_replacement_refused_on_select_and_publish(self):
        self.receipt()
        self.sparse(self.saved)
        self.disk.rename(self.root / "old")
        self.sparse(self.disk)
        with self.assertRaises(ValueError):
            shared.select(self.cache, BINDING, A)
        with self.assertRaises(ValueError):
            shared.publish(self.cache, BINDING, B, self.saved)

    def test_bad_source_preserves_current(self):
        self.receipt()
        self.saved.touch(mode=0o400)
        with self.assertRaises(ValueError):
            shared.publish(self.cache, BINDING, B, self.saved)
        self.saved.unlink()
        self.saved.symlink_to(self.disk)
        with self.assertRaises(ValueError):
            shared.publish(self.cache, BINDING, B, self.saved)
        self.assertEqual(shared.select(self.cache, BINDING, A), (self.disk, "binary"))

    @unittest.skipUnless(
        sys.platform == "linux", "Linux reflink and ext4 tools required"
    )
    def test_publish_rotate_and_reject_corrupt_ext4(self):
        if not all(
            Path("/usr/bin", tool).is_file() for tool in ("mkfs.ext4", "e2fsck")
        ):
            self.skipTest("missing e2fsprogs")
        probe = self.root / "probe"
        probe.write_bytes(b"reflink")
        if subprocess.run(
            ["/usr/bin/cp", "--reflink=always", probe, self.root / "copy"],
            capture_output=True,
        ).returncode:
            self.skipTest("filesystem lacks reflinks")
        self.sparse(self.saved)
        self.saved.chmod(0o600)
        subprocess.run(
            ["/usr/bin/mkfs.ext4", "-q", "-F", self.saved], check=True, timeout=60
        )
        self.saved.chmod(0o400)
        for revision in (A, B, A):
            shared.publish(self.cache, BINDING, revision, self.saved)
            disk, mode = shared.select(self.cache, BINDING, revision)
            self.assertEqual(mode, "binary")
            self.assertFalse(self.saved.samefile(disk))
            self.assertEqual(set(self.cache.iterdir()), {self.pointer, disk})
        self.saved.unlink()
        self.sparse(self.saved)
        with self.assertRaises(subprocess.CalledProcessError):
            shared.publish(self.cache, BINDING, B, self.saved)
        self.assertEqual(shared.select(self.cache, BINDING, A), (disk, "binary"))
        self.assertEqual(set(self.cache.iterdir()), {self.pointer, disk})
