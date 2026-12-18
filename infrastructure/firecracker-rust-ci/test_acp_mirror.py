"""Synthetic R21 disks, seals and HTTP transcripts. No listeners or host data."""

import hashlib
import json
from pathlib import Path
import tempfile
import unittest

import acp_mirror as m
import test_kg_distribution as wire
from test_kg_distribution_trial import partial


class MirrorTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name).resolve()
        self.payload = b"AC" + bytes((2 << 20) - 2)
        self.digest = hashlib.sha256(self.payload).hexdigest()
        self.path = self.base / "acp.ext4"
        self.path.write_bytes(self.payload)
        self.path.chmod(0o400)
        self.item = m.Artifact("deps", self.digest, len(self.payload))

    def test_selection(self):
        for action in ("publish", "restore"):
            for role in ("deps", "pretest"):
                self.assertEqual(m.selection([action, role]), (action, role))
        for args in (
            [],
            ["publish", "root"],
            ["publish", "../deps"],
            ["restore", "pretest", "deps"],
        ):
            with self.assertRaises(ValueError):
                m.selection(args)

    def test_private_upload_is_only_disk_bytes(self):
        wire.DistributionTests.setUp(self)
        response = wire.response(201, b"")
        self.replies.extend([wire.response(404, b""), response])
        identity = list(m.disk_identity(self.path))
        m.upload(self.item, self.path, identity)
        headers, body = response.sent.getvalue().split(b"\r\n\r\n", 1)
        self.assertTrue(headers.startswith(b"PUT /acp-layers/"))
        self.assertIn(b"If-None-Match: *", headers)
        self.assertEqual(body, self.payload)
        self.path.rename(self.base / "old")
        self.path.write_bytes(self.payload)
        self.path.chmod(0o400)
        with self.assertRaises(ValueError):
            m.upload(self.item, self.path, identity)

    def test_restore_independent_of_source_and_no_clobber(self):
        wire.DistributionTests.setUp(self)
        self.addCleanup(setattr, m.t, "HTTPConnection", m.t.HTTPConnection)
        m.t.HTTPConnection = wire.kg.HTTPConnection
        self.path.unlink()
        for role in ("deps", "pretest"):
            item = m.Artifact(role, self.digest, len(self.payload))
            scratch = self.base / role
            scratch.mkdir(mode=0o700)
            self.replies.append(partial(self.payload, 0, len(self.payload)))
            disk = m.t._sparse_import(item, scratch, len(self.payload))
            target = self.base / "restored" / m.PATHS[role]
            target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            m.retain(disk, target, item, {"profile": "matched"})
            self.assertEqual(target.read_bytes(), self.payload)
            self.assertEqual(
                m.verify(target, item, {"profile": "matched"})["sha256"], self.digest
            )
            self.assertNotIn(
                "receipt", json.loads(target.with_suffix(".json").read_text())
            )
            disk.write_bytes(self.payload)
            disk.chmod(0o400)
            with self.assertRaises(FileExistsError):
                m.retain(disk, target, item, {"profile": "matched"})
            target.rename(scratch / "old")
            disk.rename(target)
            with self.assertRaises(ValueError):
                m.verify(target, item, {"profile": "matched"})

    def test_upload_declines_existing_object_and_bad_digest(self):
        wire.DistributionTests.setUp(self)
        identity = list(m.disk_identity(self.path))
        self.replies.append(wire.response(200, b""))
        with self.assertRaisesRegex(ValueError, "already exists"):
            m.upload(self.item, self.path, identity)
        self.replies.extend([wire.response(404, b""), wire.response(201, b"")])
        wrong = m.Artifact("deps", "0" * 64, len(self.payload))
        with self.assertRaisesRegex(ValueError, "digest or identity"):
            m.upload(wrong, self.path, identity)

    def test_local_seal_absent_or_altered(self):
        self.addCleanup(setattr, m, "STORE", m.STORE)
        m.STORE = self.base
        with self.assertRaises(FileNotFoundError):
            m._seal("restore")
        pair = dict(
            schema="acp-r21-pair-v1",
            revision=m.REVISION,
            disks={name: {"sha256": value} for name, value in m.DIGEST.items()},
        )
        path = self.base / "pair.json"
        doc = dict(pair, checksum=m.t.w.fingerprint(pair))
        m.m._record(path, doc)
        self.assertEqual(m._seal("restore"), pair)
        doc["disks"]["deps"]["sha256"] = "0" * 64
        path.write_text(json.dumps(doc))
        with self.assertRaisesRegex(ValueError, "invalid local ACP seal"):
            m._seal("restore")

    def test_limits_and_pins(self):
        with self.assertRaises(ValueError):
            m.Artifact("pretest", "bad", 1 << 20)
        with self.assertRaises(ValueError):
            m.Artifact("root", self.digest, 1 << 20)
        with self.assertRaises(ValueError):
            m.m.allowance(7 << 30, 3 << 30)
