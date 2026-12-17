"""GET-only verification of one pinned KG full-suite run and its provider logs."""

import argparse
import json
import re
import sys
from http.client import HTTPException

from kg_base import require
from kg_full import ASSERT, COMMANDS, COMPILE, LABEL, LOCK, MEMBERS, NATIVE, PINS
from kg_pair import CONTEXT, timestamp
from kg_shadow import REPO, expect, reader

# Only these two native pushes are approved: run -> (pin, job, timed).
PUSHES = {57561: ("a", 104048, False), 57583: ("b", 104071, True)}
ROOT_KEY = "ceee64830b3206ae2c239c4cc9c1cc69fb060d3272015dcb0bb65dc312cb7ee9"
DEPS_KEY = "7e0920d63f051c3ae998d139d3e839a6842135cf9dfd4670805f2bdcc0bdc6d6"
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


def check_plan(run, backend, control, pin):
    require(
        type(run) is int
        and 0 < run < 10**16
        and pin in PINS
        and backend in ("native", "firecracker")
        and control in ("clean", *NEGATIVE)
        and (pin == "a" or control == "clean"),
        "invalid plan",
    )
    if run in PUSHES:
        require(
            (pin, backend, control) == (PUSHES[run][0], "native", "clean"), "wrong push"
        )


def check_log(log, run, backend, control, *, pin="a", timing=None):
    """Return cases and optionally collect the bounds of a timed log."""
    check_plan(run, backend, control, pin)
    lines = []
    stamps = []
    for row in log.splitlines():
        stamp, space, message = row.partition(" ")
        require(space and message, "malformed log row")
        stamps.append(timestamp(stamp))
        lines.append(message)
    header = f"KG full {run} {backend} {control} sha={PINS[pin][1]} lock={LOCK}"
    require(lines and lines[0] == header, "unexpected full-suite header")
    passed = {"clean": 4, "compile": 2, "assertion": 3}[control]
    exits = [f"[Success] {cmd} (exit Some(0))" for cmd in COMMANDS[:passed]]
    if control != "clean":
        exits.append(f"[Failure] {COMMANDS[passed]} (exit 101)")
    start = 1 + len(exits)
    require(lines[1:start] == exits, "unexpected command exits")
    if control == "clean":
        elapsed = re.fullmatch(r"Workload elapsed_ms=([1-9][0-9]{0,15})", lines[-2])
        if run in PUSHES:
            require(bool(elapsed) == PUSHES[run][2], "unexpected push timing")
        if elapsed:
            require(stamps == sorted(stamps), "out-of-order log timestamps")
            if backend == "firecracker":
                require(
                    lines[start]
                    == f"Guest root={ROOT_KEY} deps={DEPS_KEY} rustdoc verified; restores=0",
                    "unexpected timed layers",
                )
            lines.pop(-2)
        cases = clean_cases(lines[start:], backend)
        if elapsed and timing is not None:
            timing.update(elapsed_ms=int(elapsed[1]), first=stamps[0], last=stamps[-1])
        return cases
    require(
        lines[start:] == [f"Verified negative control: {NEGATIVE[control]}; exit=101"],
        "unverified failure",
    )
    return []


def verified_timing(run, job, timing):
    if not timing:
        return {}  # Historical reports have no workload duration.
    created = timestamp(run["created_at"])
    started = timestamp(job["started_at"])
    completed = timestamp(job["completed_at"])
    require(created <= started <= completed, "invalid provider timeline")
    # Gitea can truncate the job boundary to seconds but retain fractional logs.
    last = timing["last"]
    if completed.is_integer():
        last = int(last)
    require(started <= timing["first"] and last <= completed, "logs outside job")
    require(
        timing["elapsed_ms"] <= (completed - started + 2) * 1000, "implausible duration"
    )
    return dict(
        elapsed_ms=timing["elapsed_ms"],
        created_at=run["created_at"],
        started_at=job["started_at"],
        completed_at=job["completed_at"],
    )


def observe(get, run_id, backend, control, *, pin="a"):
    check_plan(run_id, backend, control, pin)
    push = run_id in PUSHES
    ref, revision = PINS[pin]
    path = f"actions/runs/{run_id}"
    run = get(path)
    workflow = "native-ci.yml" if push else "kg-full-suite.yml"
    outcome = "success" if control == "clean" else "failure"
    expect(run["repository"], full_name=REPO)
    expect(
        run,
        id=run_id,
        run_attempt=1,
        head_sha=revision,
        head_branch=ref.removeprefix("refs/heads/"),
        event="push" if push else "workflow_dispatch",
        path=f"{workflow}@{ref}",
        status="completed",
        conclusion=outcome,
    )
    jobs = get(path + "/jobs")
    expect(jobs, total_count=1)
    (job,) = jobs["jobs"]
    job_id = job["id"]
    require(type(job_id) is int and job_id > 0, "invalid job ID")
    if push:
        expect(job, id=PUSHES[run_id][1])
    expect(
        job,
        run_id=run_id,
        runner_id=50,
        name="build" if push else "validate",
        head_sha=revision,
        labels=[NATIVE if push else LABEL],
        status="completed",
        conclusion=outcome,
    )
    check_steps(job["steps"], control)
    timing = {}
    cases = check_log(
        get(f"actions/jobs/{job_id}/logs", text=True),
        run_id,
        backend,
        control,
        pin=pin,
        timing=timing,
    )
    if push:
        statuses = get(f"commits/{revision}/statuses")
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
        sha=revision,
        lock=LOCK,
        backend=backend,
        control=control,
        conclusion=outcome,
        tests=len(cases),
        cases=cases,
        **verified_timing(run, job, timing),
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=int)
    parser.add_argument("backend", choices=("native", "firecracker"))
    parser.add_argument("control", choices=("clean", *NEGATIVE))
    parser.add_argument("--pin", choices=PINS, default="a")
    args = parser.parse_args()
    try:
        result = observe(reader(), args.run, args.backend, args.control, pin=args.pin)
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
