"""GET-only verification of one pinned KG full-suite run and its provider logs."""

import argparse
import json
import re
import sys
from http.client import HTTPException

from kg_base import require
from kg_full import ASSERT, COMMANDS, COMPILE, LABEL, LOCK, MEMBERS, NATIVE, REF, SHA
from kg_pair import CONTEXT, timestamp
from kg_shadow import REPO, expect, reader

PUSH = 57561
NEGATIVE = {
    "compile": f"compile_error: {COMPILE}",
    "assertion": f"assertion: {ASSERT}",
}
DOC = re.compile(
    r"doc:terraphim_codebase_eval::(?:crates/terraphim_codebase_eval/)?"
    r"src/lib\.rs - \(line [1-9][0-9]*\) - compile"
)
INTEGRATION = "integration:tests/basic.rs::" + ASSERT
UNIT = re.compile(r"(?:lib|bin):([a-z_]+)(?:::[a-zA-Z0-9_]+)+")


def check_steps(steps, control):
    # Gitea can retain the unstarted test step after a compile failure.
    executed = 3 if control == "compile" else 4
    require(len(steps) in (executed, len(COMMANDS)), "wrong step count")
    for i, step in enumerate(steps):
        expect(step, number=i, name="Run " + COMMANDS[i])
        if i == executed:
            require(
                (step.get("status"), step.get("conclusion"))
                in (("queued", ""), ("queued", None), ("completed", "skipped")),
                "test ran after failed build",
            )
        else:
            failed = control != "clean" and i == executed - 1
            expect(
                step, status="completed", conclusion="failure" if failed else "success"
            )


def clean_cases(rows, backend):
    if backend == "native":
        # The native executor also forwards Cargo's per-target summaries.
        while rows and re.fullmatch(
            r"test result: ok\. \d+ passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in \d+(?:\.\d+)?s",
            rows[0],
        ):
            rows.pop(0)
        proof = r"Native offline; members=3; dependency builds=0; seconds=\d+\.\d+"
    else:
        proof = (
            r"Guest root=[0-9a-f]{64} deps=[0-9a-f]{64} rustdoc verified; restores=0"
        )
    require(len(rows) >= 5 and re.fullmatch(proof, rows[0]), "missing backend proof")
    require(rows[1] == "Compiled: " + ", ".join(sorted(MEMBERS)), "unexpected members")
    cases = []
    for line in rows[2:-1]:
        require(line.startswith("PASS ") and len(line) <= 261, "invalid case row")
        case = line.removeprefix("PASS ")
        unit = UNIT.fullmatch(case)
        require(
            DOC.fullmatch(case)
            or re.fullmatch(
                r"integration:tests/(?:[\w-]+/)*[\w-]+\.rs(?:::\w+)+", case, re.ASCII
            )
            or (unit and unit[1] in MEMBERS),
            "invalid case name",
        )
        cases.append(case)
    require(
        cases == sorted(set(cases))
        and INTEGRATION in cases
        and any(map(DOC.fullmatch, cases)),
        "incomplete or unordered cases",
    )
    require(
        rows[-1] == f"Full suite: {len(cases)} passed; cleanup=true",
        "invalid suite summary",
    )
    return cases


def check_log(log, run, backend, control):
    lines = []
    for row in log.splitlines():
        stamp, space, message = row.partition(" ")
        require(space and message, "malformed log row")
        timestamp(stamp)
        lines.append(message)
    header = f"KG full {run} {backend} {control} sha={SHA} lock={LOCK}"
    require(lines and lines[0] == header, "unexpected full-suite header")
    passed = {"clean": 4, "compile": 2, "assertion": 3}[control]
    exits = [f"[Success] {cmd} (exit Some(0))" for cmd in COMMANDS[:passed]]
    if control != "clean":
        exits.append(f"[Failure] {COMMANDS[passed]} (exit 101)")
    start = 1 + len(exits)
    require(lines[1:start] == exits, "unexpected command exits")
    if control == "clean":
        return clean_cases(lines[start:], backend)
    require(
        lines[start:] == [f"Verified negative control: {NEGATIVE[control]}; exit=101"],
        "unverified failure",
    )
    return []


def observe(get, run_id, backend, control):
    push = run_id == PUSH
    require(
        type(run_id) is int
        and 0 < run_id < 10**16
        and backend in ("native", "firecracker")
        and control in ("clean", *NEGATIVE)
        and (not push or (backend, control) == ("native", "clean")),
        "invalid plan",
    )
    path = f"actions/runs/{run_id}"
    run = get(path)
    workflow = "native-ci.yml" if push else "kg-full-suite.yml"
    outcome = "success" if control == "clean" else "failure"
    expect(run["repository"], full_name=REPO)
    expect(
        run,
        id=run_id,
        run_attempt=1,
        head_sha=SHA,
        head_branch=REF.removeprefix("refs/heads/"),
        event="push" if push else "workflow_dispatch",
        path=f"{workflow}@{REF}",
        status="completed",
        conclusion=outcome,
    )
    jobs = get(path + "/jobs")
    expect(jobs, total_count=1)
    (job,) = jobs["jobs"]
    job_id = job["id"]
    require(type(job_id) is int and job_id > 0, "invalid job ID")
    expect(
        job,
        run_id=run_id,
        runner_id=50,
        name="build" if push else "validate",
        head_sha=SHA,
        labels=[NATIVE if push else LABEL],
        status="completed",
        conclusion=outcome,
    )
    check_steps(job["steps"], control)
    cases = check_log(
        get(f"actions/jobs/{job_id}/logs", text=True), run_id, backend, control
    )
    if push:
        statuses = get(f"commits/{SHA}/statuses")
        current = next((s for s in statuses if s["context"] == CONTEXT), {})
        expect(
            current,
            target_url=f"/{REPO}/actions/runs/{run_id}/jobs/{job_id}",
            status="success",
        )
    return dict(
        run=run_id,
        job=job_id,
        runner=50,
        sha=SHA,
        lock=LOCK,
        backend=backend,
        control=control,
        conclusion=outcome,
        tests=len(cases),
        cases=cases,
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=int)
    parser.add_argument("backend", choices=("native", "firecracker"))
    parser.add_argument("control", choices=("clean", *NEGATIVE))
    args = parser.parse_args()
    try:
        result = observe(reader(), args.run, args.backend, args.control)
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
        print("Full-suite evidence unavailable or invalid", file=sys.stderr)
        return 1
    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
