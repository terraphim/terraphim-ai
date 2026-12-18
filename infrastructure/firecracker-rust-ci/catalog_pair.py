"""Observe two completed Catalog runs; never enqueue work or publish provider logs."""

import argparse
from dataclasses import dataclass, replace
import hashlib
import json
import math
from pathlib import Path
import re
import sys
from uuid import UUID

import small_suite
import small_trial
from kg_base import require
from kg_pair import timing, timestamp
from kg_shadow import expect, reader

REPO = "terraphim/grok-build-model-catalog"
REVISION = "7dffdcb96d83b248aaa834c857dac0a7d2656f8a"
REF = "refs/heads/task/catalog-fc-shadow"
LABEL = "terraphim-catalog-shadow"
STEP = "python3 -B -s small_trial.py catalog"
SHADOW_NAME = "Verify pinned source and run offline Catalog CI"
COMMANDS = (
    "cargo fmt --all -- --check",
    "cargo clippy --locked --all-targets -- -D warnings",
    "cargo test --locked --all-targets --no-fail-fast",
    "cargo doc --locked --no-deps",
)
NAMES = tuple("Run " + command for command in COMMANDS)
PASSED = dict(status="completed", conclusion="success")
PUBLIC = {"sha", "run", "boot", "tests", "ignored", "digest", "seconds", "build_events"}


AUTO_FIELDS = {"prepared", "prepare_seconds", "local_builds"}


def check_preparation(result):
    prepared, seconds, builds = (
        result[k] for k in ("prepared", "prepare_seconds", "local_builds")
    )
    require(
        type(prepared) is bool
        and type(seconds) is float
        and math.isfinite(seconds)
        and type(builds) is int,
        "invalid auto preparation types",
    )
    require(
        (seconds > 0 and builds >= 1) if prepared else (seconds == 0 and builds == 0),
        "inconsistent auto preparation evidence",
    )
    expect(result, build_events=0)


def positive(n):
    return type(n) is int and 0 < n < 10**16


def messages(text):
    last = 0
    for row in text.splitlines():
        stamp, sep, body = row.partition(" ")
        now = timestamp(stamp)
        require(sep and now >= last, "invalid provider timestamp")
        last = now
        yield body


def native_counts(rows):
    # Count printed Cargo events, not distinct packages or proven rustc executions.
    counts = {"Compiling": 0, "Checking": 0}
    for row in rows:
        m = re.match(r"^\s*(Compiling|Checking) [\w-]+ v\d", row)
        if m:
            counts[m[1]] += 1
    return dict(compiling=counts["Compiling"], checking=counts["Checking"])


def unique(pairs):
    data = dict(pairs)
    require(len(data) == len(pairs), "duplicate result field")
    return data


@dataclass(frozen=True)
class Pair:
    project: str
    repo: str
    revision: str
    ref: str
    step: str
    label: str
    shadow_name: str
    names: tuple
    tests: int
    inventory: str
    layer: bool = False
    auto: bool = False
    native_workflow: str = "native-ci"

    def select(self, layer, auto_sha):
        if auto_sha is None:
            return self.for_layer(layer)
        require(
            layer is False and not self.layer and not self.auto,
            "conflicting pair modes",
        )
        require(
            isinstance(auto_sha, str)
            and re.fullmatch(r"[0-9a-fA-F]{40}", auto_sha)
            and int(auto_sha, 16) != 0,
            "expected full nonzero Git SHA",
        )
        return replace(
            self,
            revision=auto_sha.lower(),
            ref=f"refs/heads/task/{self.project}-fc-auto",
            step=f"python3 -B -s small_auto.py {self.project}",
            tests={"catalog": 22, "meta": 29}[self.project],
            auto=True,
        )

    def for_layer(self, enabled):
        require(type(enabled) is bool, "invalid layer selection")
        require(not (self.auto and enabled), "conflicting pair modes")
        if not enabled or self.layer:
            return self
        from small_layer import PINS

        pin = PINS[self.project]
        return replace(
            self,
            revision=pin["workflow"],
            inventory=pin["inventory"],
            tests=pin["tests"],
            ref=f"refs/heads/task/{self.project}-fc-layer",
            step=f"python3 -B -s small_layer.py {self.project}",
            layer=True,
        )

    def assignment(self, run, jobs, rid, runner, *, shadow, layer=False, auto_sha=None):
        route = self.select(layer, auto_sha)
        workflow = self.project + "-shadow" if shadow else self.native_workflow
        expect(run["repository"], full_name=self.repo)
        expect(
            run,
            id=rid,
            head_sha=route.revision,
            head_branch=route.ref.removeprefix("refs/heads/"),
            path=f"{workflow}.yml@{route.ref}",
            run_attempt=1,
            **PASSED,
        )
        require(
            run["event"] in ("push", "workflow_dispatch"), "unexpected provider event"
        )
        expect(jobs, total_count=1)
        (job,) = jobs["jobs"]
        expect(
            job,
            run_id=rid,
            head_sha=route.revision,
            runner_id=runner,
            name="verify" if shadow else "build",
            labels=[self.label if shadow else "terraphim-native"],
            **PASSED,
        )
        require(positive(job["id"]), "invalid job ID")
        steps = job["steps"]
        queued = not shadow and all(step.get("status") == "queued" for step in steps)
        for i, (step, name) in enumerate(
            zip(steps, (self.shadow_name,) if shadow else self.names, strict=True)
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

    def verify_logs(
        self, native_log, shadow_log, guest_log, shadow, *, layer=False, auto_sha=None
    ):
        route = self.select(layer, auto_sha)
        rows = list(messages(native_log))
        guest_log = guest_log.replace("\r\n", "\n")
        if route.layer or route.auto:
            from small_layer import inspect

            proof = inspect(self.project, guest_log, False)
        else:
            proof = small_trial.evidence(self.project, guest_log, False)
        digest = hashlib.sha256(native_log.encode("utf-8")).hexdigest()
        inv = small_suite.compare(
            self.project, native_log, guest_log, expected_sha256=digest
        )
        if route.auto:
            expect(inv, ignored=0)
            require(inv["tests"] >= route.tests, "incomplete auto inventory")
        else:
            expect(inv, tests=route.tests, ignored=0, digest=route.inventory)
        result = route.shadow_result(shadow_log, shadow, proof, inv)
        return dict(
            guest=result,
            inventory=inv,
            native_log_sha256=digest,
            native_build_events=native_counts(
                small_suite.ANSI.sub("", row) for row in rows
            ),
        )

    def shadow_result(
        self, shadow_log, shadow, proof, inv, *, layer=False, auto_sha=None
    ):
        route = self.select(layer, auto_sha)
        marker = self.project.upper() + "_RESULT "
        lines = list(messages(shadow_log))
        require(
            len(lines) == 2
            and lines[0] == f"[Success] {route.step} (exit Some(0))"
            and lines[1].startswith(marker),
            "wrong shadow exit or result",
        )
        result = json.loads(lines[1].removeprefix(marker), object_pairs_hook=unique)
        require(
            isinstance(result, dict)
            and set(result) == (PUBLIC | AUTO_FIELDS if route.auto else PUBLIC),
            "invalid shadow result schema",
        )
        expect(
            result,
            sha=route.revision,
            run=str(shadow["run"]),
            boot=proof["boot"],
            build_events=proof["build_events"],
            **{k: inv[k] for k in ("tests", "ignored", "digest")},
        )
        if route.auto:
            check_preparation(result)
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

    def observe(
        self,
        get,
        native_run,
        shadow_run,
        shadow_runner,
        guest_log,
        *,
        native_runner=31,
        layer=False,
        auto_sha=None,
    ):
        route = self.select(layer, auto_sha)
        require(
            all(
                positive(i)
                for i in (native_run, shadow_run, shadow_runner, native_runner)
            )
            and native_run != shadow_run
            and shadow_runner != native_runner,
            "invalid pair IDs",
        )

        def load(rid, runner, shadow):
            path = f"actions/runs/{rid}"
            return route.assignment(
                get(path), get(path + "/jobs"), rid, runner, shadow=shadow
            )

        native = load(native_run, native_runner, False)
        shadow = load(shadow_run, shadow_runner, True)
        require(native["job"] != shadow["job"], "duplicate job")

        def log(record):
            return get(f"actions/jobs/{record['job']}/logs", text=True)

        return dict(
            sha=route.revision,
            native=native,
            shadow=shadow,
            **route.verify_logs(log(native), log(shadow), guest_log, shadow),
        )


PAIR = Pair(
    "catalog",
    REPO,
    REVISION,
    REF,
    STEP,
    LABEL,
    SHADOW_NAME,
    NAMES,
    22,
    "5eed529c79df4453760cdfc70ab3d3060e69b0364fc0096bf86bae57efdfa295",
)
assignment, verify_logs, shadow_result, observe = (
    PAIR.assignment,
    PAIR.verify_logs,
    PAIR.shadow_result,
    PAIR.observe,
)


def run_cli(pair, description):
    p = argparse.ArgumentParser(description=description)
    for key in ("native_run", "shadow_run", "shadow_runner"):
        p.add_argument(key, type=int)
    p.add_argument("guest_log", type=Path)
    p.add_argument(
        "--native-runner",
        type=int,
        default=31,
        help="expected terraphim-native runner ID (default 31)",
    )
    mode = p.add_mutually_exclusive_group()
    mode.add_argument(
        "--auto-sha",
        metavar="SHA",
        help="verify the automatic branch at this exact Git commit",
    )
    mode.add_argument(
        "--layer",
        action="store_true",
        help="verify the second pinned workflow on the layer branch",
    )
    a = p.parse_args()
    try:
        with a.guest_log.open("rb") as f:
            data = f.read((16 << 20) + 1)
        require(0 < len(data) <= 16 << 20, "invalid guest log size")
        report = pair.observe(
            reader(repo=pair.repo),
            a.native_run,
            a.shadow_run,
            a.shadow_runner,
            data.decode(),
            native_runner=a.native_runner,
            layer=a.layer,
            auto_sha=a.auto_sha,
        )
    except Exception:
        print(
            f"{pair.project.title()} pair evidence unavailable or invalid",
            file=sys.stderr,
        )
        return 1
    print(json.dumps(report, sort_keys=True, allow_nan=False))
    return 0


def main():
    return run_cli(PAIR, __doc__)


if __name__ == "__main__":
    sys.exit(main())
