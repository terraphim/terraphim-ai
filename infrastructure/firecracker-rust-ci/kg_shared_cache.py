"""Current and two previous distinct pre-test checkpoints. Caller holds the checkpoint JSON lock."""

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
# Two retained images and one spare for staging. A v1 pointer selects both
# the active image and its sidecar; never overwrite a referenced file.
HISTORY = ("previous-0.ext4", "previous-1.ext4", "previous-2.ext4")
INDEX = dict(zip(SLOTS, ("history-0.json", "history-1.json"), strict=True))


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


def _index(current, entries):
    fields = dict(current=current["checksum"], entries=entries)
    return dict(**fields, checksum=fingerprint(fields))


def _load(cache, binding, revision):
    _validate(cache, binding, revision)
    pointer = cache / "current.json"
    if not os.path.lexists(pointer):
        require(
            not any(
                os.path.lexists(cache / name)
                for name in (*SLOTS, *HISTORY, *INDEX.values())
            ),
            "missing checkpoint pointer",
        )
        return None, []
    current, _ = private_json(pointer)
    require(
        current.get("disk") in SLOTS and "checksum" in current,
        "invalid checkpoint pointer",
    )
    sidecar = cache / INDEX[current["disk"]]
    if os.path.lexists(sidecar):
        index, _ = private_json(sidecar)
        entries = index.get("entries")
        require(
            isinstance(entries, list)
            and len(entries) <= 2
            and index == _index(current, entries),
            "history index drift",
        )
    else:
        # Only an untouched v1 store may lack a history index.
        require(
            not any(
                os.path.lexists(cache / name) for name in (*HISTORY, *INDEX.values())
            ),
            "missing history index",
        )
        entries = []
    revisions, disks = set(), set()
    for record in [current, *entries]:
        require(isinstance(record, dict), "invalid checkpoint record")
        previous = record.get("revision")
        _validate(cache, binding, previous)
        name = record.get("disk")
        require(
            name in (SLOTS if record is current else HISTORY)
            and name not in disks
            and previous not in revisions,
            "invalid or duplicate checkpoint",
        )
        require(record == _record(binding, previous, cache / name), "checkpoint drift")
        revisions.add(previous)
        disks.add(name)
    return current, entries


def select(cache: Path, binding: str, revision: str) -> tuple[Path | None, str]:
    """Validate only bounded metadata. An exact-SHA miss always uses current."""
    current, entries = _load(cache, binding, revision)
    if current is None:
        return None, "seed"
    for record in [current, *entries]:
        if record["revision"] == revision:
            return cache / record["disk"], "binary"
    return cache / current["disk"], "cache"


def _sync(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _discard(path):
    # Only called for reserved names outside the active generation.
    if os.path.lexists(path):
        info = path.lstat()
        require(
            stat.S_ISREG(info.st_mode)
            and info.st_nlink == 1
            and info.st_uid == os.getuid(),
            "unsafe checkpoint scratch",
        )
        path.unlink()


def _replace_json(path, record):
    pending = path.with_suffix(".tmp")
    _discard(pending)
    try:
        with pending.open("x") as stream:
            os.fchmod(stream.fileno(), 0o600)
            json.dump(record, stream, sort_keys=True)
            stream.flush()
            os.fsync(stream.fileno())
        pending.replace(path)
    except Exception:
        _discard(pending)
        raise


def _snapshot(source, identity, dest, binding, revision, *, verify):
    clone(source, dest)
    dest.chmod(0o400)
    record = _record(binding, revision, dest)
    if verify:
        check_disk(dest)
    require(
        _identity(source) == identity and _identity(dest) == record["identity"],
        "checkpoint changed during verification",
    )
    _sync(dest)
    return record


def publish(cache: Path, binding: str, revision: str, saved: Path) -> None:
    """Stage history beside the inactive slot; v1 current.json is the sole commit point."""
    current, entries = _load(cache, binding, revision)
    require(
        saved.name == "checkpoint.ext4" and saved.resolve() == saved,
        "unexpected checkpoint source",
    )
    original = _identity(saved)
    active = current["disk"] if current else None
    if current and not os.path.lexists(cache / INDEX[active]):
        # Anchor a legacy generation before staging anything that could survive a crash.
        _replace_json(cache / INDEX[active], _index(current, []))
        _sync(cache)
    slot = next(name for name in SLOTS if name != active)
    disk = cache / slot
    sidecar = cache / INDEX[slot]
    retained = [r for r in entries if r["revision"] != revision]
    used = {r["disk"] for r in entries}
    spare = cache / next(name for name in HISTORY if name not in used)
    for scratch in (disk, sidecar, spare):
        _discard(scratch)
    try:
        record = _snapshot(saved, original, disk, binding, revision, verify=True)
        if current and current["revision"] != revision:
            # The old current was already verified. Reflink it rather than rename it:
            # a rename changes ctime and breaks the still-active v1 receipt.
            archive = _snapshot(
                cache / active,
                current["identity"],
                spare,
                binding,
                current["revision"],
                verify=False,
            )
            retained = [archive, *retained[:1]]
        _replace_json(sidecar, _index(record, retained))
        _sync(cache)
        _replace_json(cache / "current.json", record)
    except Exception:
        for scratch in (disk, sidecar, spare):
            _discard(scratch)
        raise
    _sync(cache)
    # Only now can the previous generation be retired. Sweep fixed reserved
    # names, not directory contents, including leftovers from a prior interruption.
    keep = {slot, INDEX[slot], *(r["disk"] for r in retained)}
    for name in (*SLOTS, *INDEX.values(), *HISTORY):
        if name not in keep:
            _discard(cache / name)
    _sync(cache)
