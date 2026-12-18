"""One bounded generation attempt. Caller must release work_lock before entry."""

import json
import os
import re
import secrets
import subprocess
import sys
import tempfile

from kg_base import HERE, HOME, require
from kg_generation import SCHEMA
from kg_workspace import LOCK, fingerprint

# A transient service is a sibling, not a child of the runner's resource cgroup.
PROPERTIES = (
    "RuntimeMaxSec=360",
    "TimeoutStartSec=15",
    "TimeoutStopSec=15",
    "KillMode=control-group",
    "SendSIGKILL=yes",
    "Restart=no",
    "UMask=0077",
    "NoNewPrivileges=yes",
    "MemoryMax=7G",
    "CPUQuota=400%",
    "TasksMax=192",
    "LimitCORE=0",
)
MAX_REPORT = 65536


def _command(unit, baseline, revision):
    for sha in (baseline, revision):
        require(
            isinstance(sha, str) and re.fullmatch("[0-9a-f]{40}", sha),
            "invalid generation revision",
        )
    return [
        "/usr/bin/systemd-run",
        "--user",
        "--wait",
        "--collect",
        "--quiet",
        "--pipe",
        "--service-type=exec",
        f"--unit={unit}",
        f"--working-directory={HERE}",
        *(f"--property={item}" for item in PROPERTIES),
        "--",
        "/usr/bin/python3",
        "-B",
        "-s",
        "-E",
        str(HERE / "kg_generation.py"),
        "--provider",
        baseline,
        revision,
    ]


def _unique(pairs):
    result = dict(pairs)
    require(len(result) == len(pairs), "duplicate generation key")
    return result


def _report(data, baseline, revision):
    require(0 < len(data) <= MAX_REPORT, "missing or oversized generation evidence")
    report = json.loads(data.decode("utf-8"), object_pairs_hook=_unique)
    require(
        isinstance(report, dict)
        and set(report) == {"pointer", "rows", "steps"}
        and isinstance(report["pointer"], dict)
        and report["pointer"].get("baseline") == baseline
        and report["pointer"].get("revision") == revision
        and isinstance(report["rows"], list)
        and isinstance(report["steps"], list),
        "unexpected generation evidence",
    )
    pointer = report["pointer"].copy()
    checksum = pointer.pop("checksum", None)
    require(
        pointer.get("schema") == SCHEMA
        and pointer.get("lock") == LOCK
        and checksum == fingerprint(pointer),
        "generation pointer mismatch",
    )
    return report


def supervise(baseline, revision):
    """Return provider evidence for revalidation under a newly acquired work_lock.

    The CLI owns the existing JSON lock. Never retry a lost completion: the
    generation pointer may already have been atomically promoted.
    """
    require(sys.platform == "linux", "Linux user systemd required")
    unit = f"terraphim-kg-generation-{secrets.token_hex(16)}.service"
    command = _command(unit, baseline, revision)
    return _report(_wait(unit, command), baseline, revision)


def _wait(unit, command):
    runtime = f"/run/user/{os.getuid()}"
    options = dict(
        env=dict(HOME=str(HOME), PATH="/usr/bin", LC_ALL="C", XDG_RUNTIME_DIR=runtime),
        stdin=subprocess.DEVNULL,
        stderr=subprocess.DEVNULL,
        check=True,
    )
    # --wait propagates service failure, unlike successful submission. --pipe
    # keeps the CLI report out of the journal; bound reads even on malformed output.
    with tempfile.TemporaryFile() as output:
        try:
            subprocess.run(command, stdout=output, timeout=410, **options)
        except BaseException:
            # Killing the local systemd-run client does not stop the service.
            # If the manager is unreachable its independent runtime cap remains.
            subprocess.run(
                ["/usr/bin/systemctl", "--user", "stop", unit],
                stdout=subprocess.DEVNULL,
                timeout=35,
                check=False,
                env=options["env"],
                stdin=subprocess.DEVNULL,
                stderr=subprocess.DEVNULL,
            )
            raise
        output.seek(0)
        return output.read(MAX_REPORT + 1)
