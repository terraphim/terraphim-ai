"""Exercise rotation against private temporary receipts and sparse layer fixtures."""

import json
from pathlib import Path
import tempfile
import unittest

import kg_baked as baked
import kg_generation as g
import kg_retention as r
import kg_workspace as w


def write(path, doc):
    path.write_text(json.dumps(doc))
    path.chmod(0o600)
    return path


class RetentionTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cache = Path(tmp.name).resolve()
        self.store = self.cache / "generations"
        self.store.mkdir(mode=0o700)
        self.addCleanup(setattr, w, "KERNEL", w.KERNEL)
        w.KERNEL = self.cache / "kernel"
        w.KERNEL.touch(mode=0o600)
        self.a = self.generation("a")
        self.b = self.generation("b")
        self.file = write(self.cache / "evidence.json", self.a)
        self.live = write(self.store / "current.json", self.b)

    def generation(self, name):
        folder = self.store / ("gen-" + name * 8)
        folder.mkdir(mode=0o700)
        key = name * 64
        receipt = dict(schema="kg-cache-v1", inputs=key, kernel=w.kernel_identity())
        for kind, mb in (("root", w.ROOT_MB), ("deps", w.WORK_MB)):
            layer = folder / f"{kind}-{key}"
            layer.mkdir(mode=0o700)
            disk = layer / "disk.ext4"
            with disk.open("xb") as stream:
                stream.truncate(mb << 20)
            disk.chmod(0o400)
            write(layer / "manifest.json", dict(key=key, size_mib=mb, sha256=key))
            receipt[kind] = w.layer_proof(folder, kind, key, mb)
        write(folder / f"verified-{key}.json", receipt)
        binding = w.fingerprint([receipt, w.LOCK, w.sha(Path(baked.__file__))])
        write(
            folder / f"baked-{binding}.json",
            dict(
                binding=binding,
                artifacts=baked.ARTIFACTS,
                registry=370,
                git=1,
                vendor_digest=baked.VENDOR_DIGEST,
            ),
        )
        pointer = dict(
            schema=g.SCHEMA,
            generation=folder.name,
            baseline="a" * 40,
            revision=name * 40,
            inputs=key,
            lock=w.LOCK,
            receipt_sha256=w.fingerprint(receipt),
            root_key=key,
            dependency_key=key,
            tests=16,
            cases_sha256=key,
        )
        return dict(pointer, checksum=w.fingerprint(pointer))

    def adopt(self):
        r.adopt(self.store, self.file)
        return r.admission(self.store)

    def test_first_and_second_promotions_preserve_flat_reader(self):
        self.live.unlink()
        for pointer in (self.a, self.b):
            name = pointer["generation"]
            (self.store / name).rename(self.cache / name)
        for pointer in (self.a, self.b):
            prior = r.admission(self.store)
            name = pointer["generation"]
            (self.cache / name).rename(self.store / name)
            r.promote(self.store, prior, pointer)
            self.assertEqual(g.current(self.cache), (self.store / name, pointer))
        self.assertEqual(r.admission(self.store).previous, self.a)

    def test_partial_cleanup_requires_review_and_preserves_active_pair(self):
        state = self.adopt()
        new = self.generation("c")
        r.commit(self.store, state, new)
        with self.assertRaisesRegex(ValueError, "pending retirement"):
            r.admission(self.store)
        old = self.store / self.a["generation"]
        next(old.glob("root-*/disk.ext4")).unlink()
        with self.assertRaises(FileNotFoundError):
            r.finish(self.store)
        self.assertTrue(next(old.glob("deps-*/disk.ext4")).is_file())
        self.assertEqual(g.current(self.cache)[1], new)
        self.assertEqual(r.read(self.store).previous, self.b)
        # If the reviewed victim is already absent, only the journal needs clearing.
        old.rename(self.cache / "reviewed")
        r.finish(self.store)
        self.assertIsNone(r.admission(self.store).retiring)

    def test_tampered_retirement_journal_is_not_authority_to_delete(self):
        self.adopt()
        raw, _ = w.private_json(self.live)
        raw["retention"]["retiring"] = self.b
        write(self.live, raw)
        with self.assertRaisesRegex(ValueError, "checksum"):
            r.finish(self.store)
        raw.pop("checksum")
        write(self.live, dict(raw, checksum=w.fingerprint(raw)))
        with self.assertRaisesRegex(ValueError, "duplicate"):
            r.finish(self.store)
        self.assertEqual(len(list(self.store.glob("gen-*"))), 2)

    def test_legacy_needs_explicit_adoption_then_two_rotations(self):
        self.assertEqual(g.current(self.cache)[1], self.b)
        with self.assertRaisesRegex(ValueError, "untracked"):
            r.admission(self.store)
        prior = self.adopt()
        self.assertEqual(g.current(self.cache)[1], self.b)
        for name, oldest in [("c", self.a), ("d", self.b)]:
            previous = prior.active
            new = self.generation(name)
            r.promote(self.store, prior, new)
            self.assertEqual(g.current(self.cache)[1], new)
            self.assertFalse((self.store / oldest["generation"]).exists())
            self.assertEqual(len(list(self.store.glob("gen-*"))), 2)
            prior = r.admission(self.store)
            self.assertEqual(prior.previous, previous)
            # Legacy readers still see a valid flat, checksummed active pointer.
            raw, _ = w.private_json(self.live)
            self.assertEqual(raw.pop("checksum"), w.fingerprint(raw))
            self.assertEqual(raw["revision"], new["revision"])

    def test_rejects_untrusted_evidence_and_unknown_members(self):
        original = self.live.read_bytes()
        self.file.chmod(0o644)
        with self.assertRaises(ValueError):
            r.adopt(self.store, self.file)
        for bad in [
            self.b,
            dict(self.a, tests=17),
            dict(self.a, generation="../escape"),
        ]:
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                r.adopt(self.store, write(self.file, bad))
        extra = self.store / self.a["generation"] / "operator-note"
        extra.write_text("preserve")
        with self.assertRaises(ValueError):
            r.adopt(self.store, write(self.file, self.a))
        self.assertEqual(self.live.read_bytes(), original)
        self.assertEqual(extra.read_text(), "preserve")

    def test_rollback_swaps_without_deletion_and_holds_rebuilds(self):
        self.adopt()
        a, b = self.a["revision"], self.b["revision"]
        with self.assertRaises(ValueError):
            r.rollback(self.store, a, b)
        r.rollback(self.store, b, a)
        self.assertEqual(g.current(self.cache)[1], self.a)
        with self.assertRaisesRegex(ValueError, "hold"):
            r.admission(self.store)
        r.resume(self.store, a, b)
        self.assertEqual(r.admission(self.store).previous, self.b)

    def test_precommit_drift_never_retires_previous(self):
        state = self.adopt()
        new = self.generation("c")
        before = self.live.read_bytes()
        rogue = self.store / self.a["generation"] / "extra"
        rogue.symlink_to(self.file)
        with self.assertRaises(ValueError):
            r.promote(self.store, state, new)
        self.assertEqual(self.live.read_bytes(), before)
        self.assertTrue(rogue.is_symlink())
        self.assertTrue(self.file.is_file())

    def test_interrupted_retirement_rechecks_exact_inventory(self):
        state = self.adopt()
        new = self.generation("c")
        r.commit(self.store, state, new)
        self.assertEqual(g.current(self.cache)[1], new)
        old = self.store / self.a["generation"]
        rogue = old / "unexpected"
        rogue.touch()
        with self.assertRaises(ValueError):
            r.finish(self.store)
        self.assertTrue(rogue.exists())
        rogue.unlink()
        r.finish(self.store)
        self.assertFalse(old.exists())
        self.assertEqual(r.admission(self.store).previous, self.b)

    def test_changed_retiring_disk_is_never_removed(self):
        state = self.adopt()
        r.commit(self.store, state, self.generation("c"))
        disk = next((self.store / self.a["generation"]).glob("root-*/disk.ext4"))
        disk.chmod(0o600)
        with self.assertRaises(ValueError):
            r.finish(self.store)
        self.assertTrue(disk.exists())
        self.assertEqual(g.current(self.cache)[1]["revision"], "c" * 40)
