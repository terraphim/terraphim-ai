"""Offline ACP generation evidence and lifecycle tests using private sparse files."""

import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import acp_generation as g


class GenerationTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.root = Path(temp.name).resolve()
        self.store = self.root / "generations"
        self.store.mkdir(mode=0o700)
        self.src = self.root / "src"
        self.src.mkdir()
        for path in (
            "Cargo.toml",
            "Cargo.lock",
            ".cargo/config.toml",
            "crates/protocol-core/Cargo.toml",
        ):
            f = self.src / path
            f.parent.mkdir(parents=True, exist_ok=True)
            f.write_text("# fixture")

    def test_manifest_key_only_changes_for_recipe_inputs(self):
        key = g.manifest_key(self.src)
        (self.src / "crates/protocol-core/lib.rs").write_text("// incoming")
        self.assertEqual(g.manifest_key(self.src), key)
        for path in (
            "Cargo.toml",
            "Cargo.lock",
            ".cargo/config.toml",
            "crates/protocol-core/Cargo.toml",
        ):
            with self.subTest(path=path):
                f = self.src / path
                f.write_text("# changed")
                self.assertNotEqual(g.manifest_key(self.src), key)
                f.write_text("# fixture")
        self.assertNotEqual(
            g.generation_key(key, {"root": "A"}), g.generation_key(key, {"root": "B"})
        )

    def test_missing_lock_and_links_fail_closed(self):
        lock = self.src / "Cargo.lock"
        lock.unlink()
        with self.assertRaises((ValueError, OSError)):
            g.manifest_key(self.src)
        lock.symlink_to("Cargo.toml")
        with self.assertRaises(ValueError):
            g.manifest_key(self.src)

    def publish(self, key):
        # Exercise the same atomic promotion as production, without a VM or
        # hashing 3 GiB of sparse zeroes. The digest stands for prior cold proof.
        history = g._history(self.store)
        with tempfile.TemporaryDirectory(dir=self.store) as tmp:
            live = Path(tmp) / "live.ext4"
            live.touch()
            os.truncate(live, 3 << 30)
            live.chmod(0o400)
            return g._publish(self.store, history, key, live, "f" * 64)

    def test_two_generation_retention_and_warm_reuse(self):
        first, second, third = [ch * 64 for ch in "abc"]
        a = self.publish(first)
        b = self.publish(second)
        self.assertEqual(a.stat().st_blocks, 0)
        self.assertEqual(g._reuse(self.store, first), a)
        c = self.publish(third)
        self.assertFalse(b.exists())
        self.assertEqual(g._reuse(self.store, third), c)
        self.assertEqual(g._reuse(self.store, first), a)
        self.assertIsNone(g._reuse(self.store, second))
        self.assertEqual(set(self.store.iterdir()), {a, c, self.store / "current.json"})

    def test_failed_publication_preserves_previous(self):
        key = "a" * 64
        previous = self.publish(key)
        prior = (self.store / "current.json").read_bytes()
        history = g._history(self.store)
        with tempfile.TemporaryDirectory(dir=self.store) as tmp:
            bad = Path(tmp) / "live.ext4"
            bad.touch(mode=0o400)
            with self.assertRaises(ValueError):
                g._publish(self.store, history, "b" * 64, bad, "f" * 64)
        self.assertEqual((self.store / "current.json").read_bytes(), prior)
        self.assertEqual(g._reuse(self.store, key), previous)

    def test_identity_drift_is_not_a_cache_miss(self):
        key = "b" * 64
        disk = self.publish(key)
        disk.rename(self.root / "previous")
        disk.touch()
        os.truncate(disk, 3 << 30)
        disk.chmod(0o400)
        with self.assertRaises(ValueError):
            g._reuse(self.store, key)

    def test_unsafe_or_damaged_index(self):
        key = "b" * 64
        self.publish(key)
        index = self.store / "current.json"
        index.chmod(0o644)
        with self.assertRaises(ValueError):
            g._reuse(self.store, key)
        index.chmod(0o600)
        record = json.loads(index.read_text())
        record["checksum"] = "0" * 64
        index.write_text(json.dumps(record))
        with self.assertRaises(ValueError):
            g._reuse(self.store, key)

    def test_unknown_files_block_retirement(self):
        key = "a" * 64
        self.publish(key)
        marker = self.store / "other"
        marker.write_text("unrelated")
        with self.assertRaises(ValueError):
            g._reuse(self.store, key)
        self.assertEqual(marker.read_text(), "unrelated")

    def test_index_replace_failure_rolls_back_candidate(self):
        for count in range(3):
            with self.subTest(count=count):
                history = g._history(self.store)
                with patch.object(g.os, "replace", side_effect=OSError("index")):
                    with self.assertRaisesRegex(OSError, "index"):
                        self.publish("f" * 64)
                self.assertEqual(g._history(self.store), history)
                self.publish("abc"[count] * 64)

    def test_ambiguous_sync_does_not_destroy_indexed_disk(self):
        previous = self.publish("a" * 64)
        save = g._save

        def fail_after_replace(*args):
            save(*args)
            raise OSError("ambiguous sync")

        with patch.object(g, "_save", fail_after_replace):
            with self.assertRaisesRegex(OSError, "ambiguous sync"):
                self.publish("b" * 64)
        self.assertTrue(g._reuse(self.store, "b" * 64).is_file())
        self.assertEqual(g._reuse(self.store, "a" * 64), previous)

    def test_bake_checks_caller_deadline_before_seeding(self):
        def expired():
            raise TimeoutError("deadline")

        with self.assertRaisesRegex(TimeoutError, "deadline"):
            g._bake(self.root, self.src, g.manifest_key(self.src), guard=expired)

    def test_bake_requires_workspace_optimized_profiles_and_cleanup(self):
        evidence = "\n".join(
            [
                "Finished `dev` profile [optimized]",
                *(
                    f"   Compiling {name} v3.0.0 (/work/project/crates/{name})"
                    for name in sorted(g.a.MEMBERS)
                ),
                "Finished `test` profile [optimized]",
                *(f"  Executable target-{i}" for i in range(15)),
                "  Removed 321 files, 12MiB total",
            ]
        )
        g._check_bake(evidence)
        for marker in ("Compiling", "`dev`", "`test`", "Executable", "Removed 321"):
            with self.subTest(marker=marker), self.assertRaises(ValueError):
                g._check_bake(evidence.replace(marker, "missing", 1))
        with self.assertRaises(ValueError):
            g._check_bake(evidence + "\ntest result: ok")

    def test_ensure_reuses_sealed_generation_after_failed_next_bake(self):
        expired = False

        def budget():
            if expired:
                raise TimeoutError("deadline")

        def bake(tmp, src, manifests, *, guard):
            self.assertIs(guard, budget)
            self.assertEqual(manifests, g.manifest_key(src))
            disk = tmp / "live.ext4"
            disk.touch()
            os.truncate(disk, g.SIZE)
            disk.chmod(0o400)
            return disk, "d" * 64

        with (
            patch.object(g.a, "BASE", self.root),
            patch.object(g, "_recipe", return_value={"root": "toolchain"}),
            patch.object(g, "_bake", side_effect=bake) as cold,
        ):
            with g.ensure(self.src, guard=budget) as (candidate, key):
                self.assertTrue(candidate.is_file())
                self.assertFalse((self.store / "current.json").exists())
            self.assertFalse(candidate.exists())
            previous = g._history(self.store)
            self.assertEqual(g.proof(key), g.fingerprint(previous[0]))
            (self.src / "lib.rs").write_text("// source-only")
            with g.ensure(self.src, guard=budget) as (disk, warm_key):
                self.assertEqual(warm_key, key)
                self.assertEqual(disk, self.store / (key + ".ext4"))
            self.assertEqual(cold.call_count, 1)
            lock = self.src / "Cargo.lock"
            lock.write_text("# changed")
            with self.assertRaisesRegex(ValueError, "source rejected"):
                with g.ensure(self.src, guard=budget) as (candidate, rejected):
                    self.assertTrue(candidate.is_file())
                    raise ValueError("source rejected")
            self.assertFalse(candidate.exists())
            self.assertEqual(g._history(self.store), previous)
            with self.assertRaisesRegex(ValueError, "missing published"):
                g.proof(rejected)
            with self.assertRaisesRegex(TimeoutError, "deadline"):
                with g.ensure(self.src, guard=budget):
                    expired = True
            expired = False
            self.assertEqual(g._history(self.store), previous)
            with self.assertRaisesRegex(ValueError, "candidate changed"):
                with g.ensure(self.src, guard=budget) as (candidate, _):
                    candidate.chmod(0o600)
                    candidate.write_bytes(b"changed")
                    candidate.chmod(0o400)
            self.assertEqual(g._history(self.store), previous)
            cold.side_effect = ValueError("offline dependency unavailable")
            with self.assertRaisesRegex(ValueError, "offline dependency"):
                with g.ensure(self.src, guard=budget):
                    self.fail("failed bake yielded a disk")
            lock.write_text("# fixture")
            with g.ensure(self.src, guard=budget) as result:
                self.assertEqual(result, (disk, key))
            self.assertEqual(g.proof(key), g.fingerprint(previous[0]))
            self.assertEqual(cold.call_count, 5)
