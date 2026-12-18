"""GET-only verification of a pinned KG shared Gitea run."""

import argparse
from http.client import HTTPException
import json
import re
import sys

from kg_base import require
from kg_full import COMMANDS, NATIVE, REF
from kg_full_verify import check_steps
from kg_pair import CONTEXT as NATIVE_CONTEXT, timestamp
from kg_shadow import REPO, expect, reader
from kg_shared_suite import validate_cases
from kg_suite import suite
from kg_workspace import fingerprint

CONTEXT = "kg-shared / verify (push)"


def _messages(log):
    lines = []
    stamps = []
    for row in log.splitlines():
        stamp, space, message = row.partition(" ")
        require(space, "malformed log row")
        stamps.append(timestamp(stamp))
        lines.append(message)
    require(stamps == sorted(stamps), "out-of-order log timestamps")
    return lines


EXITS = [f"[Success] {cmd} (exit Some(0))" for cmd in COMMANDS]


def native_log(log):
    lines = _messages(log)
    exits = [line for line in lines if line.startswith(("[Success]", "[Failure]"))]
    require(exits == EXITS, "unexpected native command exits")
    rows = [line.strip() for line in lines[lines.index(EXITS[-1]) + 1 :]]
    require(
        not any(line.startswith("KG_SERIAL ") for line in rows),
        "unexpected serial evidence",
    )
    # task_worker writes stdout (libtest) before stderr (Cargo target headers).
    # Pair by ordinal only when the complete header stream trails the results.
    headers = [row for row in rows if row.startswith(("Running ", "Doc-tests "))]
    starts = sum(row.startswith("running ") for row in rows)
    require(headers and len(headers) == starts, "missing native target evidence")
    first = rows.index(headers[0])
    require(rows[first : first + starts] == headers, "mixed native target order")
    ordered = []
    targets = iter(headers)
    for row in rows[:first]:
        if row.startswith("running "):
            ordered.append(next(targets))
        ordered.append(row)
    # Provider diagnostics may follow Cargo. Keep them in the parser so
    # additional results or failure lines cannot escape validation.
    ordered.extend(rows[first + starts :])
    report = suite("\n".join(ordered))
    validate_cases(report["cases"])
    return dict(**report, case_digest=fingerprint(report["cases"]))


def check_log(log, sha):
    lines = _messages(log)
    require(len(lines) > len(EXITS), "missing shared summary")
    require(lines[: len(EXITS)] == EXITS, "unexpected command exits")
    header = re.fullmatch(
        rf"KG shared sha={re.escape(sha)} mode=(seed|cache|binary|generation) tests=([1-9][0-9]{{0,8}}) restores=([01]) "
        r"hits=(0|[1-9][0-9]{0,15}) misses=(0|[1-9][0-9]{0,15})",
        lines[len(EXITS)],
    )
    require(header, "invalid shared evidence")
    if header[1] == "generation":
        require(
            header[3] == header[4] == header[5] == "0",
            "generation cannot report cache activity",
        )
    cases = []
    for line in lines[len(EXITS) + 1 :]:
        require(line.startswith("PASS "), "unexpected test result")
        cases.append(line.removeprefix("PASS "))
    require(len(cases) == int(header[2]), "wrong shared test count")
    validate_cases(cases)
    return dict(
        mode=header[1],
        tests=len(cases),
        restores=int(header[3]),
        hits=int(header[4]),
        misses=int(header[5]),
        cases=cases,
        case_digest=fingerprint(cases),
    )


def _observe(get, run_id, sha, runner_id, *, native=False, main=False):
    for value in (run_id, runner_id):
        require(type(value) is int and 0 < value < 10**16, "invalid ID")
    require(re.fullmatch("[0-9a-f]{40}", sha), "expected full SHA")
    path = f"actions/runs/{run_id}"
    run = get(path)
    expect(run["repository"], full_name=REPO)
    event = run["event"]
    require(
        event == "push" or (not native and event == "workflow_dispatch"),
        "unexpected event",
    )
    workflow = "native-ci" if native else "kg-shared"
    ref = "refs/heads/main" if main else REF
    expect(
        run,
        id=run_id,
        run_attempt=1,
        head_sha=sha,
        head_branch=ref.removeprefix("refs/heads/"),
        path=f"{workflow}.yml@{ref}",
        status="completed",
        conclusion="success",
    )
    jobs = get(path + "/jobs")
    expect(jobs, total_count=1)
    (job,) = jobs["jobs"]
    job_id = job["id"]
    require(type(job_id) is int and job_id > 0, "invalid job ID")
    expect(
        job,
        run_id=run_id,
        runner_id=runner_id,
        name="build" if native else "verify",
        head_sha=sha,
        labels=[NATIVE if native else "terraphim-kg-shared"],
        status="completed",
        conclusion="success",
    )
    steps = job["steps"]
    # Runner 31 leaves step placeholders queued. Require the four real exits
    # in its log regardless of whether Gitea later populates the conclusions.
    if native and all(step.get("status") == "queued" for step in steps):
        for i, (step, cmd) in enumerate(zip(steps, COMMANDS, strict=True)):
            expect(step, number=i, name="Run " + cmd)
            require(step.get("conclusion") in (None, ""), "unexpected queued result")
    else:
        check_steps(steps, "clean")
    log = get(f"actions/jobs/{job_id}/logs", text=True)
    evidence = native_log(log) if native else check_log(log, sha)
    if event == "push":
        statuses = get(f"commits/{sha}/statuses")
        context = NATIVE_CONTEXT if native else CONTEXT
        target = f"/{REPO}/actions/runs/{run_id}/jobs/{job_id}"
        # Newest first: runner 31 can post duplicate successes without a URL.
        # Never look past a conflicting result to find an older green job.
        for current in statuses:
            if current["context"] != context:
                continue
            expect(current, status="success")
            if native and current.get("target_url") == "":
                continue
            expect(current, target_url=target)
            break
        else:
            raise ValueError("missing exact push status")
        evidence["status_target"] = target
    return dict(
        run=run_id,
        job=job_id,
        runner=runner_id,
        sha=sha,
        event=event,
        conclusion="success",
        **evidence,
    )


def observe(get, run_id, sha, runner_id, native_run=None, *, main=False):
    if main:
        require(native_run is None, "main native runs only library tests")
        require(runner_id == 51, "wrong main runner")
    result = _observe(get, run_id, sha, runner_id, main=main)
    if native_run is not None:
        require(native_run != run_id, "duplicate run")
        native = _observe(get, native_run, sha, 31, native=True)
        require(native["job"] != result["job"], "duplicate job")
        require(native.pop("cases") == result["cases"], "native case mismatch")
        result["native"] = native
    return result


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=int)
    parser.add_argument("sha")
    parser.add_argument("runner_id", type=int)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument(
        "--main", action="store_true", help="verify full smoke on main using runner 51"
    )
    mode.add_argument(
        "--native-run", type=int, help="compare a same-SHA native push on runner 31"
    )
    args = parser.parse_args()
    try:
        result = observe(
            reader(),
            args.run,
            args.sha,
            args.runner_id,
            args.native_run,
            main=args.main,
        )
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
        print("Shared evidence unavailable or invalid", file=sys.stderr)
        return 1
    print(json.dumps(result))
    return 0


if __name__ == "__main__":
    sys.exit(main())
