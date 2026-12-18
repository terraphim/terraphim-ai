"""GET-only evidence for the pinned Core pilot. CLI: core_native.py OUTPUT_LOG."""

import argparse
import hashlib
import hmac
import json
import os
from pathlib import Path
import stat
import sys
import tempfile

import core_suite
import core_trial
import kg_shadow
from kg_base import require
from kg_shadow import expect

REPO = "terraphim/terraphim-core"
SHA = "adc65e679d62120e7b50a27764cce532ec9ad996"
BRANCH = "task/fc-core-offline"
RUN, JOB, RUNNER = 57706, 104266, 31
NAMES = (*core_suite.STEPS[:2], *("Run " + cmd for cmd in core_suite.STEPS[2:]))
PASSED = dict(status="completed", conclusion="success")


def assignment(run, jobs):
    expect(run["repository"], full_name=REPO)
    expect(
        run,
        id=RUN,
        run_attempt=1,
        event="push",
        head_sha=SHA,
        head_branch=BRANCH,
        path="native-ci.yml@refs/heads/" + BRANCH,
        **PASSED,
    )
    expect(jobs, total_count=1)
    (job,) = jobs["jobs"]
    expect(
        job,
        id=JOB,
        run_id=RUN,
        runner_id=RUNNER,
        name="build",
        head_sha=SHA,
        labels=["terraphim-native"],
        **PASSED,
    )
    steps = job["steps"]
    # Runner 31 may leave all API step rows queued despite recording real exits.
    placeholders = all(step.get("status") == "queued" for step in steps)
    for i, (step, name) in enumerate(zip(steps, NAMES, strict=True)):
        expect(step, number=i, name=name)
        if placeholders:
            require(
                step.get("conclusion") in ("", None), "unexpected queued conclusion"
            )
        else:
            expect(step, **PASSED)


def verify_log(log):
    digest = hashlib.sha256(log.encode("utf-8")).hexdigest()
    require(
        SHA == core_trial.REVISION and hmac.compare_digest(digest, core_trial.NATIVE),
        "native pin mismatch",
    )
    lines = log.splitlines()
    # The provenance gate's own tests later print a different, temporary Git SHA.
    require(
        len(lines) >= 3
        and lines[0].partition(" ")[2] == "[Success] " + NAMES[0] + " (exit Some(0))"
        and lines[1].partition(" ")[2] == "Source provenance verified: " + SHA
        and lines[2].partition(" ")[2] == "[Success] " + NAMES[1] + " (exit Some(0))",
        "wrong source provenance",
    )
    for lane in core_suite.native_lanes(log):
        core_suite.inventory(lane, True)
    return digest


def publish(path, body):
    """Link the fully written private file into place; never replace evidence."""
    parent = path.parent
    info = parent.lstat()
    require(
        stat.S_ISDIR(info.st_mode)
        and info.st_uid == os.getuid()
        and not info.st_mode & 0o077,
        "private output directory required",
    )
    with tempfile.NamedTemporaryFile(dir=parent, prefix=".core-native-") as f:
        f.write(body)
        f.flush()
        os.fsync(f.fileno())
        os.link(f.name, path)


def collect(output):
    # reader() looks up BASE on every GET. This is a standalone CLI.
    kg_shadow.BASE = "https://git.terraphim.cloud/api/v1/repos/" + REPO + "/"
    get = kg_shadow.reader()
    path = f"actions/runs/{RUN}"
    assignment(get(path), get(path + "/jobs"))
    log = get(f"actions/jobs/{JOB}/logs", text=True)
    digest = verify_log(log)
    publish(output, log.encode("utf-8"))
    return dict(repo=REPO, run=RUN, job=JOB, runner=RUNNER, sha=SHA, digest=digest)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("output", type=Path)
    args = parser.parse_args()
    try:
        report = collect(args.output)
    except Exception:
        # Provider errors, raw logs, response fields and credentials are private.
        print(
            "Core native evidence unavailable, invalid, or not saved", file=sys.stderr
        )
        return 1
    print(json.dumps(report, sort_keys=True))
    return 0


if __name__ == "__main__":
    sys.exit(main())
