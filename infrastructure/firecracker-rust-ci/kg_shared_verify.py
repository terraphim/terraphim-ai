"""GET-only verification of a pinned KG shared Gitea run."""

import argparse
from http.client import HTTPException
import json
import re
import sys

from kg_base import require
from kg_full import COMMANDS, REF
from kg_full_verify import check_steps
from kg_pair import timestamp
from kg_ram_trial import CASES
from kg_shadow import REPO, expect, reader
from kg_workspace import fingerprint

CONTEXT = "kg-shared / verify (push)"


def check_log(log, sha):
    lines = []
    stamps = []
    for row in log.splitlines():
        stamp, space, message = row.partition(" ")
        require(space and message, "malformed log row")
        stamps.append(timestamp(stamp))
        lines.append(message)
    require(stamps == sorted(stamps), "out-of-order log timestamps")
    exits = [f"[Success] {cmd} (exit Some(0))" for cmd in COMMANDS]
    require(len(lines) == len(exits) + 18, "wrong log length")
    require(lines[: len(exits)] == exits, "unexpected command exits")
    header = re.fullmatch(
        rf"KG shared sha={re.escape(sha)} mode=(seed|cache|binary) tests=17 restores=0 "
        r"hits=(0|[1-9][0-9]{0,15}) misses=(0|[1-9][0-9]{0,15})",
        lines[len(exits)],
    )
    require(header, "invalid shared evidence")
    cases = []
    for line in lines[len(exits) + 1 :]:
        require(line.startswith("PASS "), "unexpected test result")
        cases.append(line.removeprefix("PASS "))
    digest = fingerprint(cases)
    require(digest == CASES["b"], "unexpected test inventory")
    return dict(
        mode=header[1],
        tests=len(cases),
        restores=0,
        hits=int(header[2]),
        misses=int(header[3]),
        cases=cases,
        case_digest=digest,
    )


def observe(get, run_id, sha, runner_id):
    for value in (run_id, runner_id):
        require(type(value) is int and 0 < value < 10**16, "invalid ID")
    require(re.fullmatch("[0-9a-f]{40}", sha), "expected full SHA")
    path = f"actions/runs/{run_id}"
    run = get(path)
    expect(run["repository"], full_name=REPO)
    event = run["event"]
    require(event in ("push", "workflow_dispatch"), "unexpected event")
    expect(
        run,
        id=run_id,
        run_attempt=1,
        head_sha=sha,
        head_branch=REF.removeprefix("refs/heads/"),
        path=f"kg-shared.yml@{REF}",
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
        name="verify",
        head_sha=sha,
        labels=["terraphim-kg-shared"],
        status="completed",
        conclusion="success",
    )
    check_steps(job["steps"], "clean")
    evidence = check_log(get(f"actions/jobs/{job_id}/logs", text=True), sha)
    if event == "push":
        statuses = get(f"commits/{sha}/statuses")
        current = next((s for s in statuses if s["context"] == CONTEXT), {})
        target = f"/{REPO}/actions/runs/{run_id}/jobs/{job_id}"
        expect(current, target_url=target, status="success")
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


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=int)
    parser.add_argument("sha")
    parser.add_argument("runner_id", type=int)
    args = parser.parse_args()
    try:
        result = observe(reader(), args.run, args.sha, args.runner_id)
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
