"""Two verified KG generations, one atomic pointer. Caller holds the checkpoint lock."""

from dataclasses import dataclass
import json
import os
import re
import tempfile

import kg_workspace as w
from kg_baked import baked_proof
from kg_base import require

SCHEMA = "kg-generation-v1"
_DIGESTS = {
    "checksum",
    "inputs",
    "cases_sha256",
    "receipt_sha256",
    "root_key",
    "dependency_key",
}
_FIELDS = _DIGESTS | {"schema", "generation", "baseline", "revision", "lock", "tests"}


@dataclass(frozen=True)
class State:
    active: dict | None = None
    previous: dict | None = None
    retiring: dict | None = None
    hold: bool = False


def private(path):
    info = path.lstat()
    require(
        path.resolve() == path
        and info.st_mode == 0o40700
        and info.st_uid == os.getuid(),
        "unsafe generation directory",
    )


def sync(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def publish(store, doc):
    # A single rename, with no window where history and active disagree.
    with tempfile.NamedTemporaryFile(mode="w", dir=store, delete=False) as stream:
        json.dump(doc, stream, sort_keys=True)
        stream.flush()
        os.fsync(stream.fileno())
    os.replace(stream.name, store / "current.json")
    sync(store)


def _checked(doc):
    require(isinstance(doc, dict), "invalid generation pointer")
    fields = doc.copy()
    checksum = fields.pop("checksum", None)
    require(checksum == w.fingerprint(fields), "generation checksum mismatch")
    return fields


def _signed(fields):
    return dict(fields, checksum=w.fingerprint(fields))


def _pointer(doc):
    _checked(doc)
    require(
        set(doc) == _FIELDS
        and doc["schema"] == SCHEMA
        and doc["lock"] == w.LOCK
        and type(doc["tests"]) is int
        and doc["tests"] > 0
        and all(isinstance(doc[k], str) for k in _FIELDS - {"tests"})
        and re.fullmatch(r"gen-[a-z0-9_]+", doc["generation"])
        and all(re.fullmatch("[a-f0-9]{40}", doc[k]) for k in ("baseline", "revision"))
        and all(re.fullmatch("[a-f0-9]{64}", doc[k]) for k in _DIGESTS),
        "invalid generation pointer",
    )
    return doc


def verify(folder, pointer):
    private(folder)
    inputs = pointer["inputs"]
    receipt = w.load_receipt(folder / f"verified-{inputs}.json", inputs)
    require(
        w.fingerprint(receipt) == pointer["receipt_sha256"]
        and receipt["kernel"] == w.kernel_identity()
        and receipt["root"]["key"] == pointer["root_key"]
        and receipt["deps"]["key"] == pointer["dependency_key"],
        "generation receipt drift",
    )
    return baked_proof(folder, receipt)


def read(store):
    """Read a legacy pointer or a flat v1 pointer with bounded retention metadata."""
    if not os.path.lexists(store):
        return State()
    private(store)
    path = store / "current.json"
    if not os.path.lexists(path):
        return State()
    raw, _ = w.private_json(path)
    fields = _checked(raw)
    if "retention" not in fields:
        return State(_pointer(raw))
    meta = fields.pop("retention")
    require(
        isinstance(meta, dict)
        and set(meta) == {"previous", "retiring", "hold"}
        and type(meta["hold"]) is bool,
        "invalid retention metadata",
    )
    state = State(_pointer(_signed(fields)), **meta)
    names = {state.active["generation"]}
    for doc in (state.previous, state.retiring):
        if doc is not None:
            name = _pointer(doc)["generation"]
            require(name not in names, "duplicate generation")
            names.add(name)
    require(
        state.previous is not None and not (state.hold and state.retiring),
        "invalid retention state",
    )
    return state


def _write(store, state):
    doc = state.active
    if state.previous is not None:
        retention = dict(
            previous=state.previous, retiring=state.retiring, hold=state.hold
        )
        doc = _signed(dict(_checked(doc), retention=retention))
    publish(store, doc)
    require(read(store) == state, "promotion readback failed")


def _inventory(store, doc):
    """Only receipt-bound files may be retired. Reject logs and unknown children."""
    folder = store / _pointer(doc)["generation"]
    audit = verify(folder, doc)
    files = {f"verified-{doc['inputs']}.json", f"baked-{audit['binding']}.json"}
    layers = {f"root-{doc['root_key']}", f"deps-{doc['dependency_key']}"}
    require(set(os.listdir(folder)) == files | layers, "unexpected generation contents")
    for layer in layers:
        require(
            set(os.listdir(folder / layer)) == {"disk.ext4", "manifest.json"},
            "unexpected layer contents",
        )
    return folder, files, layers


def _exact(store, state, *extra):
    expected = {"current.json"} if state.active else set()
    for doc in (state.active, state.previous, *extra):
        if doc is not None:
            name = _pointer(doc)["generation"]
            require(name not in expected, "duplicate generation")
            expected.add(name)
            _inventory(store, doc)
    require(
        set(os.listdir(store)) == expected,
        "untracked generation; operator review required",
    )


def admission(store):
    """Allow exactly one temporary candidate beside the validated retained set."""
    state = read(store)
    require(not state.hold, "rollback hold; operator approval required")
    require(state.retiring is None, "finish pending retirement first")
    _exact(store, state)
    return state


def adopt(store, evidence):
    """Attach an explicitly supplied private v1 pointer to an existing active generation."""
    state = read(store)
    require(state.active and state.previous is None, "expected one active generation")
    previous, _ = w.private_json(evidence)
    _exact(store, state, previous)
    _write(store, State(state.active, previous))
    return state.active


def commit(store, prior, candidate):
    """Publish the new pair and a durable retirement intent before any deletion."""
    require(
        read(store) == prior and not prior.hold and not prior.retiring,
        "generation state changed",
    )
    _exact(store, prior, candidate)
    _write(store, State(candidate, prior.active, prior.previous))


def finish(store):
    """Resume only an intact retirement or a completed removal. Partial trees fail closed."""
    state = read(store)
    require(state.retiring is not None, "no pending retirement")
    # A previous invocation may have failed its directory fsync after rename.
    # Make the journal durable again before following the retirement intent.
    sync(store)
    old = store / state.retiring["generation"]
    if os.path.lexists(old):
        _exact(store, state, state.retiring)
        require(read(store) == state, "retirement state changed")
        folder, files, layers = _inventory(store, state.retiring)
        for layer in layers:
            for child in ("disk.ext4", "manifest.json"):
                (folder / layer / child).unlink()
            (folder / layer).rmdir()
        for child in files:
            (folder / child).unlink()
        folder.rmdir()
    sync(store)
    _exact(store, state)
    _write(store, State(state.active, state.previous))
    return state.active


def promote(store, prior, candidate):
    commit(store, prior, candidate)
    if prior.previous:
        finish(store)


def _pair(store, active, previous):
    state = read(store)
    require(
        state.previous
        and not state.retiring
        and state.active["revision"] == active
        and state.previous["revision"] == previous,
        "unexpected rollback pair",
    )
    _exact(store, state)
    return state


def rollback(store, active, previous):
    """Swap the verified pair and inhibit automatic promotion until explicit resume."""
    state = _pair(store, active, previous)
    _write(store, State(state.previous, state.active, hold=True))
    return state.previous


def resume(store, active, previous):
    state = _pair(store, active, previous)
    require(state.hold, "no rollback hold")
    _write(store, State(state.active, state.previous))
    return state.active
