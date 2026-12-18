"""Offline retention tests using the real index, lock and sparse disk machinery."""

from configparser import ConfigParser
import json
import os
from pathlib import Path
import tempfile
import unittest

import acp_generation as g
import acp_retention as r
from checkpoint_preflight import STATUS_SCHEMA, status_lock


class RetentionTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name).resolve()
        self.lock = self.base / "probe.json"
        self.lock.write_text(json.dumps(dict(schema=STATUS_SCHEMA)))
        self.lock.chmod(0o600)
        self.store = self.base / "generations"
        self.workspace = self.base / "workspaces"

    def publish(self, name, store=None):
        store = store or self.store
        store.mkdir(mode=0o700, exist_ok=True)
        disk = self.base / "pending"
        disk.touch()
        os.truncate(disk, g.SIZE)
        disk.chmod(0o400)
        return g._publish(store, g._history(store), name * 64, disk, "f" * 64)

    def run_gc(self, free, apply=True):
        return r.collect(self.base, self.lock, lambda: free, apply=apply)

    def test_noop_absent_single_and_threshold(self):
        self.run_gc(1)
        self.assertFalse(self.store.exists())
        first = self.publish("a")
        self.run_gc(1)
        self.assertTrue(first.exists())
        self.publish("b")
        self.run_gc(140 << 30)
        self.assertEqual(len(g._history(self.store)), 2)
        self.run_gc((140 << 30) - 1)
        self.assertFalse(first.exists())

    def test_dry_run_preserves_status_and_index(self):
        self.publish("a")
        self.publish("b")
        index = self.store / "current.json"
        before = self.lock.read_bytes(), index.read_bytes(), index.stat().st_ino
        report = self.run_gc(1, apply=False)
        self.assertEqual(report["stores"]["generations"]["action"], "would_prune")
        self.assertEqual(
            before, (self.lock.read_bytes(), index.read_bytes(), index.stat().st_ino)
        )
        self.assertEqual(len(g._history(self.store)), 2)

    def test_last_used_wins_independently_in_both_stores(self):
        first = self.publish("a")
        second = self.publish("b")
        g._reuse(self.store, "a" * 64)
        third = self.publish("c", self.workspace)
        fourth = self.publish("d", self.workspace)
        unrelated = self.base / "acp.ext4"
        unrelated.write_bytes(b"sealed")
        report = self.run_gc(1)
        self.assertEqual(report["pruned"], 2)
        self.assertTrue(first.exists() and fourth.exists())
        self.assertFalse(second.exists() or third.exists())
        self.assertEqual(unrelated.read_bytes(), b"sealed")
        self.assertEqual(self.run_gc(1)["pruned"], 0)

    def test_busy_or_missing_lock_never_collects(self):
        first = self.publish("a")
        self.publish("b")
        with status_lock(self.lock):
            self.assertEqual(self.run_gc(1)["status"], "busy")
        self.lock.unlink()
        with self.assertRaises(OSError):
            self.run_gc(1)
        self.assertFalse(self.lock.exists())
        self.assertTrue(first.exists())

    def test_all_histories_checked_before_any_deletion(self):
        self.publish("a")
        self.publish("b")
        damaged = self.publish("c", self.workspace)
        damaged.chmod(0o600)
        with self.assertRaises(ValueError):
            self.run_gc(1)
        self.assertEqual(len(g._history(self.store)), 2)
        damaged.chmod(0o400)
        self.workspace.rename(self.base / "other")
        self.workspace.symlink_to("other")
        with self.assertRaises(ValueError):
            self.run_gc(1)
        self.assertEqual(len(g._history(self.store)), 2)

    def test_unknown_file_or_invalid_capacity_refuses(self):
        self.publish("a")
        self.publish("b")
        for bad in (-1, None, False, 0.5):
            with self.assertRaises(ValueError):
                self.run_gc(bad)
        extra = self.store / "orphan"
        extra.touch()
        with self.assertRaises(ValueError):
            self.run_gc(1)
        self.assertTrue(extra.exists())

    def test_rechecks_before_second_store(self):
        for store in (self.store, self.workspace):
            self.publish("a", store)
            self.publish("b", store)

        def sample():
            return 1 if len(g._history(self.store)) == 2 else r.THRESHOLD

        report = r.collect(self.base, self.lock, sample, apply=True)
        self.assertEqual(report["pruned"], 1)
        self.assertEqual(len(g._history(self.workspace)), 2)

    def test_interruption_after_durable_save_keeps_both_disks(self):
        old = self.publish("a")
        new = self.publish("b")

        def interrupted(store, entries):
            g._save(store, entries)
            raise OSError("interrupted after save")

        with self.assertRaises(OSError):
            r.retire(self.store, g._history(self.store), save=interrupted)
        self.assertTrue(old.exists() and new.exists())
        with self.assertRaises(ValueError):
            self.run_gc(1)

    def test_replaced_disk_after_save_not_unlinked(self):
        old = self.publish("a")
        self.publish("b")

        def replaced(store, entries):
            g._save(store, entries)
            old.rename(self.base / "moved")
            old.write_bytes(b"replacement")
            old.chmod(0o400)

        with self.assertRaises(ValueError):
            r.retire(self.store, g._history(self.store), save=replaced)
        self.assertEqual(old.read_bytes(), b"replacement")

    def test_timer_and_service(self):
        units = ConfigParser(interpolation=None)
        folder = Path(__file__).parent
        units.read(
            [
                folder / f"terraphim-acp-retention.{suffix}"
                for suffix in ("service", "timer")
            ]
        )
        self.assertEqual(units["Timer"]["Unit"], "terraphim-acp-retention.service")
        self.assertEqual(units["Install"]["WantedBy"], "timers.target")
        self.assertTrue(
            units["Service"]["ExecStart"].endswith("acp_retention.py --apply")
        )
        self.assertEqual(units["Service"]["Type"], "oneshot")
