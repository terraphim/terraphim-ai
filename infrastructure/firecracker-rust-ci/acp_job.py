"""Exact-source, optimized ACP replay. No implicit provisioning or task shell."""

import json
import math
import re

import acp_pretest as p
from acp_listener import REVISION
from acp_native import STEPS
from kg_base import require, sha
from kg_shadow import expect
from kg_shared_runner import private_dir
from kg_workspace import fingerprint

# git archive of REVISION excluding only .gitea/workflows/acp-shadow.yml.
RELEASE = "0123668312833ec0fd6934901505f74ff6128dd59cf06bdf7c407815f5245b23"
PUBLIC = (
    "run",
    "sha",
    "boot",
    "total_s",
    "mode",
    "tests",
    "ignored",
    "digest",
    "workspace_builds",
    "dependency_builds",
)


def binding():
    a = p.a
    require(a.MATCHED and a.SOURCE == RELEASE, "wrong ACP source or profile")
    parent = a.verified_disk(a.base_key())
    key = dict(schema="acp-pretest-v1", parent=parent, script=sha(p.SCRIPT))
    p.select("same", key)
    _, receipt = a.w.private_json(p.PROOF)
    return fingerprint(dict(receipt=receipt, revision=REVISION, source=RELEASE))


def validate(report, run, revision):
    require(
        revision == REVISION
        and isinstance(run, str)
        and re.fullmatch(r"[1-9][0-9]{0,15}", run),
        "invalid assignment",
    )
    require(
        set(report)
        == set(PUBLIC) | {"binding", "cleanup", "phases", "seconds", "validation_ms"},
        "unexpected fields",
    )
    expect(
        report,
        run=run,
        sha=revision,
        mode="same",
        tests=137,
        ignored=0,
        digest=p.SUITES["same"],
        workspace_builds=0,
        dependency_builds=0,
        cleanup=True,
    )
    require(
        re.fullmatch(
            r"[a-f0-9]{8}-[a-f0-9]{4}-4[a-f0-9]{3}-[89ab][a-f0-9]{3}-[a-f0-9]{12}",
            report["boot"],
        ),
        "invalid boot",
    )
    require(
        all(
            type(report[k]) in (int, float) and math.isfinite(report[k])
            for k in ("seconds", "total_s", "validation_ms")
        )
        and 0 < report["seconds"] <= report["total_s"] <= 180
        and 0 <= report["validation_ms"] <= report["total_s"] * 1000,
        "invalid time",
    )
    phases = report["phases"]
    require(
        [k for k, _ in phases] == ["train", "fmt", "clippy", "test", "done"],
        "incomplete phases",
    )
    stamps = [float(t) for _, t in phases]
    require(
        all(math.isfinite(t) and 0 <= t <= 120 for t in stamps)
        and stamps == sorted(stamps),
        "invalid guest timings",
    )
    require(report["binding"] == binding(), "stale evidence")


def execute(run, revision, folder):
    require(
        revision == REVISION and re.fullmatch(r"[1-9][0-9]{0,15}", run),
        "unapproved job",
    )
    private_dir(folder)
    require(not any(folder.iterdir()), "attempt already used")
    before = binding()
    result = p.run("same", evidence=folder)
    report = dict(result, run=run, sha=revision, binding=before, cleanup=True)
    validate(report, run, revision)
    return report


def append(report, rows, steps):
    validate(report, report["run"], report["sha"])
    for i, cmd in enumerate(STEPS):
        steps.append(dict(id=i, result=1, logIndex=len(rows), logLength=1))
        rows.append(f"[Success] {cmd} (exit Some(0))")
    rows.append(
        "ACP_RESULT " + json.dumps({k: report[k] for k in PUBLIC}, sort_keys=True)
    )
    steps[-1]["logLength"] += 1
    return True
