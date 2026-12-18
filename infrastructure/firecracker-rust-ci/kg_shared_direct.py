"""Dedicated KG public-repo runner. Only the reviewed qualification commit."""

import json
import os
import socket
import sys

from kg_base import HERE, HOME, require
from kg_shared_job import execute
from kg_shared_runner import private_dir, work_lock, check_mount, command

REVISION = "3d196fd780ef778f080dbcb26bc2315e1f65a21d"


def main():
    require(len(sys.argv) == 1, "no job inputs")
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
    from kg_batch import join

    result = join("direct", REVISION)
    if result is None:
        with work_lock(wait_seconds=420):
            result = execute(REVISION)
    require(result["sha"] == REVISION, "unexpected workload")
    print(json.dumps(result, allow_nan=False))


if __name__ == "__main__":
    main()
