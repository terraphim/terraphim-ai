"""R19: one ACP shadow execution per acknowledged assignment. No provider RPCs."""

from contextlib import ExitStack
import os
from pathlib import Path
import socket
import subprocess
import sys
import time

import kg_active as records
import kg_handoff
from checkpoint_preflight import check_mount, command
from kg_base import HOME, require
from kg_shared_runner import private_dir
from acp_capacity import replay_lock
from kg_workspace import fingerprint

HERE = HOME / ".local/share/acp-r19"
KG = HOME / ".local/share/terraphim-kg-shared"
STATE = HOME / ".local/state/terraphim-acp-shadow"
BUDGET = 565
WorkerFailed = records.WorkerFailed
Uncertain = records.Uncertain


def _assignment(state, run, revision, tid):
    # pending checks the private directory, executing marker and provider receipt.
    require(
        type(tid) is int and kg_handoff.pending(state) == (run, revision, tid),
        "wrong ACP handoff",
    )
    return state / f"active-{run}", dict(
        schema="acp-active-v1", run=run, sha=revision, task=tid
    )


def _command(binding, attempt):
    return [
        "/usr/bin/systemd-run",
        "--user",
        "--collect",
        "--quiet",
        "--service-type=exec",
        f"--unit=terraphim-acp-shadow-{binding['run']}.service",
        f"--working-directory={HERE}",
        *(
            f"--property={item}"
            for item in (
                "RuntimeMaxSec=540",
                "TimeoutStartSec=15",
                "TimeoutStopSec=15",
                "KillMode=control-group",
                "SendSIGKILL=yes",
                "Restart=no",
                "UMask=0077",
                "MemoryMax=7G",
                "CPUQuota=400%",
                "TasksMax=192",
                "LimitCORE=0",
                "LimitFSIZE=4G",
                "NoNewPrivileges=yes",
                "StandardOutput=null",
                "StandardError=null",
            )
        ),
        "--",
        "/usr/bin/env",
        "-i",
        f"HOME={HOME}",
        "PATH=/usr/bin",
        "LC_ALL=C",
        f"PYTHONPATH={KG}",
        "/usr/bin/python3",
        "-B",
        "-s",
        str(HERE / "acp_active.py"),
        "_worker",
        binding["run"],
        binding["sha"],
        str(binding["task"]),
        attempt,
    ]


def _publish(folder, binding, attempt, report):
    # None is reserved for a definite admission or execution failure. No guest output or
    # exception text goes into a failure record. All other errors stay unknown.
    doc = dict(binding, attempt=attempt, report=report)
    records._save(folder / "complete.json", dict(doc, checksum=fingerprint(doc)))


def _worker(run, revision, tid, attempt):
    import acp_job

    folder, binding = _assignment(STATE, run, revision, tid)
    records._start(folder, binding, attempt)
    # An admission refusal before execute is a known failure, not a lost VM.
    # Never convert a failed postflight or changed claim into a completion.
    with ExitStack() as stack:
        try:
            stack.enter_context(
                replay_lock(wait_seconds=30, source=revision != acp_job.REVISION)
            )
        except (ValueError, OSError, subprocess.SubprocessError):
            report = None
        else:
            require(
                _assignment(STATE, run, revision, tid) == (folder, binding),
                "ACP handoff changed",
            )
            try:
                report = acp_job.execute(run, revision, folder / "started")
            except Exception:
                report = None
            else:
                require(isinstance(report, dict), "invalid ACP execution report")
                acp_job.validate(report, run, revision)
    require(
        _assignment(STATE, run, revision, tid) == (folder, binding),
        "ACP handoff changed",
    )
    _publish(folder, binding, attempt, report)
    if report is None:
        raise WorkerFailed("ACP execution failed")


def _wait(folder, binding, deadline, validate):
    attempt = records._request(folder, binding)
    result = folder / "complete.json"
    while not os.path.lexists(result):
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise Uncertain("ACP completion unknown; do not replay")
        time.sleep(min(0.25, remaining))
    private_dir(folder / "started")
    doc = records._load(result)
    require(doc.pop("checksum") == fingerprint(doc), "damaged ACP completion")
    report = doc.pop("report")
    require(
        doc == dict(binding, attempt=attempt)
        and records._request(folder, binding) == attempt,
        "wrong ACP attempt",
    )
    run, revision, tid = binding["run"], binding["sha"], binding["task"]
    require(
        _assignment(folder.parent, run, revision, tid) == (folder, binding),
        "changed ACP claim",
    )
    if report is None:
        raise WorkerFailed("ACP execution failed")
    require(isinstance(report, dict), "missing ACP report")
    validate(report, run, revision)
    return report


def _run(run, revision, tid, *, submit):
    try:
        from acp_job import validate

        deadline = time.monotonic() + BUDGET
        folder, binding = _assignment(STATE, run, revision, tid)
        if submit:
            require(sys.platform == "linux", "Linux user systemd required")
            attempt = records._reserve(folder, binding)
            # Wait only for startup. The service owns its own cgroup and does
            # not inherit a client pipe. A lost startup reply is not a retry.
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
                pass  # Only durable, assignment-bound evidence decides the outcome.
        return _wait(folder, binding, deadline, validate)
    except WorkerFailed:
        raise
    except Exception:
        raise Uncertain("ACP evidence unavailable; reconcile without replay") from None


def supervise(run: str, revision: str, tid: int) -> dict:
    """Call once after kg_handoff.start and after releasing the JSON work lock."""
    return _run(run, revision, tid, submit=True)


def recover(run: str, revision: str, tid: int) -> dict:
    """Wait for this attempt only. Never submit, replay or post to the provider."""
    return _run(run, revision, tid, submit=False)


if __name__ == "__main__":
    os.umask(0o077)
    mode, run, revision, task, attempt = sys.argv[1:]
    require(
        mode == "_worker" and Path.cwd() == HERE == Path(__file__).resolve().parent,
        "unexpected ACP installation",
    )
    private_dir(HERE)
    private_dir(KG)
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HOME),
    )
    _worker(run, revision, int(task), attempt)
