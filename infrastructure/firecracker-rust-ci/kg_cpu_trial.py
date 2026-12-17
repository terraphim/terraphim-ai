"""One offline replay of the actual 57561 workspace, never a provider assignment."""

import argparse
import json
import os
import socket

from checkpoint_preflight import check_mount, command, status_lock
from kg_base import HOME, require
from kg_compare import native
from kg_full import COMMANDS, SHA
from kg_pressure import delta, sample
from kg_suite import suite
from kg_workspace import LOCK, MEMBERS, execute


def replay(arm):
    report = {}
    if arm == "native":

        def inspect(cmd, result):
            require(result.returncode == 0, f"failed {cmd}")
            if cmd == COMMANDS[-1]:
                report.update(suite(result.stdout))

        steps = []
        ok = native(SHA, [], steps, COMMANDS, inspect_result=inspect)
        require(
            ok and len(steps) == len(COMMANDS) and all(s["result"] == 1 for s in steps),
            "native checks",
        )
    else:
        vcpus = {"fc2": 2, "fc4": 4}[arm]
        execute(SHA, False, report, full=True, vcpus=vcpus)
        require(
            report["status"] == "passed"
            and report["cleanup"]
            and report["restores"] == 0
            and report["root_hit"]
            and report["deps_hit"]
            and report["compiled"] == sorted(MEMBERS),
            "invalid guest evidence",
        )
    return report


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("arm", choices=("native", "fc2", "fc4"))
    arm = parser.parse_args().arm
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(
        HOME=str(HOME), PATH=f"{HOME}/.local/bin:{HOME}/.cargo/bin:/usr/bin", LC_ALL="C"
    )
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HOME),
    )
    lock = HOME / ".terraphim-checkpoint-probe.json"
    require(lock.is_file(), "missing status lock")
    with status_lock(lock):
        before = sample()
        result = replay(arm)
        metrics = delta(before, sample())
    print(
        json.dumps(
            dict(arm=arm, sha=SHA, lock=LOCK, result=result, metrics=metrics),
            sort_keys=True,
        )
    )


if __name__ == "__main__":
    main()
