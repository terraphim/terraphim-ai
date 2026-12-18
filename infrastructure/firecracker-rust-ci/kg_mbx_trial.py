"""Private Linux operator: python3 -B -s kg_mbx_trial.py
beside provisioned kg_cpu_trial.py. Offline replay only; JSON evidence on stdout.
"""

import json
import os
from pathlib import Path
import re
import socket
import stat
import subprocess
import sys
import tempfile
import time

from checkpoint_preflight import admit, check_mount, command, status_lock
from kg_base import HERE, HOME, LIMIT, require, sha
from kg_compare import CACHE, sandbox, usage
from kg_full import COMMANDS, SHA
from kg_suite import suite
from kg_workspace import LOCK, MEMBERS, checkout

MBX = HOME / ".local/opt/mbx-1.32.0/mbx"
MBX_SHA = "378076b926b7f006e3027fb8f127f3917ccd5a6f71f68e104cde82f1985d2e6e"
PLAN = (
    "cargo fmt --all -- --check",
    "cargo clippy --workspace --all-targets -- -D warnings",
    "cargo build --workspace",
    "cargo test --workspace --no-fail-fast",
)


def plan(shared):
    if shared is None:
        return PLAN
    return tuple("/mbx " + cmd.removeprefix("cargo ") for cmd in PLAN)


def trial_command(work, shared, argv):
    args = sandbox(work)
    if shared is not None:
        args.extend(
            [
                "--ro-bind",
                HOME / ".local/share/mbx/bin/cargo",
                "/shim/cargo",
                "--ro-bind",
                MBX,
                "/mbx",
                "--bind",
                shared,
                "/mbx-home",
            ]
        )
        for key, value in {
            "HOME": "/mbx-home",
            "XDG_CACHE_HOME": "/mbx-home/.cache",
            "XDG_CONFIG_HOME": "/mbx-home/.config",
            "XDG_DATA_HOME": "/mbx-home/.local/share",
            "XDG_STATE_HOME": "/mbx-home/.local/state",
            "MBX_CARGO_SHIM_MODE": "1",
            "MBX_CARGO_SHIM_PATH": "/shim/cargo",
            "MBX_RESTORE_HARDLINK": "false",
        }.items():
            if argv[1] == "stats" and key.startswith("MBX_CARGO_SHIM_"):
                continue
            args.extend(["--setenv", key, value])
    return [*args, "--", *argv]


def invoke(work, shared, argv, deadline, *, stats=False):
    remaining = deadline - time.monotonic()
    require(remaining > 0, "leg deadline exceeded")
    return subprocess.run(
        trial_command(work, shared, argv),
        env={},
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE if stats else subprocess.STDOUT,
        text=True,
        timeout=min(10, remaining) if stats else remaining,
    )


def stats_json(work, shared, deadline):
    result = invoke(work, shared, ["/mbx", "stats", "--json"], deadline, stats=True)
    if result.returncode:
        return {"available": False, "exit": result.returncode}
    require(len(result.stdout) <= 65536, "oversized mbx stats")
    try:
        data = json.loads(result.stdout, parse_constant=int)
    except ValueError:
        return {"available": False, "reason": "invalid JSON"}
    return {"available": True, "data": data}


def leg(name, shared, guard):
    guard()
    start = time.monotonic()
    deadline = start + 240
    steps = []
    compiled = set()
    with tempfile.TemporaryDirectory(dir=HERE) as tmp:
        work = Path(tmp)
        checkout(SHA, work / "project")
        (work / "project/target").mkdir()
        guard()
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
            env={},
            stdin=subprocess.DEVNULL,
        )
        for cmd in plan(shared):
            guard()
            before = time.monotonic()
            result = invoke(work, shared, cmd.split(), deadline)
            seconds = time.monotonic() - before
            require(
                result.returncode == 0, f"{name}: {cmd} failed ({result.returncode})"
            )
            crates = re.findall(r"^\s*Compiling ([\w-]+)", result.stdout, re.M)
            # A cached build must not be credited for compilations seen only in test
            # (or vice versa). Require the workspace in both fresh profiles.
            if cmd.split()[1] in ("build", "test"):
                require(
                    set(crates) == set(MEMBERS),
                    f"{name}: incomplete compilation: {cmd}",
                )
            compiled.update(crates)
            steps.append(dict(command=cmd, seconds=round(seconds, 6), compiled=crates))
        tests = suite(result.stdout)
        require(tests["tests"] == 16, "unexpected push 57561 suite")
        require(
            compiled == set(MEMBERS), f"{name}: compilation drift: {sorted(compiled)}"
        )
        report = dict(arm=name, steps=steps, compiled=sorted(compiled), **tests)
        report["cargo_seconds"] = round(sum(step["seconds"] for step in steps), 6)
        if shared is not None:
            guard()
            report["stats"] = stats_json(work, shared, deadline)
            require(report["stats"]["available"], f"{name}: mbx stats unavailable")
        guard()
    report["elapsed_seconds"] = round(time.monotonic() - start, 6)
    return report


def main():
    require(sys.platform == "linux" and len(sys.argv) == 1, "Linux only; no arguments")
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(HOME=str(HOME), PATH="/usr/bin", LC_ALL="C")
    require(SHA == "704564dcc55a27fc0bd717aae8c4d35fcd69173e", "push 57561 SHA drift")
    require(
        LOCK == "7600e84d9de9df21b5b377f961bb2ee0d7a157ff64c29aaebbc1892d0d00b7b7",
        "lock drift",
    )
    require(tuple(COMMANDS) == PLAN, "command drift")
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HERE),
    )
    lock = HOME / ".terraphim-checkpoint-probe.json"
    require(lock.is_file(), "missing status lock")
    with status_lock(lock) as held:
        require(held.read(), "empty status lock")
        baseline = usage()
        admit(baseline, LIMIT)
        identity = MBX.lstat()
        require(
            stat.S_ISREG(identity.st_mode)
            and identity.st_uid == os.getuid()
            and not identity.st_mode & 0o6022
            and os.access(MBX, os.X_OK),
            "unsafe mbx binary",
        )
        digest = sha(MBX)
        require(digest == MBX_SHA, "unexpected mbx 1.32.0 digest")

        def guard():
            admit(usage(), LIMIT, baseline)
            require(
                os.path.samestat(os.fstat(held.fileno()), lock.lstat()), "lock replaced"
            )
            current = MBX.lstat()
            require(
                os.path.samestat(identity, current)
                and identity.st_ctime_ns == current.st_ctime_ns,
                "mbx changed",
            )

        native = leg("native", None, guard)
        legs = [native]
        with tempfile.TemporaryDirectory(dir=HERE) as shared:
            for arm in ("mbx-cold", "mbx-warm"):
                trial = leg(arm, Path(shared), guard)
                require(trial["cases"] == native["cases"], "suite mismatch")
                legs.append(trial)
        guard()
    print(
        json.dumps(
            dict(run=57561, sha=SHA, lock=LOCK, mbx_sha256=digest, legs=legs),
            sort_keys=True,
            allow_nan=False,
        )
    )


if __name__ == "__main__":
    main()
