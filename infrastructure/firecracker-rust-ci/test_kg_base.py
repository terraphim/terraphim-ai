import tempfile
import unittest
from pathlib import Path

from kg_base import CRATE, MiB, cached_disk, closure


class BaseTests(unittest.TestCase):
    def test_only_locked_reachable_versions(self):
        pkgs = [
            dict(name=CRATE, version="1", dependencies=["a 1", "b"]),
            dict(name="a", version="1"),
            dict(name="a", version="2"),
            dict(name="b", version="1", dependencies=["a 1"]),
        ]
        self.assertEqual(set(closure(pkgs)), {(CRATE, "1"), ("a", "1"), ("b", "1")})
        for bad in ("a", "missing"):
            pkgs[0]["dependencies"] = [bad]
            with self.assertRaises(ValueError):
                closure(pkgs)

    def test_cache_no_rebuild_or_silent_drift(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()

            def build(tmp, path):
                path.write_bytes(b"X" * MiB)

            disk, meta, hit = cached_disk("deps", "key", 1, build, cache=root)
            self.assertFalse(hit)
            self.assertEqual(disk.stat().st_mode & 0o777, 0o400)
            self.assertEqual(
                cached_disk("deps", "key", 1, None, cache=root), (disk, meta, True)
            )
            with self.assertRaisesRegex(ValueError, "inputs changed"):
                cached_disk("deps", "other", 1, None, cache=root)
            disk.chmod(0o600)
            disk.write_bytes(b"Y" * MiB)
            disk.chmod(0o400)
            with self.assertRaisesRegex(ValueError, "corrupted"):
                cached_disk("deps", "key", 1, None, cache=root)

    def test_failed_build_not_published(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory).resolve()

            def fail(tmp, path):
                path.touch()
                raise RuntimeError("incomplete")

            with self.assertRaises(RuntimeError):
                cached_disk("deps", "key", 1, fail, cache=root)
            self.assertEqual(list(root.iterdir()), [])
