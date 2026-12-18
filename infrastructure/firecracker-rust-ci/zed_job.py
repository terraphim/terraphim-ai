"""Pinned Zed shadow replay and recovery from private per-assignment evidence."""

import hashlib
import hmac
import math
from pathlib import Path
import re

import catalog_active as worker
from kg_base import disk_identity, require
from kg_workspace import fingerprint, private_json
from zed_source import REVISION
import zed_trial as trial
import zed_suite

RECEIPT = "199a725e71c4ad1a285cc673574495af9f95d731c78b05b6de7597c4c2869641"
PUBLIC = (
    "sha",
    "run",
    "boot",
    "tests",
    "ignored",
    "digest",
    "seconds",
    "build_events",
    "wasm_sha256",
    "wasm_bytes",
    "python_tests",
    "doctests",
)


def binding():
    require(worker.ZED and Path.cwd() == worker.HERE, "wrong Zed installation")
    doc, receipt = private_json(trial.core.PROOF.absolute())
    require(
        hmac.compare_digest(receipt, RECEIPT)
        and doc["key"] == trial.recipe()
        and doc["identity"] == list(disk_identity(trial.core.DISK)),
        "Zed layer drift",
    )
    return receipt


def _folder(run, revision):
    require(
        revision == REVISION
        and isinstance(run, str)
        and re.fullmatch("[1-9][0-9]{0,15}", run),
        "invalid Zed assignment",
    )
    return worker.STATE / f"active-{run}" / "started"


def _check(report, run, revision, receipt, raw, native):
    require(isinstance(report, dict), "missing Zed report")
    seconds = report.get("seconds")
    require(
        type(seconds) is float and math.isfinite(seconds) and 0 < seconds <= 600,
        "invalid Zed duration",
    )
    text = raw.decode().replace("\r\n", "\n")
    evidence = trial.evidence(text, False)
    stamps = [float(t) for _, t in evidence["phases"]]
    require(
        stamps == sorted(stamps) and 0 <= stamps[0] and stamps[-1] <= seconds,
        "invalid Zed phases",
    )
    expected = dict(
        evidence,
        **zed_suite.compare(native.decode(), text),
        revision=trial.REVISION,
        bake=False,
        seconds=seconds,
        run=run,
        sha=revision,
        log_sha256=hashlib.sha256(raw).hexdigest(),
    )
    expected["binding"] = fingerprint([receipt, expected])
    require(
        hmac.compare_digest(fingerprint(report), fingerprint(expected)),
        "Zed report drift",
    )


def validate(report, run, revision):
    folder = _folder(run, revision)
    _check(
        report,
        run,
        revision,
        binding(),
        worker._log(folder),
        Path("native.log").read_bytes(),
    )


def execute(run, revision, folder):
    require(folder == _folder(run, revision), "wrong Zed attempt")
    worker._private_attempt(folder)
    require(not any(folder.iterdir()), "Zed attempt already used")
    receipt = binding()
    result = trial.trial(False, evidence_dir=folder)
    report = dict(
        result,
        run=run,
        sha=revision,
        log_sha256=hashlib.sha256(worker._log(folder, durable=True)).hexdigest(),
    )
    report["binding"] = fingerprint([receipt, report])
    validate(report, run, revision)
    return report


def public(report):
    return {name: report[name] for name in PUBLIC}
