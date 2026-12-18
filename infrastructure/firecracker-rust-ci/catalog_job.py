"""Single pinned Catalog shadow assignment. Recovery validates but never runs a VM."""

import hashlib
import hmac
import math
import os
from pathlib import Path
import re

import small_trial
import small_suite
import core_trial
from small_suite import compare
from kg_active import _sync
from kg_base import HOME, disk_identity, require
from kg_shared_runner import private_dir
from kg_workspace import fingerprint, private_json

REVISION = small_trial.REVISIONS["catalog"]
CANDIDATE = "e319d0a0de9b8043ee98cc1b7910cb0195fe855671dbbab46013c35ba6895b86"
STATE = HOME / ".local/state/terraphim-catalog-shadow"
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


def _folder(run, revision):
    require(
        isinstance(run, str)
        and re.fullmatch("[1-9][0-9]{0,15}", run)
        and revision == REVISION,
        "unapproved Catalog assignment",
    )
    return STATE / f"active-{run}" / "started"


def _binding(key, disk, proof):
    doc, receipt = private_json(proof)
    identity = list(disk_identity(disk))
    require(
        set(doc) == {"key", "identity", "sha256"}
        and doc["key"] == key
        and doc["identity"] == identity
        and identity[2] == 2 << 30
        and doc["sha256"] == CANDIDATE,
        "invalid Catalog checkpoint",
    )
    return receipt


def binding():
    """Bind the full private receipt, including the sealed disk SHA and identity."""
    return _binding(small_trial.recipe("catalog"), core_trial.DISK, core_trial.PROOF)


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
            "unsafe Catalog guest log",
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
            "Catalog guest log changed",
        )
    return data


def _check(report, run, revision, receipt, raw, native):
    require(
        isinstance(report, dict)
        and set(report)
        == set(PUBLIC) | {"revision", "bake", "phases", "binding", "log_sha256"},
        "unexpected Catalog report",
    )
    seconds = report["seconds"]
    require(
        type(seconds) in (float, int) and 0 < seconds <= 600 and math.isfinite(seconds),
        "invalid Catalog duration",
    )
    require(
        isinstance(report["boot"], str)
        and re.fullmatch(
            "[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
            report["boot"],
        ),
        "invalid Catalog boot",
    )
    require(
        hmac.compare_digest(
            hashlib.sha256(native).hexdigest(), small_suite.PINS["catalog"]
        ),
        "native evidence drift",
    )
    text = raw.decode().replace("\r\n", "\n")
    guest = small_trial.evidence("catalog", text, False)
    stamps = [float(t) for _, t in guest["phases"]]
    require(
        stamps == sorted(stamps) and 0 <= stamps[0] and stamps[-1] <= seconds,
        "invalid Catalog phases",
    )
    require(
        compare("catalog", native.decode(), text) == INVENTORY, "Catalog suite drift"
    )
    expected = dict(
        guest,
        **INVENTORY,
        revision=REVISION,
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
        "Catalog report differs from recorded evidence",
    )


def validate(report, run, revision):
    """Recheck a completed assignment against the original private evidence."""
    folder = _folder(run, revision)
    _check(
        report, run, revision, binding(), _log(folder), Path("native.log").read_bytes()
    )


def execute(run, revision, folder: Path):
    """Run a single warm trial in this assignment's unused private directory."""
    require(folder == _folder(run, revision), "wrong Catalog attempt directory")
    _private_attempt(folder)
    require(not any(folder.iterdir()), "Catalog attempt already used")
    receipt = binding()
    trial = small_trial.trial("catalog", False, evidence_dir=folder)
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
    return {name: report[name] for name in PUBLIC}
