"""Observe the approved native push / KG shadow pair without submitting work."""

import argparse
from datetime import datetime, timezone
import json
import math
from pathlib import Path
import sys

from kg_shadow import COMMANDS, REPO, expect, native_counts, reader, verify_guest

SHA = "d6b33982d683186916a601bf6dc13aa34939b350"
BRANCH = "task/kg-workspace-shadow"
NATIVE = 57551, 104037
SHADOW = 57557, 104043
CONTEXT = "native-ci / build (push)"


def timestamp(value):
    stamp = datetime.fromisoformat(value)
    if stamp.tzinfo is None or stamp.timestamp() <= 0:
        raise ValueError("missing provider timestamp")
    return stamp.timestamp()


def assignment(run, jobs, *, shadow):
    run_id, job_id = SHADOW if shadow else NATIVE
    workflow = "kg-fc-shadow" if shadow else "native-ci"
    expect(run["repository"], full_name=REPO)
    expect(
        run,
        id=run_id,
        run_attempt=1,
        head_sha=SHA,
        head_branch=BRANCH,
        event="workflow_dispatch" if shadow else "push",
        path=f"{workflow}.yml@refs/heads/{BRANCH}",
    )
    expect(jobs, total_count=1)
    (job,) = jobs["jobs"]
    expect(
        job,
        id=job_id,
        run_id=run_id,
        head_sha=SHA,
        name="shadow" if shadow else "build",
        labels=["terraphim-fc-workspace" if shadow else "terraphim-native"],
    )
    if not shadow and run["status"] == "queued" and job["status"] == "queued":
        expect(job, runner_id=0)
        if job.get("conclusion") or run.get("conclusion"):
            raise ValueError("queued assignment has conclusion")
        return job
    expect(job, runner_id=49 if shadow else 50)
    if not shadow and run["status"] == "in_progress" and job["status"] == "in_progress":
        return job
    for record in (run, job):
        expect(record, status="completed", conclusion="success")
    if [step["name"] for step in job["steps"]] != ["Run " + cmd for cmd in COMMANDS]:
        raise ValueError("unexpected job steps")
    if not shadow:
        for index, step in enumerate(job["steps"]):
            expect(step, number=index, status="completed", conclusion="success")
    return job


def timing(run, job, now):
    created = timestamp(run["created_at"])
    if job["status"] == "queued":
        if now < created:
            raise ValueError("invalid queue clock")
        return dict(waiting_seconds=int(now - created))
    start = timestamp(job["started_at"])
    if start < created:
        raise ValueError("started before submission")
    result = dict(queue_seconds=start - created)
    if job["status"] == "completed":
        end = timestamp(job["completed_at"])
        if end < start:
            raise ValueError("invalid completion time")
        result.update(job_seconds=end - start, total_seconds=end - created)
    return result


def check_report(report, run, job, log):
    expect(
        report,
        run=run["id"],
        job=job["id"],
        runner=job["runner_id"],
        path=run["path"],
        started_at=job["started_at"],
        completed_at=job["completed_at"],
    )
    guest = report["guest"]
    verify_guest(guest, SHA, 14)
    expect(
        guest,
        root_key="d656c4fdfb773f02c537b5484ee8f77cd97edae1599a80ebf3a97444fb56ce33",
        dependency_key="2dc6343a5cdf69d7329b1de755b560f24400030365388295c50347a3af9bca3b",
    )
    seconds = guest["seconds"]
    start = guest["started_unix"]
    if (
        type(start) is not int
        or type(seconds) not in (float, int)
        or not math.isfinite(seconds)
        or seconds <= 0
        or start < timestamp(job["started_at"]) - 2
        or start + seconds > timestamp(job["completed_at"]) + 2
    ):
        raise ValueError("guest outside job window")
    summary = f"Workspace: 14 passed; seconds={seconds:.2f}; restores=0; cleanup=true; deps_hit=true; root_hit=true"
    lines = [line.partition(" ")[2] for line in log.splitlines() if line.strip()]
    if lines != [
        "Running pinned KG workspace checks in a networkless Firecracker guest",
        summary,
    ]:
        raise ValueError("unexpected shadow log")


def observe(get, report, now):
    def load(pair, shadow):
        path = f"actions/runs/{pair[0]}"
        run = get(path)
        return run, assignment(run, get(path + "/jobs"), shadow=shadow)

    run, job = load(SHADOW, True)
    check_report(report, run, job, get(f"actions/jobs/{SHADOW[1]}/logs", text=True))
    native, build = load(NATIVE, False)
    result = dict(
        sha=SHA,
        shadow=dict(run=SHADOW[0], job=SHADOW[1], runner=49, **timing(run, job, now)),
        native=dict(
            run=NATIVE[0],
            job=NATIVE[1],
            runner=build["runner_id"],
            status=build["status"],
            **timing(native, build, now),
        ),
        matched=False,
    )
    if build["status"] == "completed":
        native_counts(get(f"actions/jobs/{NATIVE[1]}/logs", text=True))
    check_status(get(f"commits/{SHA}/statuses"), build["status"])
    result["matched"] = build["status"] == "completed"
    return result


def check_status(statuses, state):
    current = next((s for s in statuses if s["context"] == CONTEXT), {})
    expect(
        current,
        target_url=f"/{REPO}/actions/runs/{NATIVE[0]}/jobs/{NATIVE[1]}",
        status="success" if state == "completed" else "pending",
    )


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "report", type=Path, help="trusted operator envelope from shadow 57557"
    )
    args = parser.parse_args()
    try:
        with args.report.open("rb") as source:
            raw = source.read(16385)
        if len(raw) > 16384:
            raise ValueError("oversized report")
        report = json.loads(raw)
        result = observe(reader(), report, datetime.now(timezone.utc).timestamp())
    except (
        OSError,
        ValueError,
        KeyError,
        TypeError,
        AttributeError,
        OverflowError,
    ) as exc:
        print(f"evidence unavailable or invalid: {type(exc).__name__}", file=sys.stderr)
        return 1
    print(json.dumps(result))
    return 0 if result["matched"] else 2


if __name__ == "__main__":
    sys.exit(main())
