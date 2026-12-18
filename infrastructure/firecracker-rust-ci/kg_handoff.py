"""Single-assignment Gitea handoff. Caller holds the runner's single_instance lock.

Only an executing assignment is recoverable. The marker rename is a durable
point of no return before the first log POST, not permission to retry delivery.
"""

import json
import os
import re

from kg_base import require
from kg_workspace import private_json

_ACTIVE = ".handoff-executing"
_DELIVERY = ".handoff-delivering"


def _identity(run, revision, tid):
    require(
        isinstance(run, str)
        and re.fullmatch("[1-9][0-9]{0,15}", run)
        and isinstance(revision, str)
        and re.fullmatch("[0-9a-f]{40}", revision)
        and type(tid) is int
        and 0 < tid < 2**63,
        "invalid handoff identity",
    )
    return run, revision, tid


def _read(path):
    record, _ = private_json(path)
    require(set(record) == {"run", "sha", "task"}, "invalid handoff record")
    return _identity(record["run"], record["sha"], record["task"])


def _phase(state):
    info = state.lstat()
    require(
        info.st_mode == 0o40700
        and info.st_uid == os.getuid()
        and state.resolve() == state,
        "unsafe handoff directory",
    )
    found = None
    for name in (_DELIVERY, _ACTIVE):
        try:
            (state / name).lstat()
        except FileNotFoundError:
            continue
        require(found is None, "conflicting handoff markers")
        found = name
    return found


def _sync(state):
    fd = os.open(state, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _verified(state, phase):
    job = _read(state / phase)
    require(_read(state / job[0]) == job, "handoff receipt mismatch")
    return job


def pending(state):
    """Return only interrupted execution; ambiguous delivery requires reconciliation."""
    phase = _phase(state)
    require(phase != _DELIVERY, "delivery uncertain; reconcile before restart")
    return None if phase is None else _verified(state, phase)


def start(state, run, revision, tid):
    """Persist an acknowledged running assignment before starting its worker."""
    job = _identity(run, revision, tid)
    require(_phase(state) is None, "existing handoff")
    require(_read(state / run) == job, "handoff receipt mismatch")
    fd = os.open(state / _ACTIVE, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
    with os.fdopen(fd, "w") as file:
        json.dump(dict(run=run, sha=revision, task=tid), file)
        file.flush()
        os.fsync(file.fileno())
    _sync(state)


def claim_delivery(state, run, revision, tid):
    """Irreversibly reserve the only delivery attempt before UpdateLog."""
    require(pending(state) == _identity(run, revision, tid), "wrong active handoff")
    (state / _ACTIVE).rename(state / _DELIVERY)
    _sync(state)


def finish(state, run, revision, tid):
    """Clear the delivery barrier only after verified terminal acknowledgement."""
    require(_phase(state) == _DELIVERY, "delivery not claimed")
    require(
        _verified(state, _DELIVERY) == _identity(run, revision, tid), "wrong delivery"
    )
    (state / _DELIVERY).unlink()
    _sync(state)
