"""Observe two completed Meta runs; never enqueue work or publish provider logs."""

import argparse
import hashlib
import json
import math
from pathlib import Path
import sys
from uuid import UUID

import small_suite
import small_trial
from kg_base import require
from kg_pair import timing
from catalog_pair import PASSED, PUBLIC, messages, native_counts, positive, unique
import kg_shadow
from kg_shadow import expect

REPO = "terraphim/meta-skill"
REVISION = "5df7fa2afa5a3f370306b13a39989ac1f032a87c"
REF = "refs/heads/task/meta-fc-shadow"
LABEL = "terraphim-meta-shadow"
STEP = "python3 -B -s small_trial.py meta"
SHADOW_NAME = "Verify pinned source and run offline Meta CI"
NAMES = tuple("Run " + command for command in small_suite.STEPS["meta"])


def assignment(run, jobs, rid, runner, *, shadow):
    workflow = "meta-shadow" if shadow else "native-ci"
    expect(run["repository"], full_name=REPO)
    expect(
        run,
        id=rid,
        head_sha=REVISION,
        head_branch=REF.removeprefix("refs/heads/"),
        path=f"{workflow}.yml@{REF}",
        run_attempt=1,
        **PASSED,
    )
    require(run["event"] in ("push", "workflow_dispatch"), "unexpected provider event")
    expect(jobs, total_count=1)
    (job,) = jobs["jobs"]
    expect(
        job,
        run_id=rid,
        head_sha=REVISION,
        runner_id=runner,
        name="verify" if shadow else "build",
        labels=[LABEL if shadow else "terraphim-native"],
        **PASSED,
    )
    require(positive(job["id"]), "invalid job ID")
    steps = job["steps"]
    queued = not shadow and all(step.get("status") == "queued" for step in steps)
    for i, (step, name) in enumerate(
        zip(steps, (SHADOW_NAME,) if shadow else NAMES, strict=True)
    ):
        expect(step, number=i, name=name)
        if queued:
            require(
                step.get("conclusion") in (None, ""),
                "unexpected queued step conclusion",
            )
        else:
            expect(step, **PASSED)
    return dict(
        run=rid,
        job=job["id"],
        runner=runner,
        event=run["event"],
        **timing(run, job, None),
    )


def verify_logs(native_log, shadow_log, guest_log, shadow):
    rows = list(messages(native_log))
    # small_suite checks the six native exits, target-qualified cases and full eval JSON.
    guest_log = guest_log.replace("\r\n", "\n")
    proof = small_trial.evidence("meta", guest_log, False)
    digest = hashlib.sha256(native_log.encode("utf-8")).hexdigest()
    inv = small_suite.compare("meta", native_log, guest_log, expected_sha256=digest)
    expect(
        inv,
        tests=28,
        ignored=0,
        digest="f31eb0470aaa998e9bc8bfb971f4837c0d503aa0f40ea9232b68952b4f448aa9",
    )
    result = shadow_result(shadow_log, shadow, proof, inv)
    return dict(
        guest=result,
        inventory=inv,
        native_log_sha256=digest,
        native_build_events=native_counts(
            small_suite.ANSI.sub("", row) for row in rows
        ),
    )


def shadow_result(shadow_log, shadow, proof, inv):
    lines = list(messages(shadow_log))
    require(
        len(lines) == 2
        and lines[0] == f"[Success] {STEP} (exit Some(0))"
        and lines[1].startswith("META_RESULT "),
        "wrong shadow exit or result",
    )
    result = json.loads(lines[1].removeprefix("META_RESULT "), object_pairs_hook=unique)
    require(
        isinstance(result, dict) and set(result) == PUBLIC,
        "invalid META_RESULT schema",
    )
    expect(
        result,
        sha=REVISION,
        run=str(shadow["run"]),
        boot=proof["boot"],
        build_events=proof["build_events"],
        **{k: inv[k] for k in ("tests", "ignored", "digest")},
    )
    boot = UUID(proof["boot"])
    require(boot.version == 4 and str(boot) == proof["boot"], "invalid guest boot")
    secs = result["seconds"]
    stamps = [float(t) for _, t in proof["phases"]]
    require(
        type(secs) in (int, float)
        and math.isfinite(secs)
        and 0 < secs <= 600
        and secs <= shadow["job_seconds"] + 2
        and stamps == sorted(stamps)
        and 0 <= stamps[0] <= stamps[-1] <= secs,
        "invalid guest duration",
    )
    return result


def observe(get, native_run, shadow_run, shadow_runner, guest_log, *, native_runner=31):
    require(
        all(positive(i) for i in (native_run, shadow_run, shadow_runner, native_runner))
        and native_run != shadow_run
        and shadow_runner != native_runner,
        "invalid pair IDs",
    )

    def load(rid, runner, shadow):
        path = f"actions/runs/{rid}"
        return assignment(get(path), get(path + "/jobs"), rid, runner, shadow=shadow)

    native = load(native_run, native_runner, False)
    shadow = load(shadow_run, shadow_runner, True)
    require(native["job"] != shadow["job"], "duplicate job")

    def log(record):
        return get(f"actions/jobs/{record['job']}/logs", text=True)

    return dict(
        sha=REVISION,
        native=native,
        shadow=shadow,
        **verify_logs(log(native), log(shadow), guest_log, shadow),
    )


def main():
    p = argparse.ArgumentParser(description=__doc__)
    for key in ("native_run", "shadow_run", "shadow_runner"):
        p.add_argument(key, type=int)
    p.add_argument("guest_log", type=Path)
    p.add_argument(
        "--native-runner",
        type=int,
        default=31,
        help="expected terraphim-native runner ID (default 31)",
    )
    a = p.parse_args()
    try:
        with a.guest_log.open("rb") as f:
            data = f.read((16 << 20) + 1)
        require(0 < len(data) <= 16 << 20, "invalid guest log size")
        kg_shadow.BASE = f"https://git.terraphim.cloud/api/v1/repos/{REPO}/"
        report = observe(
            kg_shadow.reader(),
            a.native_run,
            a.shadow_run,
            a.shadow_runner,
            data.decode(),
            native_runner=a.native_runner,
        )
    except Exception:
        print("Meta pair evidence unavailable or invalid", file=sys.stderr)
        return 1
    print(json.dumps(report, sort_keys=True, allow_nan=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
