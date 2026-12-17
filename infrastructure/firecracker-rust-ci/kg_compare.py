"""Bounded native KG comparison. No commands or environment from the task."""

import base64
from datetime import datetime, timezone
import json
import os
import sys
import urllib.request as http
import zlib
import yaml
import re
import subprocess
import tempfile
import time
from pathlib import Path

from checkpoint_preflight import admit, command, parse_usage, status_lock
from kg_base import HERE, HOME, LIMIT, require
from kg_shadow import COMMANDS, REPO, expect, native_counts
from kg_workspace import MEMBERS, checkout

PINS = {
    "57509": ("task/kg-firecracker-smoke", "91ebfbbf9b3b550c30f3fb63c7c89e6306d38ccf"),
    "57551": ("task/kg-workspace-shadow", "d6b33982d683186916a601bf6dc13aa34939b350"),
}
CACHE = HERE / "cache"
RUST = HOME / ".rustup/toolchains/1.100.1-x86_64-unknown-linux-gnu"
ENV = dict(
    PATH="/rust/bin:/usr/bin",
    HOME="/work",
    CARGO_HOME="/work/cargo",
    LC_ALL="C",
    CARGO_NET_OFFLINE="true",
    CARGO_INCREMENTAL="0",
    CARGO_BUILD_JOBS="4",
    CARGO_PROFILE_DEV_DEBUG="0",
    CARGO_PROFILE_TEST_DEBUG="0",
    RUSTFLAGS="-C link-arg=-fno-use-linker-plugin",
    CC="gcc",
    AR="ar",
    CFLAGS="-fno-use-linker-plugin",
    CARGO_TERM_COLOR="never",
)


def usage():
    return parse_usage(command("btrfs", "filesystem", "usage", "-b", "/home"))


def sandbox(work):
    args = [
        "/usr/bin/bwrap",
        "--unshare-all",
        "--unshare-user",
        "--disable-userns",
        "--new-session",
        "--die-with-parent",
        "--cap-drop",
        "ALL",
        "--clearenv",
        "--ro-bind",
        "/usr",
        "/usr",
        "--symlink",
        "usr/lib",
        "/lib",
        "--symlink",
        "usr/lib64",
        "/lib64",
        "--symlink",
        "usr/bin",
        "/bin",
        "--proc",
        "/proc",
        "--dev",
        "/dev",
        "--tmpfs",
        "/tmp",
        "--ro-bind",
        RUST,
        "/rust",
        "--ro-bind",
        CACHE / "vendor",
        "/work/vendor",
        "--ro-bind",
        work / "project",
        "/work/project",
        "--bind",
        work / "target",
        "/work/project/target",
        "--bind",
        work / "cargo",
        "/work/cargo",
        "--chdir",
        "/work/project",
    ]
    for k, v in ENV.items():
        args.extend(["--setenv", k, v])
    return args


def execute(run, rows, steps):
    return native(PINS[run][1], rows, steps, COMMANDS)


def native(revision, rows, steps, commands, *, prepare=None, inspect_result=None):
    started = time.monotonic()
    baseline = usage()
    admit(baseline, LIMIT)
    with tempfile.TemporaryDirectory(dir=HERE) as tmp:
        work = Path(tmp)
        checkout(revision, work / "project")
        if prepare:
            prepare(work / "project")
        (work / "project/target").mkdir()
        subprocess.run(
            [
                "/usr/bin/cp",
                "-a",
                "--reflink=always",
                CACHE / "cargo",
                CACHE / "target",
                work,
            ],
            check=True,
            timeout=30,
        )
        compiled = set()
        for cmd in commands:
            admit(usage(), LIMIT, baseline)
            step = dict(id=len(steps), startedAt=now(), logIndex=len(rows))
            result = subprocess.run(
                [*sandbox(work), *cmd.split()],
                env={},
                stdin=subprocess.DEVNULL,
                stdout=subprocess.PIPE,
                stderr=subprocess.STDOUT,
                text=True,
                timeout=max(0, 240 - (time.monotonic() - started)),
            )
            step.update(
                stoppedAt=now(), result=2 if result.returncode else 1, logLength=1
            )
            steps.append(step)
            if inspect_result:
                inspect_result(cmd, result)
            if result.returncode:
                (HERE / "failure.log").write_text(result.stdout[-8192:])
                rows.append(f"[Failure] {cmd} (exit {result.returncode})")
                return False
            rows.append(f"[Success] {cmd} (exit Some(0))")
            compiled.update(re.findall(r"^\s*Compiling ([\w-]+)", result.stdout, re.M))
            rows.extend(
                line
                for line in result.stdout.splitlines()
                if line.startswith("test result: ") and len(line) < 180
            )
            step["logLength"] = len(rows) - step["logIndex"]
        if not inspect_result:
            native_counts("\n".join("local " + line for line in rows))
        require(
            compiled == set(MEMBERS), f"unexpected compilation count {len(compiled)}"
        )
        admit(usage(), LIMIT, baseline)
    rows.append(
        f"Native offline; members=3; dependency builds=0; seconds={time.monotonic() - started:.3f}"
    )
    return True


NAME = "linux-laptop-gpu-kg-compare"
LABEL = "terraphim-native"
IDENTITY = HOME / ".local/state/terraphim-kg-compare/.runner"
DECLARE = dict(version="kg-compare-1", labels=[LABEL])


def now():
    return datetime.now(timezone.utc).isoformat()


def validate(task, run):
    branch, sha = PINS[run]
    expect(
        task["context"],
        repository=REPO,
        ref="refs/heads/" + branch,
        sha=sha,
        event_name="push",
        workflow="native-ci.yml",
        job="build",
        run_id=run,
        run_attempt="1",
    )
    validate_plan(task["workflowPayload"], "build", LABEL, COMMANDS)


def validate_plan(payload, job_id, label, commands, *, timeout=None):
    require(len(payload) < 90000, "oversize")
    raw = base64.b64decode(payload, validate=True)
    if raw.startswith(b"\x1f\x8b"):
        decoder = zlib.decompressobj(31)
        raw = decoder.decompress(raw, 65537)
        require(decoder.eof and not decoder.unused_data, "gzip")
    require(len(raw) <= 65536, "oversize")
    wf = yaml.safe_load(raw)
    # PyYAML resolves the unquoted GitHub Actions key `on` as YAML 1.1 true.
    if True in wf:
        require("on" not in wf, "ambiguous trigger")
        wf["on"] = wf.pop(True)
    require(
        set(wf) <= {"name", "on", "jobs"} and set(wf["jobs"]) == {job_id}, "workflow"
    )
    job = wf["jobs"][job_id]
    if timeout and "timeout-minutes" in job:
        require(str(job.pop("timeout-minutes")) == str(timeout), "timeout")
    require(
        set(job) <= {"name", "runs-on", "steps"} and job["runs-on"] in (label, [label]),
        "job",
    )
    for step, cmd in zip(job["steps"], commands, strict=True):
        require(set(step) <= {"name", "run"} and step["run"] == cmd, "step")


class NoRedirect(http.HTTPRedirectHandler):
    def redirect_request(self, *args):
        return None


def rpc(method, body, runner=None):
    headers = {"Content-Type": "application/json"}
    if runner:
        headers.update(
            {"x-runner-uuid": runner["uuid"], "x-runner-token": runner["token"]}
        )
    req = http.Request(
        "https://git.terraphim.cloud/api/actions/runner.v1.RunnerService/" + method,
        json.dumps(body).encode(),
        headers,
    )
    with http.build_opener(NoRedirect, http.ProxyHandler({})).open(
        req, timeout=60
    ) as response:
        return json.loads(response.read(2 << 20))


def register():
    IDENTITY.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    token = sys.stdin.read(4096).strip()
    require(8 < len(token) < 4096, "registration input")
    with IDENTITY.open("x") as f:
        runner = rpc("Register", dict(DECLARE, token=token, name=NAME))["runner"]
        expect(runner, name=NAME, labels=[LABEL])
        require(runner["token"] and runner["uuid"], "identity")
        json.dump(runner, f)
    print("registered", int(runner["id"]))


def handle(task, pending, send, receipts):
    def authorize(task, run):
        validate(task, run)
        return PINS[run][1]

    require(
        deliver(task, pending, send, receipts, authorize, execute), "unverified result"
    )


def deliver(task, pending, send, receipts, authorize, perform):
    tid = int(task["id"])
    require(tid > 0, "task id")
    rows = []
    steps = []
    success = False
    try:
        run = task["context"]["run_id"]
        require(run in pending, "unexpected assignment")
        revision = authorize(task, run)
        with (receipts / run).open("x") as f:
            json.dump(dict(task=tid, run=run, sha=revision), f)
        print("accepted", run, flush=True)
        state = send("UpdateTask", dict(state=dict(id=tid, result=0, startedAt=now())))[
            "state"
        ]
        require(
            int(state["id"]) == tid
            and state.get("result", 0) in (0, "RESULT_UNSPECIFIED"),
            "not running",
        )
        success = perform(run, rows, steps)
    except Exception as error:
        rows.append(
            "Runner policy, execution or cleanup failed: " + type(error).__name__
        )
    try:
        ack = send(
            "UpdateLog",
            dict(
                taskId=tid,
                index=0,
                rows=[dict(time=now(), content=line) for line in rows],
                noMore=True,
            ),
        )
        require(int(ack["ackIndex"]) == len(rows), "short log")
    except Exception:
        success = False
    code = 1 if success else 2
    state = send(
        "UpdateTask",
        dict(state=dict(id=tid, result=code, stoppedAt=now(), steps=steps)),
    )["state"]
    print("task", tid, rows, flush=True)
    require(
        int(state["id"]) == tid
        and state.get("result")
        in (code, "RESULT_SUCCESS" if success else "RESULT_FAILURE"),
        "unverified result",
    )
    return success


def main():
    os.umask(0o077)
    mode, *args = sys.argv[1:]
    if mode == "register" and not args:
        return register()
    require(args and set(args) <= PINS.keys(), "unapproved run")
    with status_lock(HOME / ".terraphim-checkpoint-probe.json"):
        admit(usage(), LIMIT)
        if mode == "test":
            (run,) = args
            rows = []
            require(execute(run, rows, []), "dry run failed")
            print(rows)
            return
        require(mode == "once" and IDENTITY.lstat().st_mode == 0o100600, "identity")
        runner = json.loads(IDENTITY.read_text())
        expect(runner, name=NAME, labels=[LABEL])

        require(int(runner["id"]) == 50, "wrong runner")
        pending = {key for key in PINS if not (IDENTITY.parent / key).exists()}
        require(pending == set(args), "queue does not match remaining pins")

        def send(method, body):
            return rpc(method, body, runner)

        info = send("Declare", DECLARE)["runner"]
        expect(info, id=runner["id"], uuid=runner["uuid"], name=NAME, labels=[LABEL])
        # Never poll in a loop. An ambiguous response requires operator inspection.
        task = send("FetchTask", dict(tasksVersion=0)).get("task")
        require(task, "no assignment")
        handle(task, pending, send, IDENTITY.parent)


if __name__ == "__main__":
    main()
