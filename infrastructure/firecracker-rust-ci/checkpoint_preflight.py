"""Synthetic local Btrfs proof only; never capture VM state or change CI."""

import fcntl
import json
import os
import re
import socket
import stat
import subprocess
import sys
import tempfile
from contextlib import contextmanager
from dataclasses import asdict, dataclass
from datetime import datetime, timezone
from pathlib import Path
from typing import Iterator, TextIO

STATUS_SCHEMA = "terraphim-checkpoint-probe-v1"
MAX_STATUS_BYTES = 64 * 1024


@contextmanager
def status_lock(path: Path) -> Iterator[TextIO]:
    """Hold the persistent status inode exclusively without waiting or truncating."""
    flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_NOCTTY
    try:
        fd = os.open(path, flags | os.O_CREAT | os.O_EXCL, 0o600)
        created = True
    except FileExistsError:
        fd = os.open(path, flags)
        created = False

    with os.fdopen(fd, "r+", encoding="utf-8") as file:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        info = os.fstat(fd)
        if (
            not stat.S_ISREG(info.st_mode)
            or stat.S_IMODE(info.st_mode) != 0o600
            or info.st_uid != os.geteuid()
            or info.st_nlink != 1
            or not os.path.samestat(info, path.lstat())
            or info.st_size > MAX_STATUS_BYTES
        ):
            raise ValueError("unsafe checkpoint status file")
        if not created or info.st_size:
            raw = file.buffer.read(MAX_STATUS_BYTES + 1)
            if len(raw) != info.st_size:
                raise ValueError("checkpoint status size changed")
            try:
                # int rejects the non-JSON constants NaN and +/-Infinity.
                previous = json.loads(raw.decode("utf-8"), parse_constant=int)
            except RecursionError as exc:
                raise ValueError("checkpoint status nested too deeply") from exc
            if (
                not isinstance(previous, dict)
                or previous.get("schema") != STATUS_SCHEMA
            ):
                raise ValueError("unrelated checkpoint status file")
            file.seek(0)
        yield file


def write_status(file: TextIO, status: dict) -> dict:
    """Persist a bounded JSON report in place while status_lock is held."""
    result = {**status, "schema": STATUS_SCHEMA}
    payload = json.dumps(result, ensure_ascii=True, allow_nan=False) + "\n"
    if len(payload) > MAX_STATUS_BYTES:
        raise ValueError("checkpoint status too large")
    file.seek(0)
    file.write(payload)
    file.truncate()
    file.flush()
    os.fsync(file.fileno())
    return result


MiB = 1 << 20
GiB = 1 << 30
PEAK = 16 * MiB


@dataclass(frozen=True)
class Usage:
    free: int
    unallocated: int
    metadata_size: int
    metadata_used: int
    reserve_used: int


def parse_usage(text: str) -> Usage:
    """Parse only the unprivileged C-locale layout observed on the pilot host."""

    def field(label, pattern=r"(\d+)"):
        rows = [
            line.strip().split(":", 1)[1].strip()
            for line in text.splitlines()
            if line.strip().startswith(label + ":")
        ]
        if len(rows) != 1 or not (m := re.fullmatch(pattern, rows[0])):
            raise ValueError(f"unknown or duplicate Btrfs field: {label}")
        return tuple(map(int, m.groups()))

    field("Multiple profiles", "no")
    field("Device missing", "0")
    (size,) = field("Device size")
    (allocated,) = field("Device allocated")
    (unallocated,) = field("Device unallocated")
    estimate, minimum = field("Free (estimated)", r"(\d+)\s+\(min:\s*(\d+)\)")
    (statfs,) = field("Free (statfs, df)")
    reserve, used = field("Global reserve", r"(\d+)\s+\(used:\s*(\d+)\)")
    profile = r"Size:\s*(\d+),\s*Used:\s*(\d+)\s+\(\d+(?:\.\d+)?%\)"
    data, written = field("Data,single", profile)
    meta, taken = field("Metadata,DUP", profile)
    if (
        allocated + unallocated != size
        or minimum > estimate
        or max(estimate, statfs) > size
        or used > reserve
        or taken > meta
        or written > data
        or data + 2 * meta > allocated
    ):
        raise ValueError("inconsistent Btrfs counters")
    return Usage(min(minimum, statfs), unallocated, meta, taken, used)


def admit(usage: Usage, peak: int, baseline: Usage | None = None) -> None:
    if not 0 < peak <= 8 * GiB or usage.free - peak < 128 * GiB:
        raise ValueError("payload or free-space limit")
    if usage.unallocated < 8 * GiB:
        raise ValueError(
            f"Btrfs device unallocated: {usage.unallocated} bytes; need {8 * GiB}"
        )
    if usage.reserve_used != 0:
        raise ValueError(f"Btrfs global reserve in use: {usage.reserve_used} bytes")
    if not 0 <= usage.metadata_used <= usage.metadata_size - 3 * GiB:
        raise ValueError("metadata headroom limit")
    if baseline and usage.metadata_used - baseline.metadata_used >= 256 * MiB:
        raise ValueError("metadata growth limit")


def command(*args):
    return subprocess.run(
        args,
        env={"LC_ALL": "C", "PATH": "/usr/bin"},
        text=True,
        capture_output=True,
        check=True,
        timeout=10,
    ).stdout.strip()


def check_mount(host, uid, mount):
    if host != "linux-laptop-gpu" or uid == 0 or mount.split() != ["/home", "btrfs"]:
        raise ValueError(
            "requires an unprivileged account on linux-laptop-gpu /home Btrfs"
        )


def disk_proof(directory, sample):
    live, saved, restored = (directory / name for name in ("live", "saved", "restored"))
    live.write_bytes(b"A" * MiB)
    command("cp", "--reflink=always", live, saved)
    live.write_bytes(b"B" * MiB)
    command("cp", "--reflink=always", saved, restored)
    if restored.read_bytes() != b"A" * MiB:
        raise ValueError("restore mismatch")
    restored.write_bytes(b"C" * MiB)
    sample()
    for path, marker in ((saved, b"A"), (live, b"B"), (restored, b"C")):
        if path.read_bytes() != marker * MiB:
            raise ValueError("copy isolation failure")


def run_scratch(home, sample, state):
    scratch = tempfile.TemporaryDirectory(dir=home, prefix=".checkpoint-proof-")
    try:
        with scratch as tmp:
            disk_proof(Path(tmp), sample)
    finally:
        state["cleanup"] = not Path(scratch.name).exists()
    if not state["cleanup"]:
        raise OSError("scratch cleanup failed")


def probe() -> dict:
    home = Path.home().resolve(strict=True)
    check_mount(
        socket.gethostname(),
        os.geteuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", home),
    )
    if home.parent != Path("/home") or home.stat().st_uid != os.geteuid():
        raise ValueError("unexpected home directory")
    samples = []

    def sample():
        usage = parse_usage(command("btrfs", "filesystem", "usage", "-b", "/home"))
        samples.append(usage)
        admit(usage, PEAK, samples[0])

    sample()
    with status_lock(home / ".terraphim-checkpoint-probe.json") as lock:
        state = dict(
            status="running",
            started=datetime.now(timezone.utc).isoformat(),
            synthetic=True,
            peak_budget_bytes=PEAK,
            cleanup=False,
        )
        write_status(lock, state)
        try:
            run_scratch(home, sample, state)
            sample()
            state["status"] = "passed"
        except (Exception, KeyboardInterrupt) as exc:
            state.update(status="failed", error=type(exc).__name__)
            raise
        finally:
            state.update(
                samples=[asdict(s) for s in samples],
                observed_free_drop=max(samples[0].free - s.free for s in samples),
                observed_metadata_growth=max(
                    s.metadata_used - samples[0].metadata_used for s in samples
                ),
            )
            result = write_status(lock, state)
    return result


if __name__ == "__main__":
    try:
        print(json.dumps(probe(), indent=2))
    except (Exception, KeyboardInterrupt) as exc:
        print(
            json.dumps(
                {
                    "status": "failed",
                    "error": type(exc).__name__,
                    "reason": str(exc)
                    if isinstance(exc, ValueError)
                    else "probe refused or interrupted",
                }
            )
        )
        sys.exit(1)
