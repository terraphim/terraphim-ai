"""Run the locally reviewed KG revision without a GitHub checkout or credentials."""

import json
import os
import re
import socket
import sys

from checkpoint_preflight import check_mount, command
from kg_base import HERE, HOME, require
from kg_shared_job import execute
from kg_shared_runner import private_dir, work_lock
from kg_workspace import private_json


PIN = HERE / "github-pin.json"


def load_pin(path):
    """Read the GitHub main pin without opening the Gitea runner identity."""
    pin, _ = private_json(path)
    require(
        set(pin) == {"repository", "ref", "sha"}
        and pin["repository"] == "terraphim/terraphim-kg-agents"
        and pin["ref"] == "refs/heads/main"
        and isinstance(pin["sha"], str)
        and re.fullmatch("[0-9a-f]{40}", pin["sha"]),
        "invalid operator pin",
    )
    return pin["sha"]


def run(pin, acquire, test):
    """Select the local revision and verify the test report under one work lock."""
    with acquire():
        revision = load_pin(pin)
        report = test(revision)
        require(report["sha"] == revision, "workload revision mismatch")
        return report


def main():
    """Accept no arguments and emit one JSON report on success."""
    if len(sys.argv) != 1:
        print("KG shared GitHub accepts no arguments", file=sys.stderr)
        return 2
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
    from functools import partial
    from kg_batch import join

    revision = load_pin(PIN)
    result = join("controller", revision)
    if result is None:
        result = run(PIN, partial(work_lock, wait_seconds=420), execute)
    require(result["sha"] == revision == load_pin(PIN), "workload pin changed")
    print(json.dumps(result, allow_nan=False))
    return 0


if __name__ == "__main__":
    try:
        sys.exit(main())
    except Exception as exc:
        print("KG shared GitHub failed:", type(exc).__name__, file=sys.stderr)
        sys.exit(1)
