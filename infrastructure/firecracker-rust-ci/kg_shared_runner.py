"""Dedicated repository runner. Register once on stdin; serve one assignment at a time."""

from contextlib import ExitStack, contextmanager
import errno
import fcntl
import json
import os
import re
import socket
import sys
import time
from urllib.error import HTTPError, URLError

from checkpoint_preflight import admit, check_mount, command, status_lock
from kg_base import HERE, HOME, LIMIT, require
from kg_compare import deliver, now, rpc, usage, validate_plan
from kg_full import COMMANDS, REF
from kg_shadow import REPO, expect
from kg_workspace import private_json

NAME = "linux-laptop-gpu-kg-shared"
LABEL = "terraphim-kg-shared"
DECLARE = dict(version="kg-shared-1", labels=[LABEL])
STATE = HOME / ".local/state/terraphim-kg-shared"
IDENTITY = STATE / ".runner"
PIN = HERE / "pin.json"
MAIN_REF = "refs/heads/main"
MAIN_BASE = "b8adbe08842e0e936c23618b239326d1a8408ac7"
LOCK = HOME / ".terraphim-checkpoint-probe.json"


def private_dir(path):
    info = path.lstat()
    require(
        path.resolve() == path
        and info.st_mode == 0o40700
        and info.st_uid == os.getuid(),
        "unsafe directory",
    )


@contextmanager
def single_instance():
    private_dir(STATE)
    fd = os.open(STATE, os.O_DIRECTORY | os.O_NOFOLLOW | os.O_RDONLY)
    try:
        fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
        yield fd
    finally:
        os.close(fd)


def identity(runner):
    expect(runner, name=NAME, labels=[LABEL])
    require(
        runner.get("ephemeral", False) is False
        and all(isinstance(runner[k], str) and runner[k] for k in ("token", "uuid"))
        and re.fullmatch(r"[1-9][0-9]{0,18}", str(runner["id"])),
        "invalid runner",
    )
    return int(runner["id"])


def register(directory):
    token = sys.stdin.read(4096)
    require(len(token) < 4096 and len(token.strip()) > 8, "registration input")
    # An uncertain registration leaves a reservation for operator reconciliation.
    with IDENTITY.open("x") as file:
        os.fsync(directory)
        runner = rpc("Register", dict(DECLARE, token=token.strip(), name=NAME))[
            "runner"
        ]
        number = identity(runner)
        json.dump(runner, file)
        file.flush()
        os.fsync(file.fileno())
    print("registered", number, flush=True)


def load_pin(runner):
    pin, _ = private_json(PIN)
    require(
        set(pin) == {"runner_id", "sha"}
        and type(pin["runner_id"]) is int
        and pin["runner_id"] == identity(runner)
        and re.fullmatch("[0-9a-f]{40}", pin["sha"]),
        "invalid operator pin",
    )
    return pin["sha"]


def authorize(task, run, revision, *, main=False):
    ctx = task["context"]
    require(
        re.fullmatch(r"[1-9][0-9]{0,15}", run)
        and re.fullmatch(r"[0-9a-f]{40}", revision),
        "invalid run or revision",
    )
    expect(
        ctx,
        repository=REPO,
        ref=MAIN_REF if main else REF,
        sha=revision,
        workflow="kg-shared.yml",
        job="verify",
        run_id=run,
        run_attempt="1",
    )
    event = ctx.get("event", {})
    require(
        ctx["event_name"] in ("push", "workflow_dispatch")
        and isinstance(event, dict)
        and ctx.get("inputs") in (None, {})
        and event.get("inputs") in (None, {}),
        "unexpected event or inputs",
    )
    validate_plan(task["workflowPayload"], "verify", LABEL, COMMANDS, timeout=15)
    return revision


@contextmanager
def work_lock(*, wait_seconds=30):
    # Retry only acquisition, never an exception raised by the workload.
    require(0 < wait_seconds <= 420, "invalid lock budget")
    end = time.monotonic() + wait_seconds
    with ExitStack() as stack:
        while True:
            require(LOCK.is_file(), "missing checkpoint lock")
            try:
                stack.enter_context(status_lock(LOCK))
                break
            except BlockingIOError:
                remaining = end - time.monotonic()
                if remaining <= 0:
                    raise
                time.sleep(min(0.5, remaining))
        admit(usage(), LIMIT)
        yield


def assignment_revision(task, run, baseline, automatic, *, main_enabled=False):
    if not automatic:
        return authorize(task, run, baseline)
    ctx = task["context"]
    # This unprotected pilot accepts only the operator responsible for its baseline.
    expect(ctx, actor="root")
    return authorize(
        task, run, ctx["sha"], main=main_enabled and ctx["ref"] == MAIN_REF
    )


def needs_generation(baseline, revision):
    """Check manifest identity only after admission, while holding work_lock."""
    from kg_generation import current
    from kg_shared_refresh import refresh_request
    from kg_workspace import CACHE

    request = refresh_request(HERE / "revision", baseline, revision)
    require(request["refresh_required"], "manifest change reverted; re-anchor pilot")
    selected = current(CACHE)
    return (
        selected is None
        or refresh_request(HERE / "revision", selected[1]["revision"], revision)[
            "refresh_required"
        ]
    )


def generation_evidence(report, pointer, revision):
    from kg_full import guest_steps
    from kg_shared_suite import validate_cases
    from kg_workspace import fingerprint

    require(
        report["pointer"] == pointer and pointer["revision"] == revision,
        "generation changed before acknowledgement",
    )
    expected, steps = [], []
    guest_steps(expected, steps, len(COMMANDS))
    count = pointer["tests"]
    expected.append(
        f"KG shared sha={revision} mode=generation tests={count} restores=0 hits=0 misses=0"
    )
    cases = [line.removeprefix("PASS ") for line in report["rows"][len(expected) :]]
    validate_cases(cases)
    require(
        len(cases) == count and fingerprint(cases) == pointer["cases_sha256"],
        "wrong generation suite",
    )
    expected.extend("PASS " + case for case in cases)
    require(
        report["rows"] == expected and report["steps"] == steps,
        "wrong generation steps",
    )
    return expected, steps


def recover_pending(runner):
    """Complete a known active job only before its first log post. Never relaunch."""
    import kg_active
    import kg_handoff

    job = kg_handoff.pending(STATE)
    if job is None:
        return
    run, revision, tid = job
    rows, steps = [], []
    try:
        report = kg_active.recover(run, revision)
    except kg_active.WorkerFailed:
        rows.append("Runner policy, execution or cleanup failed: WorkerFailed")
        code, expected = 2, "RESULT_FAILURE"
    else:
        require(report["sha"] == revision, "wrong active revision")
        kg_active.append(report, rows, steps)
        code, expected = 1, "RESULT_SUCCESS"
    kg_handoff.claim_delivery(STATE, *job)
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
    require(int(ack["ackIndex"]) == len(rows), "short recovered log")
    result = rpc(
        "UpdateTask",
        dict(state=dict(id=tid, result=code, stoppedAt=now(), steps=steps)),
        runner,
    )["state"]
    require(
        int(result["id"]) == tid and result.get("result") in (code, expected),
        "unverified recovery acknowledgement",
    )
    kg_handoff.finish(STATE, *job)
    print("recovered", run, flush=True)


def handle(
    task, baseline, runner, directory, perform, *, automatic=False, main_enabled=False
):
    run = task["context"]["run_id"]
    require(re.fullmatch(r"[1-9][0-9]{0,15}", run), "invalid receipt path")
    receipt = STATE / run
    require(not os.path.lexists(receipt), "already claimed; reconcile before restart")
    import kg_handoff

    uncertain = False
    active = None

    def send(method, body):
        nonlocal uncertain
        # deliver catches running/log exceptions to report failures. Once an RPC
        # is ambiguous, suppress all further posts and force operator review.
        require(not uncertain, "uncertain delivery")
        uncertain = True
        if method == "UpdateTask" and body["state"]["result"] == 0:
            # deliver has closed the exclusive receipt. Persist both inode and
            # directory entry before acknowledging or starting the assignment.
            with receipt.open("rb") as file:
                os.fsync(file.fileno())
            os.fsync(directory)
        if active is not None and method == "UpdateLog":
            kg_handoff.claim_delivery(STATE, *active)
        reply = rpc(method, body, runner)
        if method == "UpdateLog":
            require(int(reply["ackIndex"]) == len(body["rows"]), "short log")
        else:
            state = reply["state"]
            code = body["state"]["result"]
            enum = ("RESULT_UNSPECIFIED", "RESULT_SUCCESS", "RESULT_FAILURE")[code]
            require(
                int(state["id"]) == body["state"]["id"]
                and state.get("result", 0) in (code, enum),
                "unverified state",
            )
            if active is not None and code != 0:
                kg_handoff.finish(STATE, *active)
        uncertain = False
        return reply

    def accept(t, r):
        nonlocal revision
        revision = assignment_revision(
            t, r, baseline, automatic, main_enabled=main_enabled
        )
        return revision

    revision = None

    def work(_, rows, steps):
        nonlocal active
        with work_lock():
            require(
                load_pin(runner) == baseline and revision,
                "pin changed before execution",
            )
            if automatic:
                from kg_shared_source import stage

                main = main_enabled and task["context"]["ref"] == MAIN_REF
                changed = stage(
                    revision,
                    MAIN_BASE if main else baseline,
                    main=main,
                    allow_manifest=main_enabled and not main,
                )
            if not automatic:
                return perform(revision, rows, steps) is True
            if changed:
                from kg_generation import current, run_promoted
                from kg_workspace import CACHE

                if not needs_generation(baseline, revision):
                    return run_promoted(revision, rows, steps)

        if not changed:
            import kg_active

            active = (run, revision, int(task["id"]))
            kg_handoff.start(STATE, *active)
            report = kg_active.supervise(run, revision)
            require(
                load_pin(runner) == baseline and report["sha"] == revision,
                "active pin drift",
            )
            return kg_active.append(report, rows, steps)

        # The bounded sibling service owns the JSON lock for the whole bake.
        # Do not replay if completion is lost or the pointer changes during handoff.
        from kg_supervise import supervise

        report = supervise(baseline, revision)
        with work_lock():
            require(load_pin(runner) == baseline, "pin changed during refresh")
            selected = current(CACHE)
            require(selected is not None, "missing promoted generation")
            verified, exits = generation_evidence(report, selected[1], revision)
            rows.extend(verified)
            steps.extend(exits)
            return True

    return deliver(task, {run}, send, STATE, accept, work)


@contextmanager
def restart_on_refusal(method):
    # FetchTask can claim work. Only a refused connection proves no POST arrived.
    require(method in ("Declare", "FetchTask"), "not a polling RPC")
    try:
        yield
    except HTTPError:
        raise  # HTTP responses are never connection failures.
    except URLError as exc:
        if not (
            isinstance(exc.reason, ConnectionRefusedError)
            and exc.reason.errno == errno.ECONNREFUSED
        ):
            raise
        print(f"{method}: connection refused; exiting for restart", file=sys.stderr)
        raise SystemExit(os.EX_TEMPFAIL) from None


def serve(directory, *, automatic=False, main_enabled=False):
    from kg_shared_job import perform

    runner, _ = private_json(IDENTITY)
    revision = load_pin(runner)
    recover_pending(runner)
    with restart_on_refusal("Declare"):
        info = rpc("Declare", DECLARE, runner)["runner"]
    expect(info, id=runner["id"], uuid=runner["uuid"], name=NAME, labels=[LABEL])
    while True:
        require(load_pin(runner) == revision, "restart required after pin change")
        with restart_on_refusal("FetchTask"):
            response = rpc("FetchTask", {"tasksVersion": 0}, runner)
        task = response.get("task")
        if task is None:
            time.sleep(3)
            continue
        handle(
            task,
            revision,
            runner,
            directory,
            perform,
            automatic=automatic,
            main_enabled=main_enabled,
        )


def main():
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(HOME=str(HOME), PATH="/usr/bin", LC_ALL="C")
    require(
        HERE == HOME / ".local/share/terraphim-kg-shared", "unexpected installation"
    )
    private_dir(HERE)
    (mode,) = sys.argv[1:]
    if mode == "recovery-ready":
        import kg_handoff

        with single_instance():
            job = kg_handoff.pending(STATE)
            if (
                job is None
                or not (STATE / f"active-{job[0]}" / "request.json").is_file()
            ):
                sys.exit(1)
        return
    require(mode in ("register", "serve", "serve-pilot", "serve-both"), "invalid mode")
    if mode == "register":
        STATE.mkdir(mode=0o700, parents=True, exist_ok=True)
    with single_instance() as directory:
        if mode == "register":
            return register(directory)
        check_mount(
            socket.gethostname(),
            os.getuid(),
            command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HOME),
        )
        require(LOCK.is_file(), "missing checkpoint lock")
        serve(directory, automatic=mode != "serve", main_enabled=mode == "serve-both")


if __name__ == "__main__":
    try:
        main()
    except Exception as exc:
        # Never print registration bodies, task data, HTTP responses or tokens.
        print("KG shared runner stopped:", type(exc).__name__, file=sys.stderr)
        sys.exit(1)
