"""Exact-source, optimized ACP replay. No implicit provisioning or task shell."""

import json
import math
import re

import acp_pretest as p
import acp_source
import acp_select
import acp_prime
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


def source_route(run, revision):
    from acp_listener import STATE, route_path

    receipt, _ = p.a.w.private_json(STATE / run)
    expect(receipt, run=run, sha=revision)
    record, _ = p.a.w.private_json(route_path(STATE, (run, revision, receipt["task"])))
    expect(record, **receipt)
    require(record["event"] in ("push", "main"), "unexpected source event")
    return record["event"] == "main"


def binding(revision=REVISION, *, main=False):
    a = p.a
    require(a.MATCHED and a.SOURCE == RELEASE, "wrong ACP source or profile")
    parent = a.verified_disk(a.base_key())
    key = dict(schema="acp-pretest-v1", parent=parent, script=sha(p.SCRIPT))
    if revision != REVISION:
        require(acp_source.valid(revision), "bad source revision")
        p.select("same", key)
        _, proof = a.w.private_json(p.PROOF)
        return fingerprint(
            dict(
                recipe=key,
                checkpoint=proof,
                selector=sha(acp_select.SCRIPT),
                prime=sha(acp_prime.SCRIPT),
                revision=revision,
                base=acp_source.RELEASE if main else acp_source.BASE,
                main=main,
            )
        )
    p.select("same", key)
    _, receipt = a.w.private_json(p.PROOF)
    return fingerprint(dict(receipt=receipt, revision=REVISION, source=RELEASE))


def evidence_binding(base, report):
    mode = "workspace" if report["mode"] == "primed" else report["mode"]
    if mode in ("workspace", "generation"):
        return fingerprint({"base": base, mode: report[mode + "_proof"]})
    return base


def validate(report, run, revision):
    require(
        acp_source.valid(revision)
        and isinstance(run, str)
        and re.fullmatch(r"[1-9][0-9]{0,15}", run),
        "invalid assignment",
    )
    mode = report.get("mode")
    layer = "workspace" if mode == "primed" else mode
    extra = {layer, layer + "_proof"} if layer in ("generation", "workspace") else set()
    require(
        set(report)
        == set(PUBLIC)
        | extra
        | {"binding", "cleanup", "phases", "seconds", "validation_ms"},
        "unexpected fields",
    )
    source = revision != REVISION
    if source:
        require(
            type(report["tests"]) is int
            and report["tests"] >= 137
            and re.fullmatch("[0-9a-f]{64}", report["digest"]),
            "invalid source inventory",
        )
        require(
            mode in ("generation", "selective", "workspace", "primed"),
            "invalid ACP mode",
        )
        count = report["workspace_builds"]
        require(
            type(count) is int
            and 0 <= count <= 8
            and (mode != "generation" or count == 8)
            and (mode != "workspace" or count == 0)
            and (mode != "primed" or count > 0),
            "invalid ACP compilation count",
        )
    expect(
        report,
        run=run,
        sha=revision,
        mode=report["mode"] if source else "same",
        tests=report["tests"] if source else 137,
        ignored=0,
        digest=report["digest"] if source else p.SUITES["same"],
        workspace_builds=report["workspace_builds"] if source else 0,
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
        and 0 < report["seconds"] <= report["total_s"] <= (540 if source else 180)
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
    main = source and source_route(run, revision)
    expected = binding(revision, main=main)
    if mode == "generation":
        import acp_generation as gen

        proof = gen.proof(report["generation"])
        require(report["generation_proof"] == proof, "generation changed")
    elif layer == "workspace":
        import acp_workspace

        key = report["workspace"]
        require(
            isinstance(key, str) and re.fullmatch("[0-9a-f]{64}", key),
            "invalid workspace key",
        )
        require(
            report["workspace_proof"] == acp_workspace.proof(key), "workspace changed"
        )
    require(report["binding"] == evidence_binding(expected, report), "stale evidence")


def execute(run, revision, folder):
    require(
        acp_source.valid(revision) and re.fullmatch(r"[1-9][0-9]{0,15}", run),
        "unapproved job",
    )
    private_dir(folder)
    require(not any(folder.iterdir()), "attempt already used")
    main = revision != REVISION and source_route(run, revision)
    before = binding(revision, main=main)
    if revision == REVISION:
        result = p.run("same", evidence=folder)
    else:
        result = p.run("control", evidence=folder, revision=revision, main=main)
    report = dict(
        result,
        run=run,
        sha=revision,
        binding=evidence_binding(before, result),
        cleanup=True,
    )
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
