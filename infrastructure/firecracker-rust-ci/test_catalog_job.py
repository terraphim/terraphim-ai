"""Offline private-file and optional real Catalog replay-evidence tests."""

import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest

import catalog_job as job
from kg_base import disk_identity
from kg_workspace import fingerprint

RUN = "57706"


class PrivateFiles(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name).resolve()
        active = self.root / f"active-{RUN}"
        active.mkdir(mode=0o700)
        self.folder = active / "started"
        self.folder.mkdir(mode=0o700)
        self.log = self.folder / "guest.log"
        self.log.write_bytes(b"serial")
        self.log.chmod(0o600)

    def test_assignment_before_execution(self):
        self.assertEqual(
            job._folder(RUN, job.REVISION), job.STATE / f"active-{RUN}" / "started"
        )
        for run, sha in [
            (RUN, "7fa0ebc68a7285c62c6320999e15b7eddc5ded49"),
            ("01", job.REVISION),
            ("../1", job.REVISION),
            (True, job.REVISION),
            ("9" * 17, job.REVISION),
        ]:
            with self.assertRaises(ValueError):
                job.validate({}, run, sha)
        with self.assertRaisesRegex(ValueError, "wrong Catalog attempt"):
            job.execute(RUN, job.REVISION, self.folder)

    def test_log_must_be_private_bounded_single_link(self):
        self.assertEqual(job._log(self.folder, durable=True), b"serial")
        for path, mode, restore in [
            (self.log, 0o644, 0o600),
            (self.folder, 0o755, 0o700),
            (self.folder.parent, 0o755, 0o700),
        ]:
            path.chmod(mode)
            with self.assertRaises(ValueError):
                job._log(self.folder)
            path.chmod(restore)
        for size in (0, 16 << 20):
            with self.log.open("wb") as f:
                f.truncate(size)
            with self.assertRaises(ValueError):
                job._log(self.folder)
        self.log.write_bytes(b"log")
        sibling = self.root / "other"
        os.link(self.log, sibling)
        with self.assertRaises(ValueError):
            job._log(self.folder)
        self.log.unlink()
        self.log.symlink_to(sibling)
        with self.assertRaises(OSError):
            job._log(self.folder)

    def test_checkpoint_receipt_without_reading_disk_contents(self):
        # Sparse geometry only: no image creation, hashing or guest execution.
        disk = self.root / "candidate.ext4"
        with disk.open("xb") as f:
            f.truncate(2 << 30)
        disk.chmod(0o400)
        proof = self.root / "candidate.json"
        key = {"revision": "7fa0ebc68a7285c62c6320999e15b7eddc5ded49"}
        doc = dict(key=key, identity=list(disk_identity(disk)), sha256=job.CANDIDATE)
        for change in (
            {"key": {}},
            {"identity": []},
            {"sha256": "a" * 64},
            {"extra": 1},
            {},
        ):
            proof.write_text(json.dumps(doc | change))
            proof.chmod(0o600)
            if change:
                with self.assertRaises(ValueError):
                    job._binding(key, disk, proof)
            else:
                self.assertEqual(
                    job._binding(key, disk, proof),
                    hashlib.sha256(proof.read_bytes()).hexdigest(),
                )
        disk.chmod(0o600)
        with self.assertRaises(ValueError):
            job._binding(key, disk, proof)


@unittest.skipUnless(
    os.getenv("CATALOG_JOB_EVIDENCE"), "requires private R25 evidence directory"
)
class RealEvidence(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        folder = Path(os.environ["CATALOG_JOB_EVIDENCE"])
        cls.native = (folder / "catalog.log").read_bytes()
        cls.raw = (folder / "catalog-warm.log").read_bytes()
        trial = json.loads((folder / "catalog-warm.json").read_text())
        cls.receipt = "d" * 64
        cls.report = dict(
            trial,
            run=RUN,
            sha=job.REVISION,
            log_sha256=hashlib.sha256(cls.raw).hexdigest(),
        )
        cls.report["binding"] = fingerprint([cls.receipt, cls.report])

    def check(self, **overrides):
        args = dict(
            report=self.report,
            run=RUN,
            revision=job.REVISION,
            receipt=self.receipt,
            raw=self.raw,
            native=self.native,
        )
        return job._check(**(args | overrides))

    def test_reference_and_public_fields(self):
        self.assertIsNone(self.check())
        public = job.public(self.report)
        self.assertEqual(
            set(public),
            {
                "sha",
                "run",
                "boot",
                "tests",
                "ignored",
                "digest",
                "seconds",
                "build_events",
            },
        )
        self.assertEqual(
            (
                public["tests"],
                public["ignored"],
                public["build_events"],
            ),
            (22, 0, 0),
        )

    def test_recovery_must_match_original_files(self):
        for change in (
            dict(run="1"),
            dict(revision="f" * 40),
            dict(receipt="a" * 64),
            dict(raw=self.raw + b"\n"),
            dict(raw=self.raw.replace(b"SMALL_CLEAN", b"SMALL_ABORT")),
            dict(raw=self.raw.replace(b" ... ok", b" ... FAILED", 1)),
            dict(native=self.native + b"\n"),
        ):
            with self.assertRaises(ValueError):
                self.check(**change)

    def test_reject_rebound_invalid_claims(self):
        for k, v in [
            ("tests", 849),
            ("ignored", 2.0),
            ("benches", 216),
            ("bench_counts", {}),
            ("build_events", False),
            ("digest", "0" * 64),
            ("bake", True),
            ("revision", "f" * 40),
            ("sha", "0" * 40),
            ("boot", "-" * 36),
            ("boot", "12345678-1234-4234-8234-123456789abc"),
            ("seconds", True),
            ("seconds", float("nan")),
            ("seconds", 0.1),
            ("phases", []),
            ("log_sha256", "a" * 64),
            ("extra", True),
        ]:
            altered = dict(self.report)
            del altered["binding"]
            altered[k] = v
            altered["binding"] = fingerprint([self.receipt, altered])
            with self.subTest(key=k), self.assertRaises(ValueError):
                self.check(report=altered)
