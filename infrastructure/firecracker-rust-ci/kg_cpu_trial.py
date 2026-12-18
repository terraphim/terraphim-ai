"""One offline replay of the actual 57561 workspace, never a provider assignment."""

import argparse
import json
import os
import socket
from pathlib import Path

from checkpoint_preflight import check_mount, command, status_lock
from kg_base import HOME, require
from kg_compare import native
from kg_full import COMMANDS, SHA
from kg_pressure import delta, sample
from kg_suite import suite
from kg_workspace import LOCK, MEMBERS, execute


def process_io():
    # Includes waited-for descendants. Not physical device or guest-only bytes.
    counters = dict(
        line.split(": ") for line in Path("/proc/self/io").read_text().splitlines()
    )
    return {
        key: int(counters[key])
        for key in ("read_bytes", "write_bytes", "cancelled_write_bytes")
    }


def replay(arm, profile_sha=None):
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
        execute(SHA, False, report, full=True, vcpus=vcpus, profile_sha=profile_sha)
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
    parser.add_argument(
        "--profile-sha256", help="operator-approved diagnostic driver digest (fc4 only)"
    )
    parser.add_argument(
        "--require-reads", action="store_true", help="require R8 child read attribution"
    )
    args = parser.parse_args()
    if args.require_reads and not args.profile_sha256:
        parser.error("read attribution requires a pinned profile driver")
    arm = args.arm
    if args.profile_sha256 is not None and arm != "fc4":
        parser.error("diagnostic driver requires fc4")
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
        io_before = process_io()
        result = replay(arm, args.profile_sha256)
        io_after = process_io()
        metrics = delta(before, sample())
        metrics["process_tree_bytes"] = {
            k: v - io_before[k] for k, v in io_after.items()
        }
        if args.profile_sha256 is not None:
            require(
                sum(result["phase_us"].values()) <= metrics["elapsed_us"],
                "phase times exceed replay",
            )
            if args.require_reads:
                require("driver_read_bytes" in result, "missing read attribution")
            if "driver_read_bytes" in result:
                outside = metrics["process_tree_bytes"]["read_bytes"] - sum(
                    result["driver_read_bytes"].values()
                )
                require(outside >= 0, "driver reads exceed process tree")
                metrics["outside_driver_read_bytes"] = outside
    print(
        json.dumps(
            dict(arm=arm, sha=SHA, lock=LOCK, result=result, metrics=metrics),
            sort_keys=True,
        )
    )


if __name__ == "__main__":
    main()
