"""Local geometry, immutable receipt, phase and real-process witness checks."""

import hashlib
import json
import signal
from pathlib import Path
import shutil
import subprocess
import tempfile
from types import SimpleNamespace
import unittest

import kg_parallel as p
import kg_shared_cache as cache


class ParallelTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.tmp = Path(tmp.name).resolve()

    def test_unchanged_scratch_cap(self):
        self.assertEqual(p.scratch_peak(4096, 3584), 8000 * p.MIB)
        for sizes in [(4096, 4096), (4096, 0), (3000, 3584)]:
            with self.subTest(sizes=sizes), self.assertRaises(ValueError):
                p.scratch_peak(*sizes)

    def test_retained_exact_only(self):
        store = self.tmp
        binding, revision = "b" * 64, "a" * 40
        with self.assertRaisesRegex(ValueError, "exact retained"):
            p.retained(store, binding, revision)
        disk = store / cache.SLOTS[0]
        with disk.open("xb") as f:
            f.truncate(4096 * p.MIB)
        disk.chmod(0o400)
        pointer = store / "current.json"
        pointer.write_text(json.dumps(cache._record(binding, revision, disk)))
        pointer.chmod(0o600)
        self.assertEqual(p.retained(store, binding, revision)[1], disk)
        with self.assertRaisesRegex(ValueError, "exact retained"):
            p.retained(store, binding, "c" * 40)
        disk.chmod(0o600)
        with self.assertRaises(ValueError):
            p.retained(store, binding, revision)

    def test_ext4_shrink_and_readback(self):
        paths = "/usr/bin:/usr/sbin:/sbin:/opt/homebrew/opt/e2fsprogs/sbin"
        tools = ["mkfs.ext4", "debugfs", "e2fsck", "resize2fs", "dumpe2fs"]
        if not all(shutil.which(t, path=paths) for t in tools):
            self.skipTest("requires e2fsprogs")
        image = self.tmp / "live.ext4"
        with image.open("xb") as stream:
            stream.truncate(64 * p.MIB)
        image.chmod(0o600)
        tree = self.tmp / "src"
        tree.mkdir()
        (tree / "probe").write_bytes(b"preserved")
        subprocess.run(
            [shutil.which("mkfs.ext4", path=paths), "-q", "-F", "-d", tree, image],
            check=True,
        )
        p.shrink(image, 32, tool_path=paths)
        self.assertEqual(image.stat().st_size, 32 * p.MIB)
        result = subprocess.run(
            [shutil.which("debugfs", path=paths), "-R", "cat /probe", image],
            capture_output=True,
            check=True,
        )
        self.assertEqual(result.stdout, b"preserved")
        image.chmod(0o400)
        with self.assertRaisesRegex(ValueError, "unsafe shrink"):
            p.shrink(image, 16, tool_path=paths)

    def test_binary_pin_rejects_drift(self):
        binary = self.tmp / "binary"
        binary.write_bytes(b"verified")
        expected = hashlib.sha256(b"verified").hexdigest()
        identity = p.pinned_binary(binary, expected)
        other = self.tmp / "replacement"
        other.write_bytes(b"verified")
        other.replace(binary)
        self.assertNotEqual(identity, p.executable_identity(binary.stat()))
        binary.write_bytes(b"tampered")
        with self.assertRaisesRegex(ValueError, "Firecracker digest"):
            p.pinned_binary(binary, expected)

    def test_interrupt_deferred_during_ownership_and_cleanup(self):
        previous = signal.getsignal(signal.SIGTERM)
        cleanup = []
        with self.assertRaises(SystemExit) as caught:
            with p.cancellation() as check:
                signal.raise_signal(signal.SIGTERM)
                try:
                    check()
                finally:
                    signal.raise_signal(signal.SIGINT)
                    cleanup.append("finished")
        self.assertEqual(cleanup, ["finished"])
        self.assertEqual(caught.exception.code, 128 + signal.SIGTERM)
        self.assertEqual(signal.getsignal(signal.SIGTERM), previous)

    def test_missing_guest_chain_refused(self):
        with self.assertRaisesRegex(ValueError, "guest phase chain"):
            p.guest_report("KG_READY\nKG_STOPPED\n", "a" * 40, [*p.PHASES, "stop"])

    @unittest.skipUnless(Path("/proc/self/exe").exists(), "requires Linux procfs")
    def test_real_overlap_requires_two_live_distinct_cwds(self):
        binary = Path(shutil.which("sleep"))
        identity = p.executable_identity(binary.stat())
        with tempfile.TemporaryDirectory(dir=self.tmp) as second:
            owners = []
            try:
                for path in [self.tmp, Path(second)]:
                    child = subprocess.Popen([binary, "20"], cwd=path)
                    owners.append(SimpleNamespace(proc=child, folder=path))
                self.assertEqual(
                    [r["pid"] for r in p.overlap(owners, identity)],
                    [o.proc.pid for o in owners],
                )
                with self.assertRaises(ValueError):
                    p.overlap([owners[0], owners[0]], identity)
                owners[1].folder = self.tmp
                with self.assertRaises(ValueError):
                    p.overlap(owners, identity)
                owners[0].proc.terminate()
                owners[0].proc.wait(timeout=3)
                with self.assertRaises(ValueError):
                    p.overlap(owners, identity)
            finally:
                for o in owners:
                    o.proc.kill()
                    o.proc.wait(timeout=3)


if __name__ == "__main__":
    unittest.main()
