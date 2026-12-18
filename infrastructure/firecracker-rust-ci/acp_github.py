"""Fixed, argument-free private replay. The GitHub worker sees only the exit status."""

import json
import os
from pathlib import Path
import socket
import sys
import tempfile

import acp_job
from acp_capacity import replay_lock
from acp_listener import HOME_DIR
from checkpoint_preflight import check_mount, command
from kg_base import HOME, require
from kg_shared_runner import private_dir


def main():
    require(len(sys.argv) == 1, "no job inputs")
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(HOME=str(HOME), PATH="/usr/bin", LC_ALL="C")
    require(
        Path.cwd() == HOME_DIR == Path(__file__).resolve().parent,
        "unexpected installation",
    )
    private_dir(HOME_DIR)
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HOME),
    )
    with replay_lock(), tempfile.TemporaryDirectory(dir=HOME_DIR) as folder:
        before = acp_job.binding()
        result = acp_job.p.run("same", evidence=Path(folder))
        require(
            before == acp_job.binding()
            and result["digest"] == acp_job.p.SUITES["same"]
            and result["tests"] == 137
            and result["ignored"]
            == result["workspace_builds"]
            == result["dependency_builds"]
            == 0,
            "unexpected ACP result",
        )
        receipt = Path(folder) / "result.json"
        receipt.write_text(json.dumps(result, allow_nan=False))
        receipt.replace(HOME_DIR / "github-last.json")


if __name__ == "__main__":
    main()
