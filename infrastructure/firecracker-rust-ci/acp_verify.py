"""GET-only comparison of same-revision ACP native and shadow runs."""

import argparse
from http.client import HTTPException
import json
import math
import re
import sys

from acp_native import STEPS as COMMANDS
from acp_pretest import SUITES
from acp_suite import inventory, source_inventory
from kg_base import require
from kg_pair import timestamp
import kg_shadow
from kg_shadow import expect

REPO = "terraphim/agent-communication-protocol"
BRANCH = "task/acp-fc-shadow"
PUSH_BRANCH = "task/acp-fc-auto"
DIGEST = SUITES["same"]
NAMES = (
    "Release-train check",
    "Format check",
    "Clippy (pedantic + nursery)",
    "Workspace tests",
)
SHADOW_NAMES = ("Release-train check (pinned offline checker)", *NAMES[1:])


def _messages(log):
    previous = 0
    for row in log.splitlines():
        stamp, sep, message = row.partition(" ")
        now = timestamp(stamp)
        require(sep and now >= previous, "malformed provider log")
        previous = now
        yield message


def _exits(names):
    return [f"[Success] {name} (exit Some(0))" for name in names]


def native_log(log, *, push=False):
    lines = [re.sub(r"\x1b\[[0-9;:]*m", "", s).strip() for s in _messages(log)]
    exits = [s for s in lines if s.startswith(("[Success]", "[Failure]"))]
    require(exits == _exits(NAMES), "native command mismatch")
    rows = lines[lines.index(exits[-1]) + 1 :]
    # Runner 31 emits libtest stdout, then Cargo stderr. Reattach the contiguous
    # header block in order, including the zero-case targets and all doctests.
    headers = [s for s in rows if s.startswith(("Running ", "Doc-tests "))]
    require(
        headers and len(headers) == sum(s.startswith("running ") for s in rows),
        "missing targets",
    )
    start = rows.index(headers[0])
    require(rows[start : start + len(headers)] == headers, "mixed native streams")
    ordered = []
    targets = iter(headers)
    for row in rows[:start]:
        if row.startswith("running "):
            ordered.append(next(targets))
        ordered.append(row)
    ordered.extend(rows[start + len(headers) :])
    transcript = "\n".join(ordered)
    return source_inventory(transcript) if push else inventory(transcript)


def _unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "duplicate result field")
    return result


def shadow_log(log, run, sha, *, source=None):
    lines = list(_messages(log))
    require(lines[:-1] == _exits(COMMANDS), "shadow command mismatch")
    prefix = "ACP_RESULT "
    require(lines[-1].startswith(prefix), "missing shadow report")
    report = json.loads(lines[-1][len(prefix) :], object_pairs_hook=_unique)
    expected = dict(
        sha=sha,
        run=str(run),
        tests=137 if source is None else source["tests"],
        ignored=0,
        digest=DIGEST if source is None else source["digest"],
        dependency_builds=0,
    )
    require(
        type(report) is dict
        and report.keys()
        == expected.keys() | {"boot", "total_s", "mode", "workspace_builds"},
        "invalid result schema",
    )
    expect(report, **expected)
    if source is None:
        expect(report, mode="same", workspace_builds=0)
    elif report["mode"] == "workspace":
        expect(report, workspace_builds=0)
    elif report["mode"] in ("selective", "primed"):
        builds = report["workspace_builds"]
        require(
            type(builds) is int and int(report["mode"] == "primed") <= builds <= 8,
            "invalid selective build count",
        )
    else:
        require(report["mode"] in ("generation", "source"), "invalid push mode")
        expect(report, workspace_builds=8)
    require(
        re.fullmatch(
            r"[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}",
            report["boot"],
        ),
        "invalid boot ID",
    )
    duration = report["total_s"]
    require(
        type(duration) in (int, float)
        and 0 < duration <= 600
        and math.isfinite(duration),
        "invalid duration",
    )
    return report


def assignment(get, run_id, sha, runner, *, native, push=False, main=False):
    if main:
        branch = "main"
        event = "workflow_dispatch" if native else "push"
    else:
        branch = PUSH_BRANCH if push else BRANCH
        event = "push" if native or push else "workflow_dispatch"
    path = f"actions/runs/{run_id}"
    run = get(path)
    expect(run["repository"], full_name=REPO)
    workflow = "ci" if native else "acp-shadow"
    passed = dict(status="completed", conclusion="success")
    expect(
        run,
        id=run_id,
        run_attempt=1,
        head_sha=sha,
        head_branch=branch,
        event=event,
        path=f"{workflow}.yml@refs/heads/{branch}",
        **passed,
    )
    jobs = get(path + "/jobs")
    expect(jobs, total_count=1)
    (job,) = jobs["jobs"]
    expect(
        job,
        run_id=run_id,
        runner_id=31 if native else runner,
        name="build" if native else "verify",
        head_sha=sha,
        labels=["terraphim-native" if native else "terraphim-acp-shadow"],
        **passed,
    )
    require(type(job["id"]) is int and job["id"] > 0, "invalid job ID")
    # Native runner 31 leaves queued placeholders despite the named exits.
    queued = native and all(step.get("status") == "queued" for step in job["steps"])
    for i, (step, name) in enumerate(
        zip(job["steps"], NAMES if native else SHADOW_NAMES, strict=True)
    ):
        expect(step, name=name, number=i)
        if queued:
            require(step.get("conclusion") in (None, ""), "unexpected queued result")
        else:
            expect(step, **passed)
    return job["id"]


def observe(get, native_run, shadow_run, sha, runner_id, *, push=False, main=False):
    require(
        type(push) is bool and type(main) is bool and not (push and main),
        "invalid verification mode",
    )
    source_mode = push or main
    for value in (native_run, shadow_run, runner_id):
        require(type(value) is int and 0 < value < 10**16, "invalid ID")
    require(native_run != shadow_run and runner_id != 31, "duplicate identity")
    require(re.fullmatch("[0-9a-f]{40}", sha), "expected full SHA")
    native = assignment(get, native_run, sha, 31, native=True, push=push, main=main)
    shadow = assignment(
        get, shadow_run, sha, runner_id, native=False, push=push, main=main
    )
    require(native != shadow, "duplicate job")
    cases = native_log(get(f"actions/jobs/{native}/logs", text=True), push=source_mode)
    if not source_mode:
        expect(cases, tests=137, ignored=0, digest=DIGEST)
    result = shadow_log(
        get(f"actions/jobs/{shadow}/logs", text=True),
        shadow_run,
        sha,
        source=cases if source_mode else None,
    )
    expect(result, **cases)
    return dict(
        native_run=native_run,
        native_job=native,
        native_runner=31,
        shadow_run=shadow_run,
        shadow_job=shadow,
        shadow_runner=runner_id,
        **result,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("native_run", type=int)
    parser.add_argument("shadow_run", type=int)
    parser.add_argument("sha")
    parser.add_argument("runner_id", type=int)
    modes = parser.add_mutually_exclusive_group()
    modes.add_argument(
        "--push",
        action="store_true",
        help="compare two source pushes on task/acp-fc-auto",
    )
    modes.add_argument(
        "--main",
        action="store_true",
        help="compare native manual dispatch with shadow push on main",
    )
    args = parser.parse_args()
    kg_shadow.BASE = f"https://git.terraphim.cloud/api/v1/repos/{REPO}/"
    try:
        report = observe(kg_shadow.reader(), **vars(args))
    except (
        OSError,
        HTTPException,
        ValueError,
        KeyError,
        TypeError,
        AttributeError,
        OverflowError,
        RecursionError,
    ):
        print("ACP evidence unavailable or invalid", file=sys.stderr)
        return 1
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
