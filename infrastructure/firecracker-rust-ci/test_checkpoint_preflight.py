import json
import os
import stat
import subprocess
import sys
import unittest
from dataclasses import FrozenInstanceError, replace
from pathlib import Path
from tempfile import TemporaryDirectory

from checkpoint_preflight import Usage, admit, parse_usage, status_lock, write_status

MiB = 1 << 20
GiB = 1 << 30
SCHEMA = "terraphim-checkpoint-probe-v1"
REPORT = """Overall:
    Device size:           1024208142336
    Device allocated:      1006121254912
    Device unallocated:      18086887424
    Device missing:                    0
    Device slack:                      0
    Used:                   833321463808
    Free (estimated):       182002552832 (min: 172959109120)
    Free (statfs, df):      182001504256
    Data ratio:                     1.00
    Metadata ratio:                 2.00
    Global reserve:            536870912 (used: 0)
    Multiple profiles:                no

Data,single: Size:973892222976, Used:809976557568 (83.17%)
Metadata,DUP: Size:16106127360, Used:11672322048 (72.47%)
System,DUP: Size:8388608, Used:131072 (1.56%)
"""


class UsageTests(unittest.TestCase):
    def test_actual_report_uses_conservative_free_and_logical_metadata(self):
        usage = parse_usage(REPORT)
        self.assertEqual(
            usage,
            Usage(
                free=172959109120,
                unallocated=18086887424,
                metadata_size=16106127360,
                metadata_used=11672322048,
                reserve_used=0,
            ),
        )
        with self.assertRaises(FrozenInstanceError):
            usage.free = 0
        self.assertEqual(
            parse_usage(REPORT.replace("182001504256", "160000000000")).free,
            160000000000,
        )

    def test_refuses_incomplete_duplicate_malformed_or_unknown_accounting(self):
        for old, new in (
            (" (min: 172959109120)", ""),
            ("    Free (statfs, df):      182001504256\n", ""),
            (
                "    Global reserve:",
                "    Global reserve: 536870912 (used: 0)\n    Global reserve:",
            ),
            ("18086887424", "-1"),
            ("11672322048", "unknown"),
            ("11672322048", "16106127361"),
            ("Data,single:", "Data,RAID1:"),
            ("Metadata,DUP:", "Metadata,single:"),
            ("                no", "                yes"),
        ):
            with self.subTest(old=old, new=new), self.assertRaises(ValueError):
                parse_usage(REPORT.replace(old, new))

    def test_admission_at_floors_and_one_byte_outside(self):
        peak = 8 * GiB
        usage = Usage(
            free=128 * GiB + peak,
            unallocated=8 * GiB,
            metadata_size=4 * GiB,
            metadata_used=GiB,
            reserve_used=0,
        )
        self.assertIsNone(admit(usage, peak))
        self.assertIsNone(admit(usage, 1))
        for changes, requested in (
            ({}, -1),
            ({}, 0),
            ({"free": usage.free + 1}, peak + 1),
            ({"free": usage.free - 1}, peak),
            ({"unallocated": usage.unallocated - 1}, peak),
            ({"metadata_used": usage.metadata_used + 1}, peak),
            ({"reserve_used": 1}, peak),
        ):
            with (
                self.subTest(changes=changes, peak=requested),
                self.assertRaises(ValueError),
            ):
                admit(replace(usage, **changes), requested)

    def test_observed_device_shortfall_despite_free_data(self):
        # linux-laptop-gpu, 2026-12-18: `df` still showed 155 GiB available.
        usage = Usage(163776065536, 4128243712, 17179869184, 11859476480, 0)
        with self.assertRaisesRegex(
            ValueError, "unallocated: 4128243712 bytes; need 8589934592"
        ):
            admit(usage, 8 * GiB)

    def test_metadata_growth_boundary_relative_to_baseline(self):
        baseline = parse_usage(REPORT)
        for growth in (256 * MiB - 1, 256 * MiB, 256 * MiB + 1):
            current = replace(baseline, metadata_used=baseline.metadata_used + growth)
            with self.subTest(growth=growth):
                if growth < 256 * MiB:
                    self.assertIsNone(admit(current, 16 * MiB, baseline))
                else:
                    with self.assertRaises(ValueError):
                        admit(current, 16 * MiB, baseline)


class ProbeTests(unittest.TestCase):
    def test_mount_guard(self):
        from checkpoint_preflight import check_mount

        check_mount("linux-laptop-gpu", 1000, "/home btrfs")
        for args in [
            ("other", 1000, "/home btrfs"),
            ("linux-laptop-gpu", 0, "/home btrfs"),
            ("linux-laptop-gpu", 1000, "/ btrfs"),
            ("linux-laptop-gpu", 1000, "/home ext4"),
        ]:
            with self.subTest(args=args), self.assertRaises(ValueError):
                check_mount(*args)

    @unittest.skipUnless(sys.platform == "linux", "requires GNU cp and Btrfs")
    def test_interruption_cleans_only_owned_scratch(self):
        from checkpoint_preflight import command, run_scratch

        if command("findmnt", "-n", "-o", "FSTYPE", "-T", Path.home()) != "btrfs":
            self.skipTest("requires Btrfs home")

        def interrupt():
            raise KeyboardInterrupt()

        with TemporaryDirectory(dir=Path.home()) as tmp:
            root = Path(tmp)
            neighbor = root / "untouched"
            neighbor.touch()
            state = {}
            with self.assertRaises(KeyboardInterrupt):
                run_scratch(root, interrupt, state)
            self.assertTrue(state["cleanup"])
            self.assertEqual(list(root.iterdir()), [neighbor])


class StatusTests(unittest.TestCase):
    def setUp(self):
        directory = TemporaryDirectory(dir=Path.home())
        self.addCleanup(directory.cleanup)
        self.path = Path(directory.name) / ".terraphim-checkpoint-probe.json"

    def test_contention_preserves_running_report_and_inode(self):
        contender = """
import sys
from pathlib import Path
from checkpoint_preflight import status_lock
try:
    with status_lock(Path(sys.argv[1])):
        sys.exit('second process acquired the lock')
except BlockingIOError:
    pass
"""
        with status_lock(self.path) as locked:
            inode = os.fstat(locked.fileno()).st_ino
            self.assertEqual(self.path.stat().st_ino, inode)
            self.assertEqual(stat.S_IMODE(self.path.stat().st_mode), 0o600)
            write_status(locked, {"status": "running"})
            before = self.path.read_bytes()
            self.assertEqual(json.loads(before)["schema"], SCHEMA)
            self.assertEqual(json.loads(before)["status"], "running")
            result = subprocess.run(
                [sys.executable, "-B", "-c", contender, str(self.path)],
                cwd=Path(__file__).resolve().parent,
                capture_output=True,
                text=True,
                timeout=5,
            )
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(self.path.read_bytes(), before)
        self.assertEqual(self.path.stat().st_ino, inode)

    def test_reuses_stale_running_status_after_failure(self):
        with self.assertRaisesRegex(RuntimeError, "probe failed"):
            with status_lock(self.path) as locked:
                inode = os.fstat(locked.fileno()).st_ino
                write_status(locked, {"status": "running", "detail": "x" * 128})
                raise RuntimeError("probe failed")
        with status_lock(self.path) as locked:
            self.assertEqual(os.fstat(locked.fileno()).st_ino, inode)
            write_status(locked, {"status": "ok"})
        final = json.loads(self.path.read_bytes())
        self.assertEqual((final["schema"], final["status"]), (SCHEMA, "ok"))
        self.assertNotIn("detail", final)
        self.assertEqual(self.path.stat().st_ino, inode)

    def test_refuses_unrelated_file_without_changing_it(self):
        for data in (b"keep me", b'{"status":"running","schema":"another-tool"}'):
            with self.subTest(data=data):
                self.path.write_bytes(data)
                self.path.chmod(0o600)
                with self.assertRaises((OSError, ValueError)), status_lock(self.path):
                    self.fail("accepted unrelated status")
                self.assertEqual(self.path.read_bytes(), data)

    def test_refuses_links_and_unsafe_mode_even_with_valid_contents(self):
        target = self.path.with_name("existing.json")
        with status_lock(target) as locked:
            write_status(locked, {"status": "running"})
        before = target.read_bytes()
        for kind in ("symlink", "hardlink", "mode"):
            with self.subTest(kind=kind):
                if kind == "symlink":
                    self.path.symlink_to(target)
                elif kind == "hardlink":
                    os.link(target, self.path)
                else:
                    self.path.write_bytes(before)
                    self.path.chmod(0o644)
                with self.assertRaises((OSError, ValueError)), status_lock(self.path):
                    self.fail("accepted unsafe status path")
                self.assertEqual(self.path.read_bytes(), before)
                self.assertEqual(target.read_bytes(), before)
                self.path.unlink()


if __name__ == "__main__":
    unittest.main()
