"""Pinned repository-only small-project shadow runner. Never execute provider commands."""

import json
import os
from pathlib import Path
import re
import signal
import socket
import sys
import time

from acp_listener import CLAIM, clear_claim, exclusive, positive, reserve, update
from checkpoint_preflight import check_mount, command
import catalog_active as worker
import kg_handoff as handoff
from kg_base import HOME, require
from kg_compare import now, rpc, validate_plan
from kg_shadow import expect
from kg_shared_runner import private_dir, restart_on_refusal
from kg_workspace import private_json

HERE, STATE = worker.HERE, worker.STATE
PIN = HERE / "pin.json"
PROJECT = worker.PROJECT
if worker.ZED:
    from zed_source import REVISION

    REPO = "terraphim/zed-terraphim"
elif worker.META:
    from meta_source import REVISION

    REPO = "terraphim/meta-skill"
else:
    REVISION = "7dffdcb96d83b248aaa834c857dac0a7d2656f8a"
    REPO = "terraphim/grok-build-model-catalog"
NAME = f"linux-laptop-gpu-{PROJECT}-shadow"
LABEL = f"terraphim-{PROJECT}-shadow"
DECLARE = dict(version=f"{PROJECT}-shadow-1", labels=[LABEL])
REF = f"refs/heads/task/{PROJECT}-fc-shadow"
STEP = (
    "python3 -B -s zed_trial.py"
    if worker.ZED
    else f"python3 -B -s small_trial.py {PROJECT}"
)


def identity(runner):
    expect(runner, name=NAME, labels=[LABEL])
    require(
        runner.get("ephemeral", False) is False
        and all(
            isinstance(runner.get(k), str) and runner[k] for k in ("uuid", "token")
        ),
        "invalid shadow identity",
    )
    return positive(runner["id"])


def load_pin(path, runner):
    pin, _ = private_json(path)
    require(set(pin) == {"runner_id", "sha"}, "invalid shadow pin")
    expect(pin, runner_id=identity(runner), sha=REVISION)
    return pin["sha"]


AUTO_REF = f"refs/heads/task/{PROJECT}-fc-auto"
if not worker.ZED:
    import small_layer
    import small_auto

    LAYER_SHA = small_layer.PINS[PROJECT]["workflow"]


def route(revision):
    if revision == REVISION:
        return REF, STEP
    require(not worker.ZED, "unapproved Zed assignment")
    if revision == LAYER_SHA:
        return (
            f"refs/heads/task/{PROJECT}-fc-layer",
            f"python3 -B -s small_layer.py {PROJECT}",
        )
    require(small_auto.valid(revision), "invalid automatic revision")
    return AUTO_REF, f"python3 -B -s small_auto.py {PROJECT}"


def check_pin(pin, runner, revision):
    base = load_pin(pin, runner)
    if revision != base:
        require(not worker.ZED, "unapproved Zed pin")
        doc, _ = private_json(pin.with_name("layer.json"))
        require(
            set(doc) == {"runner_id", "sha"},
            "unapproved layer pin",
        )
        expect(doc, runner_id=identity(runner), sha=LAYER_SHA)
        if revision != LAYER_SHA:
            policy = pin.with_name("auto.json")
            require(
                small_auto.valid(revision) and policy.is_file(),
                "unapproved automatic revision",
            )
            auto, _ = private_json(policy)
            require(set(auto) == {"runner_id", "ref"}, "unexpected automatic policy")
            expect(auto, runner_id=identity(runner), ref=AUTO_REF)


def authorize(task):
    ctx = task["context"]
    run = ctx.get("run_id")
    event = ctx.get("event_name")
    require(
        isinstance(run, str)
        and re.fullmatch("[1-9][0-9]{0,15}", run)
        and event in ("push", "workflow_dispatch"),
        "invalid shadow assignment",
    )
    revision = ctx.get("sha")
    ref, step = route(revision)
    expect(
        ctx,
        repository=REPO,
        ref=ref,
        workflow=f"{PROJECT}-shadow.yml",
        actor="root",
        job="verify",
        run_attempt="1",
        sha=revision,
    )
    payload = ctx.get("event", {})
    require(
        isinstance(payload, dict)
        and all(obj.get("inputs") in (None, {}) for obj in (ctx, payload)),
        "unexpected shadow inputs",
    )
    if "repository" in payload:
        expect(payload["repository"], full_name=REPO)
    if event == "workflow_dispatch":
        require(
            payload.get("ref", ref) in (ref, ref.removeprefix("refs/heads/")),
            "conflicting shadow dispatch ref",
        )
    else:
        require(
            payload.get("after", revision) == revision
            and payload.get("ref", ref) == ref
            and payload.get("deleted", False) is False,
            "conflicting shadow push",
        )
    # Gitea normalizes the job payload (including runs-on and timeout). The
    # immutable SHA, exact workflow path and event context pin its trigger.
    validate_plan(task["workflowPayload"], "verify", LABEL, [step], timeout=10)
    return run, revision, positive(task["id"])


def register(directory):
    # The operator supplies a registration token scoped to REPO, never a PAT.
    token = sys.stdin.read(4096)
    require(len(token) < 4096 and len(token.strip()) > 8, "invalid registration input")
    with (STATE / ".runner").open("x") as file:
        os.fsync(directory)  # Do not retry an ambiguous registration.
        runner = rpc("Register", dict(DECLARE, name=NAME, token=token.strip()))[
            "runner"
        ]
        number = identity(runner)
        json.dump(runner, file)
        file.flush()
        os.fsync(file.fileno())
    print("registered", number, flush=True)


def result_rows(report, revision=REVISION):
    _, step = route(revision)
    if report is None:
        return (
            2,
            ["WorkerFailed; no verified exit: " + step],
            [dict(id=0, result=0, logIndex=0, logLength=1)],
        )
    payload = json.dumps(
        worker.job_module().public(report),
        sort_keys=True,
        separators=(",", ":"),
        allow_nan=False,
    )
    rows = [f"[Success] {step} (exit Some(0))", f"{PROJECT.upper()}_RESULT " + payload]
    return 1, rows, [dict(id=0, result=1, logIndex=0, logLength=len(rows))]


def recheck(state, pin, runner, job):
    check_pin(pin, runner, job[1])
    require(
        handoff.pending(state) == job,
        "shadow assignment changed",
    )


def complete(runner, job, operation):
    recheck(STATE, PIN, runner, job)
    try:
        report = operation(*job)
    except worker.WorkerFailed:
        report = None
    else:
        worker.job_module().validate(report, *job[:2])
    code, rows, steps = result_rows(report, job[1])
    recheck(STATE, PIN, runner, job)
    handoff.claim_delivery(STATE, *job)
    tid = job[2]
    ack = rpc(
        "UpdateLog",
        dict(
            taskId=tid,
            index=0,
            noMore=True,
            rows=[dict(time=now(), content=row) for row in rows],
        ),
        runner,
    )
    require(positive(ack["ackIndex"]) == len(rows), "short log acknowledgement")
    check_pin(PIN, runner, job[1])
    update(runner, tid, code, stoppedAt=now(), steps=steps)
    handoff.finish(STATE, *job)


def pending(state):
    require(
        not os.path.lexists(state / CLAIM), "uncertain claim; reconcile before restart"
    )
    return handoff.pending(state)


def serve(directory):
    # A normal systemd stop can land between reserving .claiming and receiving
    # an empty poll. Drain that RPC (or finish its assignment) before exiting.
    # A lost reply or forced kill still leaves the reconciliation barrier intact.
    stopping = False

    def drain(_signum, _frame):
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGTERM, drain)
    require(worker.job_module().REVISION == REVISION, "shadow worker pin changed")
    runner, _ = private_json(STATE / ".runner")
    load_pin(PIN, runner)
    previous = pending(STATE)
    with restart_on_refusal("Declare"):
        declared = rpc("Declare", DECLARE, runner)["runner"]
    expect(declared, name=NAME, labels=[LABEL], uuid=runner["uuid"])
    require(positive(declared["id"]) == identity(runner), "wrong declared runner")
    if previous:
        complete(runner, previous, worker.recover)
    while not stopping:
        load_pin(PIN, runner)
        reserve(STATE / CLAIM, dict(runner_id=identity(runner)), directory)
        try:
            with restart_on_refusal("FetchTask"):
                reply = rpc("FetchTask", dict(tasksVersion=0), runner)
        except SystemExit as exc:
            if exc.code == os.EX_TEMPFAIL:
                clear_claim(STATE, directory)  # Proven connection refusal only.
            raise
        require(isinstance(reply, dict), "invalid poll reply")
        task = reply.get("task")
        if task is None:
            clear_claim(STATE, directory)
            if not stopping:
                time.sleep(3)
            continue
        job = authorize(task)
        run, sha, tid = job
        check_pin(PIN, runner, sha)
        reserve(STATE / run, dict(run=run, sha=sha, task=tid), directory)
        update(runner, tid, 0, startedAt=now())
        handoff.start(STATE, *job)
        clear_claim(STATE, directory)
        complete(runner, job, worker.supervise)


def main():
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(
        HOME=str(HOME),
        PATH="/usr/bin",
        LC_ALL="C",
        XDG_RUNTIME_DIR=f"/run/user/{os.getuid()}",
    )
    require(
        Path(__file__).resolve().parent == Path.cwd() == HERE,
        "unexpected shadow installation",
    )
    for path in (HERE, worker.ACP, worker.KG):
        private_dir(path)
    (mode,) = sys.argv[1:]
    require(mode in ("register", "serve"), "expected register or serve")
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HOME),
    )
    if mode == "register":
        STATE.mkdir(mode=0o700, parents=True, exist_ok=True)
    with exclusive(STATE) as directory:
        (register if mode == "register" else serve)(directory)


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print("shadow listener stopped:", type(exc).__name__, file=sys.stderr)
        sys.exit(1)
