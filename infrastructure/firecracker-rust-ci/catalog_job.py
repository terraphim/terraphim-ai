"""Single pinned small-project shadow assignment. Recovery validates but never runs a VM."""

from contextlib import chdir
import hashlib
import hmac
import math
import os
from pathlib import Path
import re

import small_auto
import small_inventory
import small_layer
import small_trial
import small_suite
import core_trial
from small_suite import compare
from kg_active import _sync
from catalog_active import PROJECT, META, STATE
from kg_base import disk_identity, require
from kg_shared_runner import private_dir
from kg_workspace import fingerprint, private_json

if META:
    from meta_source import REVISION
else:
    REVISION = small_trial.REVISIONS["catalog"]
CANDIDATE = "e319d0a0de9b8043ee98cc1b7910cb0195fe855671dbbab46013c35ba6895b86"

PUBLIC = (
    "sha",
    "run",
    "boot",
    "tests",
    "ignored",
    "digest",
    "seconds",
    "build_events",
)
INVENTORY = dict(
    tests=22,
    ignored=0,
    digest="5eed529c79df4453760cdfc70ab3d3060e69b0364fc0096bf86bae57efdfa295",
)


if META:
    CANDIDATE = "e47f76e43b92a43fa05d8a503695eea55f1ab51399f78a427139735beea2d539"
    INVENTORY = dict(
        tests=28,
        ignored=0,
        digest="f31eb0470aaa998e9bc8bfb971f4837c0d503aa0f40ea9232b68952b4f448aa9",
    )


LAYER = small_layer.PINS[PROJECT]
LAYER_DIR = Path.home() / ".local/share/fc-r27" / PROJECT


def _layer(revision):
    require(revision in (REVISION, LAYER["workflow"]), "unapproved shadow assignment")
    return revision != REVISION


def _automatic(revision):
    return revision not in (REVISION, LAYER["workflow"])


def _folder(run, revision):
    require(
        isinstance(run, str)
        and re.fullmatch("[1-9][0-9]{0,15}", run)
        and small_auto.valid(revision),
        "unapproved shadow assignment",
    )
    return STATE / f"active-{run}" / "started"


def _binding(key, disk, proof, candidate=CANDIDATE):
    doc, receipt = private_json(proof)
    identity = list(disk_identity(disk))
    require(
        set(doc) == {"key", "identity", "sha256"}
        and doc["key"] == key
        and doc["identity"] == identity
        and identity[2] == (3 if META else 2) << 30
        and doc["sha256"] == candidate,
        "invalid shadow checkpoint",
    )
    return receipt


def binding(revision=REVISION):
    """Bind the full private receipt, including the sealed disk SHA and identity."""
    if _layer(revision):
        private_dir(LAYER_DIR)
        guest = hashlib.sha256(small_layer.script(PROJECT).encode()).hexdigest()
        return _binding(
            small_layer.recipe(PROJECT, guest),
            LAYER_DIR / core_trial.DISK,
            LAYER_DIR / core_trial.PROOF,
            LAYER["disk"],
        )
    return _binding(small_trial.recipe(PROJECT), core_trial.DISK, core_trial.PROOF)


def _private_attempt(folder):
    for path in (folder.parent.parent, folder.parent, folder):
        private_dir(path)


def _log(folder, *, durable=False):
    _private_attempt(folder)
    path = folder / "guest.log"
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as file:
        info = os.fstat(fd)
        require(
            info.st_mode == 0o100600
            and info.st_uid == os.getuid()
            and info.st_nlink == 1
            and 0 < info.st_size < 16 << 20,
            "unsafe shadow guest log",
        )
        data = file.read(16 << 20)
        if durable:
            # Persist evidence before the supervisor publishes completion.
            os.fsync(fd)
            _sync(folder)
        after = path.lstat()
        require(
            len(data) == info.st_size
            and os.path.samestat(info, after)
            and after.st_ctime_ns == info.st_ctime_ns,
            "shadow guest log changed",
        )
    return data


def _check(report, run, revision, receipt, raw, native, *, extra=None):
    auto = _automatic(revision)
    require(auto == (extra is not None), "wrong automatic evidence")
    extra = extra or {}
    require(
        isinstance(report, dict)
        and set(report)
        == set(PUBLIC)
        | set(extra)
        | {"revision", "bake", "phases", "binding", "log_sha256"},
        "unexpected shadow report",
    )
    seconds = report["seconds"]
    require(
        type(seconds) in (float, int) and 0 < seconds <= 600 and math.isfinite(seconds),
        "invalid shadow duration",
    )
    require(
        isinstance(report["boot"], str)
        and re.fullmatch(
            "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
            report["boot"],
        ),
        "invalid shadow boot",
    )
    layer = auto or _layer(revision)
    expected_native = LAYER["native"] if layer else small_suite.PINS[PROJECT]
    require(
        hmac.compare_digest(hashlib.sha256(native).hexdigest(), expected_native),
        "native evidence drift",
    )
    text = raw.decode().replace("\r\n", "\n")
    guest = (small_layer.inspect if layer else small_trial.evidence)(
        PROJECT, text, False
    )
    stamps = [float(t) for _, t in guest["phases"]]
    require(
        stamps == sorted(stamps) and 0 <= stamps[0] and stamps[-1] <= seconds,
        "invalid shadow phases",
    )
    if auto:
        inventory = small_inventory.check(PROJECT, text, native.decode())
    elif layer:
        inventory = small_layer.compare(PROJECT, native.decode(), text)
    else:
        inventory = compare(PROJECT, native.decode(), text)
        require(inventory == INVENTORY, "Shadow suite drift")
    expected = dict(
        guest,
        **inventory,
        **extra,
        revision=revision
        if auto
        else (LAYER["revision"] if layer else small_trial.REVISIONS[PROJECT]),
        bake=False,
        seconds=seconds,
        run=run,
        sha=revision,
        log_sha256=hashlib.sha256(raw).hexdigest(),
    )
    expected["binding"] = fingerprint([receipt, expected])
    # Canonical JSON accepts tuple phases before serialization and lists on recovery,
    # but never Python's equivalent bool/int or float/int values.
    require(
        fingerprint(report) == fingerprint(expected),
        "Shadow report differs from recorded evidence",
    )


def validate(report, run, revision):
    """Recheck a completed assignment against the original private evidence."""
    folder = _folder(run, revision)
    auto = _automatic(revision)
    if auto:
        require(
            isinstance(report, dict) and set(small_auto.EXTRA) <= report.keys(),
            "missing automatic report",
        )
        receipt, extra = small_auto.proof(PROJECT, revision, run)
    else:
        receipt, extra = binding(revision), None
    _check(
        report,
        run,
        revision,
        receipt,
        _log(folder),
        (
            (LAYER_DIR if auto or _layer(revision) else Path.cwd()) / "native.log"
        ).read_bytes(),
        extra=extra,
    )


def execute(run, revision, folder: Path):
    """Run a single warm trial in this assignment's unused private directory."""
    require(
        folder == _folder(run, revision), f"wrong {PROJECT.title()} attempt directory"
    )
    _private_attempt(folder)
    require(not any(folder.iterdir()), "shadow attempt already used")
    if _automatic(revision):
        trial, receipt = small_auto.trial(PROJECT, revision, run, folder)
    elif _layer(revision):
        receipt = binding(revision)
        # The isolated worker runs only one assignment. Keep the listener and
        # all recovery checks in their original installation directory.
        with chdir(LAYER_DIR):
            trial = small_layer.trial(PROJECT, False, evidence_dir=folder)
    else:
        receipt = binding(revision)
        trial = small_trial.trial(PROJECT, False, evidence_dir=folder)
    report = dict(
        trial,
        run=run,
        sha=revision,
        log_sha256=hashlib.sha256(_log(folder, durable=True)).hexdigest(),
    )
    report["binding"] = fingerprint([receipt, report])
    validate(report, run, revision)
    return report


def public(report):
    """Expose only the fixed provider fields of a validated report."""
    fields = PUBLIC + small_auto.EXTRA if _automatic(report["sha"]) else PUBLIC
    return {name: report[name] for name in fields}
