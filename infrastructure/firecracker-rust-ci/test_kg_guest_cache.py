"""Replay the first 57561 API trial's observed drive counters."""

import tempfile
import json
import unittest
from pathlib import Path
from kg_guest_cache import cache_counts, drive_metrics


class GuestCacheTests(unittest.TestCase):
    def test_firecracker_170_seed(self):
        # d0 root, d1 work, d2 source; writes were all on the work drive.
        readings = [
            ("boot", 5803008, 156672, 21504, 5981184, 4096),
            ("build", 250003456, 582103040, 272384, 832378880, 2244608),
            ("resume", 86016, 156672, 0, 242688, 66281472),
            ("test", 10178560, 137834496, 0, 148013056, 0),
        ]
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp)
            log = ""
            with (folder / "metrics.jsonl").open("wb") as stream:
                for phase, root, work, source, total, writes in readings:
                    sample = {
                        k: dict(
                            read_bytes=n,
                            write_bytes=writes if k in ("block_d1", "block") else 0,
                        )
                        for k, n in zip(
                            ("block_d0", "block_d1", "block_d2", "block"),
                            (root, work, source, total),
                            strict=True,
                        )
                    }
                    stream.write(json.dumps(sample).encode() + b"\n")
                    log += f"KG_METRICS {phase} {stream.tell()}\n"
            result = drive_metrics(folder, log)
            self.assertEqual(result["build"]["block_d1"]["read_bytes"], 582103040)
            self.assertEqual(result["resume"]["block"]["write_bytes"], 66281472)
            with self.assertRaises(ValueError):
                drive_metrics(folder, log, imported=True)
            with self.assertRaises(ValueError):
                drive_metrics(folder, log.split("KG_METRICS test")[0])

    def test_imported_mbx_statistics(self):
        # 57561 guest cache import: build and test report cumulative totals.
        counters = dict(hits=14, misses=0, bypasses=14, unconsulted=14)
        row = json.dumps(
            dict(
                cache=dict(managed_targets=0),
                savings=dict(automatically_pruned_bytes=0, compilations=counters),
            )
        )
        log = "KG_SERIAL KG_CACHE_IMPORTED\n" + (
            f"KG_SERIAL KG_MBX_BEGIN\nKG_SERIAL {row}\nKG_SERIAL KG_MBX_END\n" * 2
        )
        self.assertEqual(cache_counts(log, True), [counters, counters])
        with self.assertRaises(ValueError):
            cache_counts(log, False)
