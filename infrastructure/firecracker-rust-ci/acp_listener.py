"""Dedicated ACP shadow runner. Never execute commands or pass credentials from a task."""

from contextlib import contextmanager
import fcntl
import json
import os
from pathlib import Path
import re
import socket
import sys
import time

from acp_native import STEPS
import kg_handoff as handoff
from kg_base import HOME, require
from kg_compare import now, rpc, validate_plan
from kg_shadow import expect
from kg_shared_runner import private_dir, restart_on_refusal
from kg_workspace import private_json, check_mount, command

HOME_DIR = HOME / ".local/share/acp-r19"
STATE = HOME / ".local/state/terraphim-acp-shadow"
NAME = "linux-laptop-gpu-acp-shadow"
LABEL = "terraphim-acp-shadow"
DECLARE = dict(version="acp-shadow-1", labels=[LABEL])
REVISION = "d3b50fa8ccedf735d5a2516efcb36d5bc9fef66a"
CLAIM = ".claiming"
AUTO_BRANCH = "task/acp-fc-auto"
DISPATCH_REF = "refs/heads/task/acp-fc-shadow"
PUSH_POLICIES = {"push": (AUTO_BRANCH, "auto.json"), "main": ("main", "main.json")}


def positive(value):
    require(
        type(value) in (str, int)
        and re.fullmatch(r"[1-9][0-9]{0,18}", str(value))
        and int(value) < 2**63,
        "invalid provider ID",
    )
    return int(value)


def identity(runner):
    expect(runner, name=NAME, labels=[LABEL])
    require(
        runner.get("ephemeral", False) is False
        and all(isinstance(runner[k], str) and runner[k] for k in ("uuid", "token")),
        "invalid ACP identity",
    )
    return positive(runner["id"])


def load_pin(path, runner):
    pin, _ = private_json(path)
    require(set(pin) == {"runner_id", "sha"}, "invalid pin fields")
    expect(pin, runner_id=identity(runner), sha=REVISION)
    return pin["sha"]


def valid_sha(value):
    return (
        isinstance(value, str)
        and re.fullmatch("[0-9a-f]{40}", value)
        and value != "0" * 40
    )


def check_policy(home, runner, event, revision):
    # An automatic pin is additive; it can never replace the R19 identity pin.
    pin = load_pin(home / "pin.json", runner)
    if event == "workflow_dispatch":
        require(revision == pin, "wrong dispatch revision")
        return
    require(
        event in PUSH_POLICIES and revision != pin and valid_sha(revision),
        "invalid push revision",
    )
    branch, filename = PUSH_POLICIES[event]
    auto, _ = private_json(home / filename)
    require(
        set(auto) == {"runner_id", "branch"} and identity(runner) == 52,
        "invalid auto policy",
    )
    expect(auto, runner_id=52, branch=branch)


def authorize(task, run, revision, *, automatic=False, branch=AUTO_BRANCH):
    require(
        isinstance(run, str)
        and re.fullmatch("[1-9][0-9]{0,15}", run)
        and (valid_sha(revision) if automatic else revision == REVISION)
        and (branch == AUTO_BRANCH or (automatic and branch == "main")),
        "invalid ACP run or revision",
    )
    ctx = task["context"]
    expect(
        ctx,
        repository="terraphim/agent-communication-protocol",
        ref="refs/heads/" + branch if automatic else DISPATCH_REF,
        workflow="acp-shadow.yml",
        event_name="push" if automatic else "workflow_dispatch",
        actor="root",
        job="verify",
        run_id=run,
        run_attempt="1",
        sha=revision,
    )
    event = ctx.get("event", {})
    require(
        isinstance(event, dict)
        and all(item.get("inputs") in (None, {}) for item in (ctx, event)),
        "unexpected ACP inputs",
    )
    if automatic:
        require(
            event.get("after", revision) == revision
            and event.get("ref", ctx["ref"]) == ctx["ref"]
            and event.get("deleted", False) is False,
            "conflicting push payload",
        )
    validate_plan(task["workflowPayload"], "verify", LABEL, STEPS, timeout=10)
    return revision


def admit_task(home, runner, task, run, pin):
    ctx = task["context"]
    if ctx["event_name"] == "push":
        for event, (branch, _) in PUSH_POLICIES.items():
            if ctx["ref"] == "refs/heads/" + branch:
                sha = authorize(task, run, ctx["sha"], automatic=True, branch=branch)
                break
        else:
            raise ValueError("unexpected ACP push ref")
    else:
        event = "workflow_dispatch"
        sha = authorize(task, run, pin)
    check_policy(home, runner, event, sha)
    return event, sha


@contextmanager
def exclusive(state):
    private_dir(state)
    fd = os.open(state, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield fd
    finally:
        os.close(fd)


def reserve(path, record, directory):
    with path.open("x") as file:
        os.fchmod(file.fileno(), 0o600)
        json.dump(record, file)
        file.flush()
        os.fsync(file.fileno())
    os.fsync(directory)


def clear_claim(state, directory):
    (state / CLAIM).unlink()
    os.fsync(directory)


def register(directory):
    token = sys.stdin.read(4096)
    require(len(token) < 4096 and len(token.strip()) > 8, "invalid registration input")
    with (STATE / ".runner").open("x") as file:
        os.fsync(directory)  # Never repeat an uncertain registration.
        runner = rpc("Register", dict(DECLARE, name=NAME, token=token.strip()))[
            "runner"
        ]
        number = identity(runner)
        json.dump(runner, file)
        file.flush()
        os.fsync(file.fileno())
    print("registered", number, flush=True)


def update(runner, tid, code, **fields):
    reply = rpc("UpdateTask", dict(state=dict(id=tid, result=code, **fields)), runner)[
        "state"
    ]
    enum = ("RESULT_UNSPECIFIED", "RESULT_SUCCESS", "RESULT_FAILURE")[code]
    result = reply.get("result", 0)
    require(
        positive(reply["id"]) == tid
        and type(result) in (int, str)
        and result in (code, enum),
        "unverified task acknowledgement",
    )


def outcome(job, operation, failed, append):
    rows, steps = [], []
    try:
        report = operation(*job)
    except failed:
        # No per-step exits were attested. Keep all four visible, with no
        # invented exit codes. Only the aggregate worker result is failure.
        for i, cmd in enumerate(STEPS):
            rows.append("WorkerFailed; no verified exit: " + cmd)
            steps.append(dict(id=i, result=0, logIndex=i, logLength=1))
        return 2, rows, steps
    require(
        report["sha"] == job[1] and append(report, rows, steps) is True,
        "unverified ACP worker evidence",
    )
    require(
        len(steps) == len(STEPS) == 4
        and all(s["id"] == i and s["result"] == 1 for i, s in enumerate(steps)),
        "incomplete ACP steps",
    )
    return 1, rows, steps


def route_path(state, job):
    run, revision, tid = job
    require(
        isinstance(run, str)
        and re.fullmatch("[1-9][0-9]{0,15}", run)
        and valid_sha(revision)
        and type(tid) is int
        and positive(tid) == tid,
        "invalid ACP route identity",
    )
    return state / ("route-" + run + ".json")


def recheck(state, home, runner, job):
    # Recovery has no task context. Never infer dispatch from SHA: a push can
    # point at the exact R19 commit after its auto policy has been revoked.
    doc, _ = private_json(route_path(state, job))
    require(set(doc) == {"run", "sha", "task", "event"}, "invalid ACP route")
    expect(doc, run=job[0], sha=job[1], task=job[2])
    check_policy(home, runner, doc["event"], job[1])


def complete(state, runner, job, operation, failed, append):
    recheck(state, HOME_DIR, runner, job)  # Before either supervise or recover.
    code, rows, steps = outcome(job, operation, failed, append)
    recheck(state, HOME_DIR, runner, job)
    handoff.claim_delivery(state, *job)  # No second terminal delivery after this point.
    tid = job[2]
    ack = rpc(
        "UpdateLog",
        dict(
            taskId=tid,
            index=0,
            rows=[dict(time=now(), content=line) for line in rows],
            noMore=True,
        ),
        runner,
    )
    require(positive(ack["ackIndex"]) == len(rows), "short log acknowledgement")
    recheck(
        state, HOME_DIR, runner, job
    )  # Revocation during UpdateLog stops terminal delivery.
    update(runner, tid, code, stoppedAt=now(), steps=steps)
    handoff.finish(state, *job)


def serve(directory):
    import acp_active
    import acp_job

    runner, _ = private_json(STATE / ".runner")
    pin = HOME_DIR / "pin.json"
    revision = load_pin(pin, runner)
    require(
        not os.path.lexists(STATE / CLAIM), "uncertain claim; reconcile before restart"
    )
    previous = handoff.pending(STATE)
    with restart_on_refusal("Declare"):
        declared = rpc("Declare", DECLARE, runner)["runner"]
    expect(declared, name=NAME, labels=[LABEL], uuid=runner["uuid"])
    require(positive(declared["id"]) == identity(runner), "wrong declared runner")
    if previous:
        complete(
            STATE,
            runner,
            previous,
            acp_active.recover,
            acp_active.WorkerFailed,
            acp_job.append,
        )
    while True:
        require(load_pin(pin, runner) == revision, "pin changed")
        # FetchTask itself may assign work. A process death between the POST
        # and its receipt must not turn into an unattended second fetch.
        reserve(STATE / CLAIM, dict(runner_id=identity(runner)), directory)
        try:
            with restart_on_refusal("FetchTask"):
                reply = rpc("FetchTask", dict(tasksVersion=0), runner)
        except SystemExit as exc:
            if exc.code == os.EX_TEMPFAIL:
                clear_claim(STATE, directory)  # Proven connection refusal.
            raise
        require(isinstance(reply, dict), "invalid poll reply")
        task = reply.get("task")
        if task is None:
            clear_claim(STATE, directory)
            time.sleep(3)
            continue
        run = task["context"]["run_id"]
        event, sha = admit_task(HOME_DIR, runner, task, run, revision)
        tid = positive(task["id"])
        job = (run, sha, tid)
        record = dict(run=run, sha=sha, task=tid)
        reserve(STATE / run, record, directory)
        reserve(route_path(STATE, job), dict(record, event=event), directory)
        update(runner, tid, 0, startedAt=now())
        handoff.start(STATE, *job)
        clear_claim(STATE, directory)
        complete(
            STATE,
            runner,
            job,
            acp_active.supervise,
            acp_active.WorkerFailed,
            acp_job.append,
        )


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
        Path(__file__).resolve().parent == Path.cwd() == HOME_DIR,
        "unexpected ACP installation",
    )
    private_dir(HOME_DIR)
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
        if mode == "register":
            register(directory)
        else:
            serve(directory)


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        print("ACP shadow listener stopped:", type(exc).__name__, file=sys.stderr)
        sys.exit(1)
