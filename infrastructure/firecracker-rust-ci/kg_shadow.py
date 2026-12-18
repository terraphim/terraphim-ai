"""Compare trusted operator reports with archived KG push logs. GET only."""

import argparse
import json
import os
from pathlib import Path
import re
import urllib.request as http

from kg_workspace import LOCK, MEMBERS

REPO = "terraphim/terraphim-kg-agents"
BASE = "https://git.terraphim.cloud/api/v1/repos/" + REPO + "/"
# Legacy Gitea links use run number/job index, not global run/job IDs.
HISTORY = {
    19040: ("main", "b8adbe08842e0e936c23618b239326d1a8408ac7", 44823, 4, 13),
    19039: (
        "publish/github-mirror",
        "654e707b33d57c0af76002f28cb21ea3e44a02ef",
        44822,
        6,
        12,
    ),
}
COMMANDS = [
    "cargo fmt --all -- --check",
    "cargo clippy --workspace --all-targets -- -D warnings",
    "cargo build --workspace",
    "cargo test --workspace --lib --no-fail-fast",
]


def expect(record, **fields):
    for key, value in fields.items():
        if type(record.get(key)) is not type(value) or record[key] != value:
            raise ValueError(f"unexpected {key}")


def native_counts(log):
    commands = re.findall(r"^\S+ (\[\w+\] cargo .+)$", log, re.M)
    if (
        commands != ["[Success] " + cmd + " (exit Some(0))" for cmd in COMMANDS]
        or "[Failure]" in log
    ):
        raise ValueError("missing native command exits")
    results = re.findall(r"^\S+ test result: (.*)$", log, re.M)
    if len(results) != 3 or any(
        not re.fullmatch(
            r"ok\. \d+ passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in [\d.]+s",
            line,
        )
        for line in results
    ):
        raise ValueError("invalid native summaries")
    counts = [int(line.split()[1]) for line in results]
    if sorted(counts) != [0, 3, 11]:
        raise ValueError("changed native test counts")
    return counts


def verify_guest(guest, sha, tests):
    expect(
        guest,
        schema="terraphim-checkpoint-probe-v1",
        project="terraphim-kg-agents",
        sha=sha,
        mode="run",
        status="passed",
        root_hit=True,
        deps_hit=True,
        compiled=sorted(MEMBERS),
        phases=["build", "quiesce", "resume", "test", "stop"],
        cleanup=True,
        tests=tests,
        restores=0,
    )
    for key in ("root_key", "dependency_key"):
        if not re.fullmatch("[a-f0-9]{64}", guest[key]):
            raise ValueError("invalid cache key")


def compare(run_id, run, jobs, statuses, log, guest):
    branch, sha, job_id, runner, number = HISTORY[run_id]
    expect(run["repository"], full_name=REPO)
    expect(
        run,
        id=run_id,
        run_number=number,
        run_attempt=0,
        event="push",
        head_sha=sha,
        head_branch=branch,
        path="native-ci.yml@refs/heads/" + branch,
        status="completed",
        conclusion="success",
    )
    (job,) = jobs["jobs"]
    expect(
        job,
        id=job_id,
        run_id=run_id,
        runner_id=runner,
        name="build",
        head_sha=sha,
        labels=["terraphim-native"],
        status="completed",
        conclusion="success",
    )
    if [step["name"] for step in job["steps"]] != ["Run " + cmd for cmd in COMMANDS]:
        raise ValueError("native steps changed")
    current = next(
        (s for s in statuses if s["context"] == "native-ci / build (push)"), {}
    )
    expect(
        current, status="success", target_url=f"/{REPO}/actions/runs/{number}/jobs/0"
    )
    counts = native_counts(log)
    verify_guest(guest, sha, sum(counts))
    return dict(
        kind="historical-replay",
        cutover_credit=False,
        run=run_id,
        job=job_id,
        runner=runner,
        sha=sha,
        native_counts=counts,
        commands=COMMANDS,
        target=current["target_url"],
        expected_guest_lock=LOCK,
        guest=guest,
    )


class NoRedirect(http.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def reader(*, repo=None):
    client = http.build_opener(NoRedirect, http.ProxyHandler({}))

    def get(path, *, text=False):
        base = (
            BASE
            if repo is None
            else f"https://git.terraphim.cloud/api/v1/repos/{repo}/"
        )
        request = http.Request(
            base + path, headers={"Authorization": "token " + os.environ["GITEA_TOKEN"]}
        )
        with client.open(request, timeout=15) as response:
            body = response.read(1_000_001)
            if len(body) > 1_000_000:
                raise ValueError("oversized evidence")
            return body.decode() if text else json.loads(body)

    return get


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("run", type=int, choices=HISTORY)
    parser.add_argument("report", type=Path)
    args = parser.parse_args()
    guest = json.loads(args.report.read_bytes())
    _, sha, job, _, _ = HISTORY[args.run]
    expect(guest, sha=sha)
    get = reader()
    path = f"actions/runs/{args.run}"
    print(
        json.dumps(
            compare(
                args.run,
                get(path),
                get(path + "/jobs"),
                get(f"commits/{sha}/statuses"),
                get(f"actions/jobs/{job}/logs", text=True),
                guest,
            )
        )
    )


if __name__ == "__main__":
    main()
