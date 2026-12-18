"""Bounded real Unix socket and admission tests. No provider or VM simulation."""

import json
import os
from pathlib import Path, PurePosixPath
import socket
import struct
import sys
import tempfile
import time
import unittest

import kg_batch as b
import kg_shared_cache as cache

A = "a" * 40
B = "b" * 40
ID = "1" * 32
PINS = {"direct": A, "controller": B}


class BatchTests(unittest.TestCase):
    def test_explicit_serial_only_is_bound_to_ticket(self):
        for reason in ("unpaired", "retained-miss"):
            row = dict(mode="serial-only", role="direct", sha=A, reason=reason)
            self.assertIsNone(b._response(row, "direct", A))
            for bad in [
                dict(row, role="controller"),
                dict(row, sha=B),
                dict(row, reason="vm-error"),
                dict(row, extra=True),
                {},
            ]:
                with self.assertRaises(ValueError):
                    b._response(bad, "direct", A)

    def test_inherited_listener_accept_wait_and_manager_ownership(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp).resolve() / "sock"
            env = dict(LISTEN_FDS="1", LISTEN_PID=str(os.getpid()))
            with b._listen(path) as manager:
                for wrong in [dict(env, LISTEN_PID="0"), dict(env, LISTEN_FDS="2"), {}]:
                    with self.assertRaises(ValueError):
                        b._activated(wrong, path, manager.fileno())
                with manager.dup() as listener:
                    self.assertIsNone(
                        b._accept_peer(listener, time.monotonic() + 0.015)
                    )
                    with socket.socket(socket.AF_UNIX) as client:
                        client.connect(str(path))
                        with b._accept_peer(listener, time.monotonic() + 1) as peer:
                            client.close()
                            with self.assertRaises(EOFError):
                                b._recv(peer, time.monotonic() + 1)
                self.assertTrue(path.is_socket())
                with socket.socket(socket.AF_UNIX) as client:
                    client.connect(str(path))
                    manager.accept()[0].close()

    @unittest.skipUnless(sys.platform == "linux", "Linux AF_UNIX SO_ACCEPTCONN")
    def test_kernel_activation_listener_and_wrong_fd(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp).resolve() / "sock"
            env = dict(LISTEN_FDS="1", LISTEN_PID=str(os.getpid()))
            with b._listen(path) as manager:
                with b._activated(env, path, os.dup(manager.fileno())) as listener:
                    self.assertFalse(listener.get_inheritable())
                self.assertTrue(path.is_socket())
                with socket.socket(socket.AF_UNIX) as not_listening:
                    with self.assertRaises(ValueError):
                        b._activated(env, path, os.dup(not_listening.fileno()))

    def test_selector_clean_miss_not_drift(self):
        with tempfile.TemporaryDirectory() as tmp:
            store = Path(tmp).resolve()
            binding = "c" * 64
            self.assertFalse(b._has_binary(store, binding, A))
            disk = store / cache.SLOTS[0]
            with disk.open("xb") as stream:
                stream.truncate(4096 << 20)
            disk.chmod(0o400)
            pointer = store / "current.json"
            pointer.write_text(json.dumps(cache._record(binding, A, disk)))
            pointer.chmod(0o600)
            self.assertTrue(b._has_binary(store, binding, A))
            self.assertFalse(b._has_binary(store, binding, B))
            disk.chmod(0o600)
            with self.assertRaises(ValueError):
                b._has_binary(store, binding, B)

    def test_role_unit_binding(self):
        for role, prefix in b.PREFIX.items():
            unit = f"{prefix}-123-1.service"
            self.assertEqual(b._unit(role, PurePosixPath("/user.slice") / unit), unit)
            for name in [
                unit + "/child",
                unit.replace("-123-", "-0-"),
                unit + ".scope",
                unit.replace(prefix, next(x for x in b.PREFIX.values() if x != prefix)),
            ]:
                with self.subTest(name=name), self.assertRaises(ValueError):
                    b._unit(role, PurePosixPath("/user.slice") / name)

    def test_ticket_requires_exact_pin_and_unused_role(self):
        ticket = dict(role="direct", sha=A)
        self.assertEqual(b._ticket(ticket, PINS, {}), "direct")
        for body, used in [
            (ticket, {"direct"}),
            (dict(ticket, sha=B), {}),
            (dict(ticket, role="controller"), {}),
            (dict(ticket, extra=0), {}),
        ]:
            with self.assertRaises(ValueError):
                b._ticket(body, PINS, used)

    def test_only_absent_socket_permits_fallback(self):
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp).resolve() / "sock"
            self.assertIsNone(b._join(path, "direct", A))
            path.touch(mode=0o600)
            with self.assertRaises(ValueError):
                b._join(path, "direct", A)
            path.unlink()
            with b._listen(path) as server:
                self.assertEqual(path.stat().st_mode & 0o777, 0o600)
                with self.assertRaises(OSError), b._listen(path):
                    self.fail("second bind succeeded")
                server.close()
                with self.assertRaises(OSError):
                    b._join(path, "direct", A)
            self.assertFalse(path.exists())

    def test_framing_and_disconnected_peer(self):
        end = time.monotonic() + 2
        a, c = socket.socketpair()
        with a, c:
            b._send(a, dict(role="direct", sha=A), end)
            self.assertEqual(b._recv(c, end), dict(role="direct", sha=A))
            b._live([c])
            a.sendall(struct.pack("!I", b.MAX_FRAME + 1))
            with self.assertRaises(ValueError):
                b._recv(c, end)
            a.shutdown(socket.SHUT_WR)
            with self.assertRaises(ValueError):
                b._live([c])
            with self.assertRaises(EOFError):
                b._recv(c, end)
            with self.assertRaises(TimeoutError):
                b._recv(c, time.monotonic() - 1)

    @unittest.skipUnless(
        hasattr(socket, "SO_PEERCRED") and Path("/proc/self/cgroup").exists(),
        "requires Linux procfs",
    )
    def test_kernel_credentials(self):
        a, c = socket.socketpair()
        with a, c:
            self.assertEqual(b._credentials(c), os.getpid())

    def test_reports_bind_order_and_distinct_boots(self):
        def evidence():
            return dict(
                overlap_us=19,
                jobs=[
                    dict(
                        sha=sha,
                        mode="binary",
                        boot=f"{i:08x}-0123-4567-abcd-123456789abc",
                    )
                    for i, sha in enumerate((A, B))
                ],
            )

        rows = b._results(evidence(), PINS, ID)
        self.assertEqual(
            [
                (r["sha"], r["role"], r["batch_id"], r["overlap_us"])
                for r in rows.values()
            ],
            [(A, "direct", ID, 19), (B, "controller", ID, 19)],
        )
        for key, val in [
            ("boot", evidence()["jobs"][0]["boot"]),
            ("mode", "cache"),
            ("sha", A),
        ]:
            e = evidence()
            e["jobs"][1][key] = val
            with self.assertRaises(ValueError):
                b._results(e, PINS, ID)
        with self.assertRaises(ValueError):
            b._results(dict(evidence(), overlap_us=0), PINS, ID)


if __name__ == "__main__":
    unittest.main()
