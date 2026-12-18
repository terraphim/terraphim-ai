"""Exercise actual kernel accounting, not simulated workload or provider data."""

import sys
import unittest
from pathlib import Path
from kg_pressure import delta, sample


@unittest.skipUnless(
    sys.platform == "linux"
    and Path("/sys/fs/cgroup/cgroup.controllers").is_file()
    and Path("/proc/pressure/cpu").is_file(),
    "requires Linux cgroup v2 and PSI",
)
class KernelAccounting(unittest.TestCase):
    def test_live_process_tree_counters(self):
        from kg_cpu_trial import process_io

        counts = process_io()
        self.assertEqual(
            set(counts), {"read_bytes", "write_bytes", "cancelled_write_bytes"}
        )
        self.assertTrue(all(value >= 0 for value in counts.values()))

    def test_live_interval(self):
        before = sample()
        after = sample()
        data = delta(before, after)
        self.assertGreater(data["elapsed_us"], 0)
        self.assertGreater(data["memory_peak_bytes"], 0)
        self.assertEqual(data["io_rbytes"] is None, data["io_wbytes"] is None)
        for key, value in data.items():
            if key not in ("io_rbytes", "io_wbytes") or value is not None:
                self.assertGreaterEqual(value, 0, key)
        with self.assertRaises(ValueError):
            delta(after, before)
