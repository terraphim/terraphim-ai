"""Single-use shared KG runs. Recovery reads local evidence; it never posts to Gitea."""

import argparse
import json
import os
import re
import secrets
import socket
import subprocess
import sys
import tempfile
import time

from kg_base import HERE, HOME, require
from checkpoint_preflight import check_mount, command
from kg_full import PINS, guest_steps
from kg_shared_runner import PIN, STATE, private_dir, work_lock
from kg_shared_suite import validate_cases
from kg_supervise import PROPERTIES, MAX_REPORT
from kg_workspace import MEMBERS, fingerprint, private_json


class WorkerFailed(ValueError):
    """The worker recorded an execution exception, not a transport loss."""


class Uncertain(SystemExit):
    """Bypass deliver's Exception handler: no provider posts on unknown completion."""


def _sync(directory):
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _save(path, value):
    raw = json.dumps(value, sort_keys=True).encode()
    require(len(raw) <= MAX_REPORT, "oversized active record")
    with tempfile.NamedTemporaryFile(dir=path.parent, delete=False) as file:
        file.write(raw)
        file.flush()
        os.fsync(file.fileno())
    # Reservation and worker each have a single exclusive writer. Never replace
    # an existing result, even after a client dies between publication and fsync.
    require(not os.path.lexists(path), "active record already published")
    os.rename(file.name, path)
    _sync(path.parent)


def _load(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    with os.fdopen(fd, "rb") as file:
        info = os.fstat(fd)
        require(
            info.st_mode == 0o100600
            and info.st_nlink == 1
            and info.st_uid == os.getuid()
            and 0 < info.st_size <= MAX_REPORT,
            "unsafe active record",
        )
        raw = file.read(MAX_REPORT + 1)
    value = json.loads(raw)
    require(
        isinstance(value, dict) and raw == json.dumps(value, sort_keys=True).encode(),
        "invalid active record",
    )
    return value


def _binding(state, pin, run, revision, exercise):
    require(
        isinstance(run, str) and re.fullmatch("[1-9][0-9]{0,15}", run), "invalid run"
    )
    require(
        isinstance(revision, str) and re.fullmatch("[0-9a-f]{40}", revision),
        "invalid revision",
    )
    private_dir(state)
    settings, pin_hash = private_json(pin)
    if exercise:
        require(
            revision in {settings["sha"], *(sha for _, sha in PINS.values())},
            "exercise requires reviewed revision",
        )
        receipt = None
    else:
        doc, receipt = private_json(state / run)
        require(
            set(doc) == {"run", "task", "sha"}
            and doc["run"] == run
            and doc["sha"] == revision
            and type(doc["task"]) is int
            and doc["task"] > 0,
            "wrong provider claim",
        )
    scope = "exercise" if exercise else "active"
    return state / f"{scope}-{run}", dict(
        schema="kg-active-v1",
        scope=scope,
        run=run,
        sha=revision,
        pin=pin_hash,
        receipt=receipt,
    )


def _reserve(folder, binding):
    # One namespace per run, NOT per SHA. A failed launch is not permission to retry.
    folder.mkdir(mode=0o700)
    _sync(folder.parent)
    attempt = secrets.token_hex(16)
    _save(folder / "request.json", dict(binding, attempt=attempt))
    return attempt


def _request(folder, binding):
    private_dir(folder)
    doc = _load(folder / "request.json")
    attempt = doc.pop("attempt")
    require(
        doc == binding and re.fullmatch("[0-9a-f]{32}", attempt), "active request drift"
    )
    return attempt


def _validate(report, revision):
    counters = {"tests", "hits", "misses", "restores", "bypasses", "unconsulted"}
    require(
        isinstance(report, dict)
        and set(report) == counters | {"mode", "sha", "phases", "compiled", "cases"}
        and report["sha"] == revision
        and isinstance(revision, str)
        and re.fullmatch("[0-9a-f]{40}", revision)
        and report["mode"] in ("binary", "cache", "seed"),
        "wrong active report",
    )
    require(
        all(type(report[k]) is int and 0 <= report[k] < 10**16 for k in counters)
        and report["restores"] <= 1,
        "invalid counters",
    )
    require(
        report["phases"] == ["build", "quiesce", "resume", "test", "stop"]
        and report["compiled"]
        == ([] if report["mode"] == "binary" else sorted(MEMBERS)),
        "invalid guest phases",
    )
    validate_cases(report["cases"])
    require(len(report["cases"]) == report["tests"], "case count drift")


def _start(folder, binding, attempt):
    require(_request(folder, binding) == attempt, "wrong active attempt")
    started = folder / "started"
    started.mkdir(mode=0o700)
    _sync(folder)


def _finish(folder, binding, attempt, report):
    _validate(report, binding["sha"])
    doc = dict(binding, attempt=attempt, report=report)
    _save(folder / "complete.json", dict(doc, checksum=fingerprint(doc)))


def _read(folder, binding):
    attempt = _request(folder, binding)
    private_dir(folder / "started")
    require(not os.path.lexists(folder / "failed"), "worker failed")
    doc = _load(folder / "complete.json")
    require(doc.pop("checksum") == fingerprint(doc), "damaged active completion")
    report = doc.pop("report")
    require(doc == dict(binding, attempt=attempt), "wrong active completion")
    _validate(report, binding["sha"])
    return report


def _await(folder, binding, deadline):
    _request(folder, binding)
    while not os.path.lexists(folder / "complete.json"):
        if os.path.lexists(folder / "failed"):
            require(
                _load(folder / "failed")
                == dict(binding, attempt=_request(folder, binding)),
                "wrong failure record",
            )
            raise WorkerFailed("active worker failed")
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            raise Uncertain("active completion unknown; reconcile without replay")
        time.sleep(min(remaining, 0.25))
    return _read(folder, binding)


def recover(run, revision, *, exercise=False):
    """Wait at most 360 seconds for a reserved run, without issuing any RPC or launch."""
    folder, binding = _binding(STATE, PIN, run, revision, exercise)
    report = _await(folder, binding, time.monotonic() + 360)
    require(
        _binding(STATE, PIN, run, revision, exercise) == (folder, binding),
        "active claim drift",
    )
    return report


def append(report, rows, steps):
    """Reproduce kg_shared_job.perform without invoking execute again."""
    _validate(report, report["sha"])
    guest_steps(rows, steps, 4)
    rows.append(
        "KG shared sha={sha} mode={mode} tests={tests} restores={restores} hits={hits} misses={misses}".format(
            **report
        )
    )
    rows.extend("PASS " + case for case in report["cases"])
    return True


def _worker(run, revision, exercise, attempt):
    from kg_shared_job import execute

    with work_lock():
        folder, binding = _binding(STATE, PIN, run, revision, exercise)
        if not exercise:
            from kg_handoff import pending

            job = pending(STATE)
            require(
                job is not None and job[:2] == (run, revision), "no executing handoff"
            )
        _start(folder, binding, attempt)
        try:
            report = execute(revision)
        except Exception:
            _save(folder / "failed", dict(binding, attempt=attempt))
            raise
        require(
            _binding(STATE, PIN, run, revision, exercise) == (folder, binding),
            "active claim changed",
        )
    # Only publish after successful scratch cleanup and lock release.
    _finish(folder, binding, attempt, report)


def _command(binding, attempt):
    return [
        "/usr/bin/systemd-run",
        "--user",
        "--wait",
        "--collect",
        "--quiet",
        "--service-type=exec",
        f"--unit=terraphim-kg-{binding['scope']}-{binding['run']}.service",
        f"--working-directory={HERE}",
        *(f"--property={item}" for item in PROPERTIES),
        "--property=StandardOutput=null",
        "--property=StandardError=null",
        "--",
        "/usr/bin/python3",
        "-B",
        "-s",
        "-E",
        str(HERE / "kg_active.py"),
        "_exercise" if binding["scope"] == "exercise" else "_worker",
        binding["run"],
        binding["sha"],
        attempt,
    ]


def _interrupt(client, folder):
    deadline = time.monotonic() + 60
    while not (folder / "started").is_dir():
        require(
            client.poll() is None and time.monotonic() < deadline,
            "exercise did not start",
        )
        time.sleep(0.05)
    require(
        client.poll() is None and not (folder / "complete.json").exists(),
        "missed interruption window",
    )
    client.kill()
    require(client.wait(timeout=5) == -9, "waiting client not interrupted")


def supervise(run, revision, *, exercise=False):
    """Submit once outside work_lock. Losing the waiting client never stops the sibling."""
    require(sys.platform == "linux", "Linux user systemd required")
    folder, binding = _binding(STATE, PIN, run, revision, exercise)
    try:
        attempt = _reserve(folder, binding)
        deadline = time.monotonic() + 405
        with subprocess.Popen(
            _command(binding, attempt),
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            env=dict(
                HOME=str(HOME),
                PATH="/usr/bin",
                LC_ALL="C",
                XDG_RUNTIME_DIR=f"/run/user/{os.getuid()}",
            ),
        ) as client:
            try:
                if exercise:
                    _interrupt(client, folder)
                else:
                    client.wait(timeout=405)
            finally:
                if client.poll() is None:
                    client.kill()
                    client.wait()
        # A client exit code alone proves neither success nor failure. The worker
        # may still own the lock and be running after systemd-run disappeared.
        report = _await(folder, binding, min(deadline, time.monotonic() + 360))
        require(
            _binding(STATE, PIN, run, revision, exercise) == (folder, binding),
            "active claim drift",
        )
        return report
    except WorkerFailed:
        raise
    except Exception:
        raise Uncertain("active outcome unknown; reconcile without replay") from None


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "mode",
        choices=["exercise", "recover-exercise", "recover", "_worker", "_exercise"],
    )
    parser.add_argument("run")
    parser.add_argument("revision")
    parser.add_argument("attempt", nargs="?")
    args = parser.parse_args()
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(HOME=str(HOME), PATH="/usr/bin", LC_ALL="C")
    require(
        HERE == HOME / ".local/share/terraphim-kg-shared", "unexpected installation"
    )
    private_dir(HERE)
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HOME),
    )
    if args.mode.startswith("_"):
        return _worker(args.run, args.revision, args.mode == "_exercise", args.attempt)
    require(args.attempt is None, "unexpected argument")
    if args.mode == "exercise":
        report = supervise(args.run, args.revision, exercise=True)
    else:
        report = recover(
            args.run, args.revision, exercise=args.mode == "recover-exercise"
        )
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main()
