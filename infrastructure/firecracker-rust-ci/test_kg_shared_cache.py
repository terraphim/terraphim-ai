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
C = "c" * 40
D = "d" * 40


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

    def history(self):
        current = self.receipt()
        entries = []
        for slot, revision in zip(shared.HISTORY, (B, C)):
            disk = self.cache / slot
            self.sparse(disk)
            entries.append(shared._record(BINDING, revision, disk))
        sidecar = self.cache / shared.INDEX[current["disk"]]
        shared._replace_json(sidecar, shared._index(current, entries))
        return sidecar, entries

    def test_previous_exact_and_current_fallback(self):
        _, entries = self.history()
        pointer = self.pointer.read_bytes()
        for record in entries:
            self.assertEqual(
                shared.select(self.cache, BINDING, record["revision"]),
                (self.cache / record["disk"], "binary"),
            )
        self.assertEqual(shared.select(self.cache, BINDING, D), (self.disk, "cache"))
        self.assertEqual(self.pointer.read_bytes(), pointer)

    def test_uncommitted_history_invisible(self):
        self.history()
        staged = self.cache / shared.SLOTS[1]
        self.sparse(staged)
        candidate = shared._record(BINDING, D, staged)
        shared._replace_json(
            self.cache / shared.INDEX[staged.name], shared._index(candidate, [])
        )
        self.assertEqual(shared.select(self.cache, BINDING, D), (self.disk, "cache"))
        self.assertEqual(shared.select(self.cache, BINDING, C)[1], "binary")

    def test_history_drift_blocks_current_and_publication(self):
        _, entries = self.history()
        disk = self.cache / entries[1]["disk"]
        disk.rename(self.root / "old")
        self.sparse(disk)
        self.sparse(self.saved)
        for revision in (A, B, C, D):
            with self.assertRaises(ValueError):
                shared.select(self.cache, BINDING, revision)
        with self.assertRaises(ValueError):
            shared.publish(self.cache, BINDING, D, self.saved)
        self.assertTrue(disk.exists())

    def test_missing_misbound_and_duplicate_history_refused(self):
        sidecar, entries = self.history()
        current = json.loads(self.pointer.read_text())
        for index in (
            shared._index(entries[0], entries),
            shared._index(current, entries * 2),
            shared._index(current, [entries[0]] * 2),
        ):
            shared._replace_json(sidecar, index)
            with self.assertRaises(ValueError):
                shared.select(self.cache, BINDING, A)
        sidecar.unlink()
        with self.assertRaises(ValueError):
            shared.select(self.cache, BINDING, A)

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
        recent = []
        for revision in (A, B, C, B, B, D, A):
            shared.publish(self.cache, BINDING, revision, self.saved)
            disk, mode = shared.select(self.cache, BINDING, revision)
            self.assertEqual(mode, "binary")
            self.assertFalse(self.saved.samefile(disk))
            recent = [revision, *(r for r in recent if r != revision)][:3]
            for key in (A, B, C, D):
                path, mode = shared.select(self.cache, BINDING, key)
                if key in recent:
                    self.assertEqual(mode, "binary")
                    self.assertEqual(path.stat().st_mode, 0o100400)
                else:
                    self.assertEqual((path, mode), (disk, "cache"))
            self.assertEqual(len(list(self.cache.iterdir())), len(recent) + 2)
            self.assertEqual(
                json.loads(self.pointer.read_text()),
                shared._record(BINDING, revision, disk),
            )
            if len(recent) == 1:
                # Reproduce an old v1 generation with no sidecar before upgrading.
                (self.cache / shared.INDEX[disk.name]).unlink()
                self.assertEqual(
                    shared.select(self.cache, BINDING, A), (disk, "binary")
                )
        before = set(self.cache.iterdir())
        self.saved.unlink()
        self.sparse(self.saved)
        with self.assertRaises(subprocess.CalledProcessError):
            shared.publish(self.cache, BINDING, B, self.saved)
        self.assertEqual(shared.select(self.cache, BINDING, A), (disk, "binary"))
        self.assertEqual(set(self.cache.iterdir()), before)
