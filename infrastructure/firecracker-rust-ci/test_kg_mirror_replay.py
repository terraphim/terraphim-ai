"""Offline R16 manifest, isolation and replay-evidence regressions. No VM or Filer."""

from pathlib import Path
import tempfile
import unittest

import kg_mirror_replay as replay
from kg_suite import suite
from test_kg_shared_suite import transcript


class MirrorReplayTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.base = Path(tmp.name).resolve()
        self.store = self.base / "mirror-restore-v1"
        self.store.mkdir(mode=0o700)

    def retained(self, kind):
        # Sparse placeholders exercise only the metadata gate, not qualification.
        item = replay.mirror.layer(kind)
        folder = self.store / f"{kind}-{item.key}"
        disk = self.base / f"{kind}.ext4"
        with disk.open("xb") as stream:
            stream.truncate(item.size)
        disk.chmod(0o400)
        replay.mirror.retain(disk, folder, item)
        return folder

    def test_exact_mirror_pins_without_live_receipt(self):
        for kind, digest in (
            (
                "root",
                "2d7dbe205d090dbd76fca3d6e40deabf5d2666d63dc2e65d23e7786c42c06a83",
            ),
            (
                "deps",
                "ea491d8f0135a885cc33c9351b5bee870b9e7e17283999546adf23999d9beb4e",
            ),
        ):
            folder = self.retained(kind)
            proof = replay.restored_proof(self.store, kind)
            self.assertEqual(proof["sha256"], digest)
            self.assertEqual(
                proof["identity"], list(replay.disk_identity(folder / "disk.ext4"))
            )
        self.assertEqual(list(self.base.iterdir()), [self.store])

    def test_manifest_substitution_or_same_size_replacement_refused(self):
        folder = self.retained("root")
        path = folder / "manifest.json"
        doc, _ = replay.w.private_json(path)
        for field, value in (
            ("kind", "deps"),
            ("schema", "kg-cache-v1"),
            ("weed_sha256", "0" * 64),
            ("sha256", "f" * 64),
            ("identity", []),
        ):
            with self.subTest(field=field):
                path.unlink()
                replay._write(path, {**doc, field: value})
                with self.assertRaises(ValueError):
                    replay.restored_proof(self.store, "root")
        path.unlink()
        replay._write(path, doc)
        disk = folder / "disk.ext4"
        disk.rename(self.base / "old")
        with disk.open("xb") as stream:
            stream.truncate(doc["size_mib"] << 20)
        disk.chmod(0o400)
        with self.assertRaises(ValueError):
            replay.restored_proof(self.store, "root")

    def test_symlink_and_missing_quarantine_refused(self):
        folder = self.retained("deps")
        alias = self.base / "alias"
        alias.symlink_to(self.store)
        with self.assertRaises(ValueError):
            replay.restored_proof(alias, "deps")
        folder.rename(self.base / folder.name)
        with self.assertRaises(FileNotFoundError):
            replay.restored_proof(self.store, "deps")

    def test_exclusive_receipt_and_cleanup_on_error(self):
        live = replay.w.CACHE
        with self.assertRaises(FileExistsError):
            with tempfile.TemporaryDirectory(dir=self.base) as tmp:
                scratch = Path(tmp)
                with replay.generation._isolated(scratch):
                    self.assertEqual(replay.w.CACHE, scratch)
                    path = scratch / f"verified-{replay.INPUTS}.json"
                    replay._write(path, {"inputs": replay.INPUTS})
                    self.assertEqual(
                        replay.w.private_json(path)[0], {"inputs": replay.INPUTS}
                    )
                    replay._write(path, {})
        self.assertEqual(replay.w.CACHE, live)
        self.assertFalse(scratch.exists())

    def test_main_requires_same_audit_and_exact_suite(self):
        audit = dict(
            status="verified",
            root_hit=True,
            deps_hit=True,
            root_key=replay.LAYERS["root"][0],
            dependency_key=replay.LAYERS["deps"][0],
            baked={"binding": "a" * 64},
        )
        log = transcript(extra=False, deny=False).replace("line 113", "line 9")
        run = dict(
            audit,
            status="passed",
            cleanup=True,
            restores=0,
            compiled=sorted(replay.w.MEMBERS),
            **suite(log),
        )
        replay._validate(audit, run)
        for change in (
            dict(status="failed"),
            dict(root_hit=False),
            dict(deps_hit=False),
            dict(baked={}),
            dict(dependency_key="0" * 64),
            dict(cleanup=False),
            dict(restores=1),
            dict(compiled=[]),
            dict(tests=15),
            suite(log.replace("line 9", "line 10")),
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                replay._validate(audit, dict(run, **change))
        with self.assertRaises(ValueError):
            replay._validate(dict(audit, status="failed"), run)
