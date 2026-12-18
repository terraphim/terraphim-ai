"""One operator-armed direct/controller pair. Invoke in a private 11G sibling service.

Adapters call join(role, sha) BEFORE taking work_lock. Only an absent socket
permits ordinary execution; no fallback after any other outcome.
"""

from contextlib import ExitStack, contextmanager
import json
import os
from pathlib import Path, PurePosixPath
import re
import secrets
import select
import signal
import socket
import stat
import struct
import sys
import threading
import time

import kg_parallel
import kg_shared_direct as direct
import kg_shared_github as controller
from kg_base import HERE, HOME, require
from kg_shared_runner import private_dir

SOCKET = HERE / "kg-batch.sock"
TTL = 240
ROLES = ("direct", "controller")
PREFIX = {"direct": "kg-direct-github", "controller": "kg-shared-github"}
MAX_FRAME = 65536


def _left(end):
    left = end - time.monotonic()
    if left <= 0:
        raise TimeoutError("KG batch expired")
    return left


def _send(conn, obj, end):
    data = json.dumps(obj, allow_nan=False, separators=(",", ":")).encode()
    require(0 < len(data) <= MAX_FRAME, "oversized KG batch frame")
    conn.settimeout(_left(end))
    conn.sendall(struct.pack("!I", len(data)) + data)


def _recv(conn, end):
    def read(size):
        data = bytearray()
        while len(data) < size:
            conn.settimeout(_left(end))
            chunk = conn.recv(size - len(data))
            if not chunk:
                raise EOFError("KG batch closed without a complete response")
            data.extend(chunk)
        return bytes(data)

    (size,) = struct.unpack("!I", read(4))
    require(0 < size <= MAX_FRAME, "invalid KG batch frame size")

    def unique(pairs):
        result = dict(pairs)
        require(len(result) == len(pairs), "duplicate KG batch field")
        return result

    result = json.loads(
        read(size).decode("utf-8"), object_pairs_hook=unique, parse_constant=int
    )
    require(isinstance(result, dict), "invalid KG batch frame")
    return result


def _credentials(conn):
    pid, uid, _ = struct.unpack(
        "3i",
        conn.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i")),
    )
    require(pid > 0 and uid == os.getuid(), "foreign KG batch peer")
    return pid


def _cgroup(pid):
    rows = (Path("/proc") / str(pid) / "cgroup").read_text().splitlines()
    (path,) = [row[3:] for row in rows if row.startswith("0::/")]
    group = PurePosixPath(path)
    require(".." not in group.parts and str(group) == path, "unexpected cgroup path")
    return group


def _unit(role, group):
    require(
        role in ROLES
        and re.fullmatch(
            rf"{PREFIX[role]}-[1-9][0-9]{{0,19}}-[1-9][0-9]{{0,9}}\.service", group.name
        ),
        "wrong provider service",
    )
    return group.name


def _service():
    group = _cgroup(os.getpid())
    require(
        group.name.endswith(".service")
        and not any(part.startswith(tuple(PREFIX.values())) for part in group.parts),
        "expected independent batch service",
    )
    limit = Path("/sys/fs/cgroup") / group.relative_to("/") / "memory.max"
    require(
        limit.read_text().strip() == str(11 << 30),
        "batch service requires MemoryMax=11G",
    )


def _pins():
    return {
        "direct": direct.REVISION,
        "controller": controller.load_pin(controller.PIN),
    }


def _report(row, role, sha):
    require(
        row.get("role") == role
        and row.get("sha") == sha
        and row.get("mode") == "binary"
        and re.fullmatch("[0-9a-f]{32}", str(row.get("batch_id", "")))
        and type(row.get("overlap_us")) is int
        and row["overlap_us"] > 0,
        "wrong batch result",
    )
    return row


def join(role, sha):
    """Return None only on initial absence. Any post-observation error is terminal."""
    return _join(SOCKET, role, sha)


def _join(path, role, sha):
    require(role in ROLES and re.fullmatch("[0-9a-f]{40}", sha), "invalid KG ticket")
    private_dir(path.parent)
    try:
        st = path.lstat()
    except FileNotFoundError:
        return None
    require(
        stat.S_ISSOCK(st.st_mode)
        and st.st_uid == os.getuid()
        and not st.st_mode & 0o077,
        "unsafe KG batch socket",
    )
    end = time.monotonic() + TTL
    with socket.socket(socket.AF_UNIX) as conn:
        conn.settimeout(_left(end))
        conn.connect(str(path))
        _credentials(conn)
        _send(conn, dict(role=role, sha=sha), end)
        return _report(_recv(conn, end), role, sha)


@contextmanager
def _listen(path):
    private_dir(path.parent)
    with socket.socket(socket.AF_UNIX) as listener:
        listener.bind(str(path))  # Never unlink stale state or an active service.
        bound = path.lstat()
        try:
            path.chmod(0o600)
            listener.listen(2)
            yield listener
        finally:
            if os.path.samestat(bound, path.lstat()):
                path.unlink()


def _live(clients):
    # No client may pipeline another request, close or half-close before delivery.
    require(
        not select.select(list(clients), [], [], 0)[0],
        "KG client left or sent extra data",
    )


def _results(evidence, pins, batch):
    jobs = evidence["jobs"]
    require(
        len(jobs) == 2
        and all(
            isinstance(j, dict)
            and isinstance(j.get("boot"), str)
            and re.fullmatch(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", j["boot"])
            for j in jobs
        )
        and jobs[0]["boot"] != jobs[1]["boot"],
        "expected two distinct guest boots",
    )
    return {
        role: _report(
            dict(job, role=role, batch_id=batch, overlap_us=evidence["overlap_us"]),
            role,
            pins[role],
        )
        for role, job in zip(ROLES, jobs, strict=True)
    }


def _ticket(ticket, pins, clients):
    role = ticket.get("role")
    require(
        role in ROLES
        and role not in clients
        and ticket == dict(role=role, sha=pins[role]),
        "duplicate role or wrong ticket",
    )
    return role


def _serve():
    _service()
    pins = _pins()
    end = time.monotonic() + TTL
    clients, units = {}, {}
    with _listen(SOCKET) as listener, ExitStack() as stack:
        for _ in ROLES:
            listener.settimeout(_left(end))
            conn, _ = listener.accept()
            stack.enter_context(conn)
            pid = _credentials(conn)
            ticket = _recv(conn, min(end, time.monotonic() + 5))
            role = _ticket(ticket, pins, clients)
            units[role] = _unit(role, _cgroup(pid))
            clients[role] = conn
        listener.close()  # Leave the pathname in place: late callers must NOT fall back.
        _live(clients.values())
        for role, conn in clients.items():
            require(
                _unit(role, _cgroup(_credentials(conn))) == units[role],
                "provider moved",
            )
        require(_pins() == pins, "batch pins changed")
        _left(end)
        batch = secrets.token_hex(16)
        evidence = kg_parallel.run(*(pins[role] for role in ROLES))
        reports = _results(evidence, pins, batch)
        require(_pins() == pins, "batch pins changed")
        _live(clients.values())
        for role in ROLES:
            _send(clients[role], reports[role], end)
        return dict(**evidence, batch_id=batch, roles=list(ROLES), provider_units=units)


def main():
    require(
        len(sys.argv) == 1 and sys.platform == "linux" and os.getuid() != 0,
        "operator Linux CLI; no arguments",
    )
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(HOME=str(HOME), PATH="/usr/bin", LC_ALL="C")

    def stop(signum, _frame):
        raise SystemExit(128 + signum)

    for sig in (signal.SIGTERM, signal.SIGHUP):
        signal.signal(sig, stop)
    # kg_parallel cooperatively handles TERM while owning VMs. Outside that
    # scope TERM unwinds the socket; never interrupt its Popen/reap windows.
    timer = threading.Timer(TTL, os.kill, args=(os.getpid(), signal.SIGTERM))
    timer.daemon = True
    timer.start()
    try:
        print(json.dumps(_serve(), allow_nan=False), flush=True)
    finally:
        timer.cancel()


if __name__ == "__main__":
    main()
