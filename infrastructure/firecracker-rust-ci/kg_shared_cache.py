"""One operator-owned pre-test checkpoint. Caller holds the checkpoint JSON lock."""

import json
import os
from pathlib import Path
import re
import stat

from kg_base import check_disk, disk_identity, require
from kg_recovery import clone
from kg_workspace import WORK_MB, fingerprint, private_json

SCHEMA = "kg-shared-v1"
SLOTS = ("checkpoint-0.ext4", "checkpoint-1.ext4")


def _validate(cache, binding, revision):
    info = cache.lstat()
    require(
        cache.resolve() == cache
        and info.st_mode == stat.S_IFDIR | 0o700
        and info.st_uid == os.getuid(),
        "unsafe shared cache",
    )
    require(
        isinstance(binding, str)
        and re.fullmatch("[0-9a-f]{64}", binding)
        and isinstance(revision, str)
        and re.fullmatch("[0-9a-f]{40}", revision),
        "invalid checkpoint keys",
    )


def _identity(path):
    identity = disk_identity(path)
    require(
        identity[2] == WORK_MB << 20 and stat.S_IMODE(path.lstat().st_mode) == 0o400,
        "invalid checkpoint size or mode",
    )
    return list(identity)


def _record(binding, revision, disk):
    fields = dict(
        schema=SCHEMA,
        binding=binding,
        revision=revision,
        disk=disk.name,
        identity=_identity(disk),
    )
    return dict(**fields, checksum=fingerprint(fields))


def select(cache: Path, binding: str, revision: str) -> tuple[Path | None, str]:
    """Validate the small receipt and stat its exact disk. Never scan a layer."""
    _validate(cache, binding, revision)
    pointer = cache / "current.json"
    if not os.path.lexists(pointer):
        require(
            not any(os.path.lexists(cache / slot) for slot in SLOTS),
            "missing checkpoint pointer",
        )
        return None, "seed"
    record, _ = private_json(pointer)
    previous = record.get("revision")
    _validate(cache, binding, previous)
    require(record.get("disk") in SLOTS, "invalid checkpoint slot")
    disk = cache / record["disk"]
    require(record == _record(binding, previous, disk), "checkpoint drift")
    return disk, "binary" if previous == revision else "cache"


def _sync(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _discard(path):
    # Only the inactive slot and pending pointer are reserved scratch names.
    if os.path.lexists(path):
        info = path.lstat()
        require(
            stat.S_ISREG(info.st_mode)
            and info.st_nlink == 1
            and info.st_uid == os.getuid(),
            "unsafe checkpoint scratch",
        )
        path.unlink()


def publish(cache: Path, binding: str, revision: str, saved: Path) -> None:
    """Verify the inactive reflink, then make the pointer durable before retiring its predecessor."""
    current, _ = select(cache, binding, revision)
    require(
        saved.name == "checkpoint.ext4" and saved.resolve() == saved,
        "unexpected checkpoint source",
    )
    original = _identity(saved)
    disk = cache / SLOTS[int(current == cache / SLOTS[0])]
    pending = cache / "current.tmp"
    _discard(pending)
    _discard(disk)
    try:
        clone(saved, disk)
        disk.chmod(0o400)
        record = _record(binding, revision, disk)
        check_disk(disk)
        require(
            _identity(saved) == original and _identity(disk) == record["identity"],
            "checkpoint changed during verification",
        )
        _sync(disk)
        with pending.open("x") as stream:
            os.fchmod(stream.fileno(), 0o600)
            json.dump(record, stream, sort_keys=True)
            stream.flush()
            os.fsync(stream.fileno())
        _sync(cache)
        pending.replace(cache / "current.json")
    except Exception:
        _discard(pending)
        _discard(disk)
        raise
    _sync(cache)
    if current is not None:
        current.unlink()
        _sync(cache)
