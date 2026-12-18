"""R16 offline filesystem and HTTP transcript tests. Never start a server."""

import hashlib
from pathlib import Path
import tempfile
import unittest

import kg_mirror as m
from kg_distribution import Layer
import test_kg_distribution as wire
from test_kg_distribution_trial import partial


class MirrorTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.base = Path(temp.name).resolve()
        self.store = self.base / "root"
        self.data = self.base / "incoming"
        self.data.mkdir(mode=0o700)
        (self.data / "1.dat").write_bytes(b"synthetic volume")

    def test_cli_only_known_action_and_layer(self):
        for action in ("publish", "restore"):
            for kind in ("root", "deps"):
                self.assertEqual(m.selection([action, kind]), (action, kind))
                self.assertEqual(m.layer(kind).size, m.t.LAYERS[kind][1] << 20)
        for args in (
            [],
            ["publish"],
            ["restore", "../root"],
            ["delete", "root"],
            ["restore", "root", "deps"],
        ):
            with self.assertRaises(ValueError):
                m.selection(args)

    def test_install_once_reopen_without_receipt(self):
        m.install(self.data, self.store)
        m.validate_store(self.store)
        self.assertEqual(
            (self.store / "weed-data/1.dat").read_bytes(), b"synthetic volume"
        )
        self.assertEqual(
            {p.name for p in self.store.iterdir()}, {"weed-data", "approval.json"}
        )
        self.data.mkdir(mode=0o700)
        with self.assertRaises(FileExistsError):
            m.install(self.data, self.store)
        self.assertTrue(self.data.exists())

    def test_retain_immutable_manifest_and_no_replace(self):
        disk = self.base / "incoming.ext4"
        disk.write_bytes(bytes(1 << 20))
        disk.chmod(0o400)
        item = Layer(
            "root", m.t.ROOT_KEY, hashlib.sha256(disk.read_bytes()).hexdigest(), 1 << 20
        )
        m.retain(disk, self.store, item)
        manifest = m.t.w.private_json(self.store / "manifest.json")[0]
        self.assertEqual(
            manifest,
            dict(
                m.approval(item),
                identity=list(m.disk_identity(self.store / "disk.ext4")),
            ),
        )
        disk.write_bytes(bytes(1 << 20))
        disk.chmod(0o400)
        with self.assertRaises(FileExistsError):
            m.retain(disk, self.store, item)
        self.assertTrue(disk.exists())

    def test_log_symlink_cannot_reserve_the_store(self):
        (self.data / "weed.INFO").symlink_to("1.dat")
        with self.assertRaises(ValueError):
            m.install(self.data, self.store)
        self.assertFalse(self.store.exists())

    def test_unsafe_persistent_tree_refused(self):
        m.install(self.data, self.store)
        data = self.store / "weed-data"
        (data / "escape").symlink_to(self.base)
        with self.assertRaises(ValueError):
            m.validate_store(self.store)
        (data / "escape").unlink()
        data.chmod(0o755)
        with self.assertRaises(ValueError):
            m.validate_store(self.store)

    def test_aggregate_storage_guard(self):
        used = m.t.w.LIMIT - m.t.RESERVE - 1024
        self.assertEqual(m.allowance(used), 1024)
        with self.assertRaises(ValueError):
            m.allowance(used + 1024)
        with self.assertRaises(ValueError):
            m.allowance(used, 2048)

    def test_restore_does_not_require_live_layer_or_receipt(self):
        wire.DistributionTests.setUp(self)
        self.addCleanup(setattr, m.t, "HTTPConnection", m.t.HTTPConnection)
        m.t.HTTPConnection = wire.kg.HTTPConnection
        body = b"real bytes" + bytes((2 << 20) - 10)
        for kind in ("root", "deps"):
            layer = Layer(
                kind, m.t.LAYERS[kind][0], hashlib.sha256(body).hexdigest(), len(body)
            )
            reply = (
                partial(body, 0, len(body))
                if kind == "deps"
                else wire.response(body=body)
            )
            self.replies.append(reply)
            disk = m.restore(layer, self.base, len(body))
            self.assertEqual(disk.read_bytes(), body)
            self.assertEqual(list(disk.parent.iterdir()), [disk])
            self.assertTrue(reply.sent.getvalue().startswith(b"GET "))
            with self.assertRaises(FileExistsError):
                m.restore(layer, self.base, len(body))
