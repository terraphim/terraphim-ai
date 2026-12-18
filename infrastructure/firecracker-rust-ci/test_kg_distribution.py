"""Synthetic disks and HTTP wire transcripts only. Never connect to a Filer."""

import hashlib
from http.client import HTTPConnection
from io import BytesIO
import json
from pathlib import Path
import stat
import tempfile
import unittest

import kg_distribution as kg


DATA = b"test" * (1 << 19)
SHA = hashlib.sha256(DATA).hexdigest()
KEY = "1" * 64


class Transcript:
    """File-like socket interface for the standard HTTP parser and serializer."""

    def __init__(self, reply):
        self.reply = reply
        self.sent = BytesIO()

    def makefile(self, mode):
        return BytesIO(self.reply)

    def sendall(self, data):
        self.sent.write(data)

    def close(self):
        pass


def response(status=200, body=DATA, headers=b""):
    return Transcript(
        f"HTTP/1.1 {status} Test\r\nContent-Length: {len(DATA)}\r\n".encode()
        + headers
        + b"\r\n"
        + body
    )


class DistributionTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.layer = kg.Layer("root", KEY, SHA, len(DATA))
        self.directory = Path(tmp.name).resolve() / f"root-{KEY}"
        self.directory.mkdir(mode=0o700)
        self.disk = self.directory / "disk.ext4"
        self.replies = []
        replies = self.replies

        class Offline(HTTPConnection):
            def connect(self):
                if self.host != "127.0.0.1" or self.port != 18888 or not self.timeout:
                    raise AssertionError("unexpected Filer address or timeout")
                self.sock = replies.pop(0)

        self.addCleanup(setattr, kg, "HTTPConnection", kg.HTTPConnection)
        kg.HTTPConnection = Offline

    def test_pin_validation(self):
        for args in (
            ("checkpoint", KEY, SHA, 1),
            ("deps", "..", SHA, 1),
            ("root", KEY, SHA.upper(), 1),
            ("deps", KEY, SHA, True),
            ("root", KEY, SHA, 0),
            ("deps", KEY, SHA, 1 << 40),
        ):
            with self.subTest(args=args), self.assertRaises(ValueError):
                kg.Layer(*args)

    def test_import(self):
        reply = response()
        self.replies.append(reply)
        self.assertEqual(kg.import_layer(self.layer, self.directory), self.disk)
        self.assertEqual(self.disk.read_bytes(), DATA)
        self.assertEqual(stat.S_IMODE(self.disk.stat().st_mode), 0o400)
        self.assertEqual(self.disk.stat().st_nlink, 1)
        self.assertEqual(list(self.directory.iterdir()), [self.disk])
        wire = reply.sent.getvalue()
        self.assertTrue(
            wire.startswith(
                f"GET /kg-layers/v1/root/{KEY}/{SHA}.ext4 HTTP/1.1".encode()
            )
        )
        self.assertNotIn(b"Authorization", wire)

    def test_failed_import_leaves_nothing(self):
        for reply in (
            response(302, headers=b"Location: http://invalid/\r\n"),
            response(404),
            response(body=DATA[:-1]),
            response(body=b"X" + DATA[1:]),
            response(headers=b"Content-Length: 3\r\n"),
            response(headers=b"Transfer-Encoding: chunked\r\n"),
            response(headers=b"Content-Encoding: gzip\r\n"),
        ):
            self.replies.append(reply)
            with self.assertRaises(ValueError):
                kg.import_layer(self.layer, self.directory)
            self.assertEqual(list(self.directory.iterdir()), [])

    def test_private_directory_and_conflicts(self):
        self.directory.chmod(0o755)
        with self.assertRaises(ValueError):
            kg.import_layer(self.layer, self.directory)
        self.directory.chmod(0o700)
        self.disk.symlink_to("absent")
        with self.assertRaises(FileExistsError):
            kg.import_layer(self.layer, self.directory)
        self.assertTrue(self.disk.is_symlink())

    def test_publication_race(self):
        reply = response()
        self.replies.append(reply)
        original = reply.makefile

        def race(mode):
            self.disk.write_bytes(b"winner")
            return original(mode)

        reply.makefile = race
        with self.assertRaises(FileExistsError):
            kg.import_layer(self.layer, self.directory)
        self.assertEqual(self.disk.read_bytes(), b"winner")
        self.assertEqual(list(self.directory.iterdir()), [self.disk])

    def manifest(self):
        path = self.directory / "manifest.json"
        path.write_text(json.dumps(dict(key=KEY, sha256=SHA, size_mib=2)))
        path.chmod(0o600)

    def test_publish_only_verified_immutable_disk(self):
        self.manifest()
        self.disk.write_bytes(DATA)
        with self.assertRaises(ValueError):
            kg.publish_layer(self.layer, self.directory)
        self.disk.chmod(0o400)
        bad = kg.Layer("root", KEY, KEY, len(DATA))
        with self.assertRaises(ValueError):
            kg.publish_layer(bad, self.directory)
        self.replies.append(response(200, b""))
        with self.assertRaises(FileExistsError):
            kg.publish_layer(self.layer, self.directory)
        put = response(201, b"")
        self.replies.extend([response(404, b""), put])
        path = kg.publish_layer(self.layer, self.directory)
        headers, body = put.sent.getvalue().split(b"\r\n\r\n", 1)
        self.assertTrue(headers.startswith(f"PUT {path} HTTP/1.1".encode()))
        self.assertIn(b"If-None-Match: *", headers)
        self.assertEqual(body, DATA)

    def test_receipt_requires_unchanged_identity(self):
        self.manifest()
        self.disk.write_bytes(DATA)
        self.disk.chmod(0o400)
        proof = kg.layer_proof(self.directory.parent, "root", KEY, 2)
        self.replies.extend([response(404, b""), response(201, b"")])
        kg.publish_layer(self.layer, self.directory, proof=proof)
        self.disk.rename(self.directory / "old")
        self.disk.write_bytes(b"X" + DATA[1:])
        self.disk.chmod(0o400)
        with self.assertRaisesRegex(ValueError, "stale layer proof"):
            kg.publish_layer(self.layer, self.directory, proof=proof)
        with self.assertRaisesRegex(ValueError, "untrusted source disk"):
            kg.publish_layer(self.layer, self.directory)

    def test_fail_closed_on_filer_errors(self):
        self.manifest()
        self.disk.write_bytes(DATA)
        self.disk.chmod(0o400)
        for replies in ([response(403)], [response(404), response(412)]):
            self.replies.extend(replies)
            with self.assertRaises(ValueError):
                kg.publish_layer(self.layer, self.directory)
            self.assertEqual(self.replies, [])

    def test_deps_and_unsafe_source(self):
        layer = kg.Layer("deps", KEY, SHA, len(DATA))
        with self.assertRaises(ValueError):
            kg.import_layer(layer, self.directory)
        directory = self.directory.rename(self.directory.with_name(f"deps-{KEY}"))
        self.replies.append(response())
        disk = kg.import_layer(layer, directory)
        self.directory = directory
        self.manifest()
        disk.rename(directory / "other")
        disk.symlink_to("other")
        with self.assertRaises(ValueError):
            kg.publish_layer(layer, directory)
