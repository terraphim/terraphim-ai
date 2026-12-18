"""One supervised small-project replay per acknowledged shadow assignment. No RPCs."""

import os
from pathlib import Path
import socket
import subprocess
import sys
import time

import acp_active as active
import kg_active as records
from checkpoint_preflight import check_mount, command
from kg_base import HOME, require
from kg_shared_runner import private_dir

# Installed path, never the provider payload or environment, selects the lane.
BASE = HOME / ".local/share/fc-r25"
META = Path(__file__).resolve().parent == BASE / "meta3"
ZED_HOME = HOME / ".local/share/fc-r29/final"
ZED = Path(__file__).resolve().parent == ZED_HOME
PROJECT = "zed" if ZED else ("meta" if META else "catalog")
HERE = ZED_HOME if ZED else BASE / ("meta3" if META else "pilot")
STATE = HOME / f".local/state/terraphim-{PROJECT}-shadow"
KG = HOME / ".local/share/terraphim-kg-shared"
ACP = HOME / ".local/share/acp-r19"
WorkerFailed = records.WorkerFailed
Uncertain = records.Uncertain


def _private_attempt(folder):
    for path in (folder.parent.parent, folder.parent, folder):
        private_dir(path)


def _log(folder, *, durable=False):
    _private_attempt(folder)
    path = folder / "guest.log"
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as file:
        info = os.fstat(fd)
        require(
            info.st_mode == 0o100600
            and info.st_uid == os.getuid()
            and info.st_nlink == 1
            and 0 < info.st_size < 16 << 20,
            "unsafe shadow guest log",
        )
        data = file.read(16 << 20)
        if durable:
            # Persist evidence before the supervisor publishes completion.
            os.fsync(fd)
            records._sync(folder)
        after = path.lstat()
        require(
            len(data) == info.st_size
            and os.path.samestat(info, after)
            and after.st_ctime_ns == info.st_ctime_ns,
            "shadow guest log changed",
        )
    return data


def job_module():
    if ZED:
        import zed_job as job
    else:
        import catalog_job as job
    return job


def _command(binding, attempt):
    # Keep ACP's sandbox and limits. Refuse template drift rather than launching
    # the wrong service, installation or entry point.
    args = active._command(binding, attempt)
    run = binding["run"]
    for old, new in (
        (
            f"--unit=terraphim-acp-shadow-{run}.service",
            f"--unit=terraphim-{PROJECT}-shadow-{run}.service",
        ),
        (f"--working-directory={ACP}", f"--working-directory={HERE}"),
        (f"PYTHONPATH={KG}", f"PYTHONPATH={ACP}:{KG}"),
        (str(ACP / "acp_active.py"), str(HERE / "catalog_active.py")),
    ):
        require(args.count(old) == 1, "unexpected worker command")
        args[args.index(old)] = new
    return args


def _worker(run, revision, tid, attempt):
    job = job_module()

    folder, binding = active._assignment(STATE, run, revision, tid)
    records._start(folder, binding, attempt)
    # small_trial owns the JSON lock. Only a definite execution failure may be
    # delivered as failure; validation or claim drift leaves the outcome unknown.
    try:
        report = job.execute(run, revision, folder / "started")
    except Exception:
        report = None
    else:
        require(isinstance(report, dict), "invalid Shadow execution report")
        job.validate(report, run, revision)
    require(
        active._assignment(STATE, run, revision, tid) == (folder, binding),
        "Shadow handoff changed",
    )
    active._publish(folder, binding, attempt, report)
    if report is None:
        raise WorkerFailed("Shadow execution failed")


def _validate(report, run, revision):
    job_module().validate(report, run, revision)


def _run(run, revision, tid, *, submit):
    try:
        deadline = time.monotonic() + active.BUDGET
        # Share the ACP record envelope only; Each lane has a separate private state
        # directory, service namespace and report validator.
        folder, binding = active._assignment(STATE, run, revision, tid)
        if submit:
            require(sys.platform == "linux", "Linux user systemd required")
            attempt = records._reserve(folder, binding)
            try:
                subprocess.run(
                    _command(binding, attempt),
                    check=True,
                    timeout=20,
                    stdin=subprocess.DEVNULL,
                    stdout=subprocess.DEVNULL,
                    stderr=subprocess.DEVNULL,
                    env=dict(
                        HOME=str(HOME),
                        PATH="/usr/bin",
                        LC_ALL="C",
                        XDG_RUNTIME_DIR=f"/run/user/{os.getuid()}",
                    ),
                )
            except subprocess.SubprocessError:
                pass  # Lost startup acknowledgement is not permission to retry.
        return active._wait(folder, binding, deadline, _validate)
    except WorkerFailed:
        raise
    except Exception:
        raise Uncertain(
            "Shadow evidence unavailable; reconcile without replay"
        ) from None


def supervise(run, revision, tid):
    return _run(run, revision, tid, submit=True)


def recover(run, revision, tid):
    """Read only the existing attempt; never launch on recovery."""
    return _run(run, revision, tid, submit=False)


if __name__ == "__main__":
    os.umask(0o077)
    mode, run, revision, task, attempt = sys.argv[1:]
    require(
        mode == "_worker" and Path.cwd() == HERE == Path(__file__).resolve().parent,
        "unexpected shadow installation",
    )
    for path in (HERE, ACP, KG):
        private_dir(path)
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HOME),
    )
    _worker(run, revision, int(task), attempt)
