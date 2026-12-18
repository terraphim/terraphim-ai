"""Offline R15 selection and sparse staging tests. No host or endpoint access."""

import hashlib
import json
from pathlib import Path
import tempfile
import unittest

import kg_distribution_trial as trial
from kg_distribution import Layer
import test_kg_distribution as transport


def partial(data, start, end, *, status=206, span=None, truncate=0):
    size = end - start
    span = span or f"bytes {start}-{end - 1}/{len(data)}"
    return transport.Transcript(
        (
            f"HTTP/1.1 {status} Test\r\nContent-Length: {size}\r\n"
            f"Content-Range: {span}\r\n\r\n"
        ).encode()
        + data[start : end - truncate]
    )


class TrialTests(unittest.TestCase):
    def test_selection(self):
        self.assertEqual(trial._selection([]), "root")
        for kind in ("root", "deps"):
            self.assertEqual(trial._selection([kind]), kind)
        for args in (["both"], ["root", "deps"], ["../deps"]):
            with self.assertRaises(ValueError):
                trial._selection(args)

    def test_pin_is_one_layer_not_receipt(self):
        for kind, key, size in (
            ("root", trial.ROOT_KEY, 1536),
            ("deps", trial.DEPS_KEY, 4096),
        ):
            proof = dict(
                key=key,
                sha256="a" * 64,
                manifest="private",
                identity=[1, 2, size << 20, 4],
            )
            pin = trial._pin(kind, proof)
            self.assertEqual(set(pin), {"kind", "sha256", "binding"})
            self.assertNotIn("private", json.dumps(pin))
            layer = trial._layer(pin)
            self.assertEqual(
                (layer.kind, layer.key, layer.size), (kind, key, size << 20)
            )
            with self.assertRaises(ValueError):
                trial._pin(kind, dict(proof, key="f" * 64))

    def test_sparse_roundtrip_and_refusals(self):
        # Reuse the offline stdlib HTTP harness without running a local listener.
        with tempfile.TemporaryDirectory() as temp:
            folder = Path(temp).resolve()
            data = b"head" + bytes((2 << 20) - 4)
            layer = Layer(
                "deps", trial.DEPS_KEY, hashlib.sha256(data).hexdigest(), len(data)
            )
            dest = folder / f"deps-{trial.DEPS_KEY}"
            dest.mkdir(mode=0o700)
            for body, limit in ((data, 1), (b"bad!" + data[4:], len(data))):
                self.replies.append(partial(body, 0, len(body)))
                with self.assertRaises(ValueError):
                    trial._sparse_import(layer, dest, limit)
                self.assertEqual(list(dest.iterdir()), [])
            self.replies.append(partial(data, 0, len(data)))
            disk = trial._sparse_import(layer, dest, 65536)
            self.assertEqual(disk.read_bytes(), data)
            self.assertEqual(trial.disk_identity(disk)[2], len(data))
            self.replies.append(partial(data, 0, len(data)))
            with self.assertRaises(FileExistsError):
                trial._sparse_import(layer, dest, 65536)
            self.assertEqual(list(dest.iterdir()), [disk])

    def test_range_sequence_and_final_short_range(self):
        data = bytes(1 << 20) + b"x" * (2 << 20)
        layer = Layer(
            "deps", trial.DEPS_KEY, hashlib.sha256(data).hexdigest(), len(data)
        )
        split = 2 << 20
        replies = [partial(data, 0, split), partial(data, split, len(data))]
        self.replies.extend(replies)
        with tempfile.TemporaryFile() as output:
            trial._download_ranges(layer, trial._Sparse(output, len(data)), split)
            output.seek(0)
            self.assertEqual(output.read(), data)
        self.assertIn(b"Range: bytes=0-2097151", replies[0].sent.getvalue())
        self.assertIn(b"Range: bytes=2097152-3145727", replies[1].sent.getvalue())

    def test_truncated_and_misdirected_range_never_published(self):
        data = bytes(1 << 20)
        layer = Layer(
            "deps", trial.DEPS_KEY, hashlib.sha256(data).hexdigest(), len(data)
        )
        for kwargs in (
            dict(truncate=13),
            dict(status=200),
            dict(span="bytes 1-1048576/1048577"),
        ):
            self.replies.append(partial(data, 0, len(data), **kwargs))
            with self.assertRaises(ValueError):
                trial._sparse_import(layer, self.directory, len(data))
            self.assertEqual(list(self.directory.iterdir()), [])

    def setUp(self):
        transport.DistributionTests.setUp(self)
        self.addCleanup(setattr, trial, "HTTPConnection", trial.HTTPConnection)
        trial.HTTPConnection = transport.kg.HTTPConnection
