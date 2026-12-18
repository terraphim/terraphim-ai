"""R22: dry-run by default. --apply retires only verified prior ACP generations."""

import argparse
from contextlib import ExitStack
from itertools import islice
import json
import os
import socket
import sys

import acp_generation as g
from checkpoint_preflight import GiB, check_mount, command, status_lock
from kg_base import HOME, disk_identity, require
from kg_compare import usage
from kg_shared_runner import LOCK, private_dir

THRESHOLD = 140 * GiB
STORES = ("generations", "workspaces")


def _history(store):
    # Only an absent store is optional. Do not follow dangling links or scan
    # an unexpectedly large directory before calling the canonical validator.
    try:
        info = store.lstat()
    except FileNotFoundError:
        return []
    private_dir(store)
    require(info.st_dev == store.parent.stat().st_dev, "wrong ACP filesystem")
    with os.scandir(store) as entries:
        require(len(list(islice(entries, 4))) < 4, "unexpected ACP store contents")
    return g._history(store)


def retire(store, history, *, save=g._save):
    """Under the status lock, commit the survivor before touching the old disk."""
    require(len(history) == 2 and _history(store) == history, "ACP history changed")
    newest, older = history
    save(store, [newest])  # file fsync, atomic replace, directory fsync
    # An interrupted save/deletion deliberately leaves an orphan. Never roll
    # back, adopt or collect it: the next _history call must stop for review.
    private_dir(store)
    record = dict(schema=g.SCHEMA, entries=[newest])
    record["checksum"] = g.fingerprint(record)
    require(g.private_json(store / "current.json")[0] == record, "ACP index changed")
    for entry in history:
        disk = store / (entry["key"] + ".ext4")
        require(list(disk_identity(disk)) == entry["identity"], "ACP disk changed")
    (store / (older["key"] + ".ext4")).unlink()
    g._sync(store)
    require(_history(store) == [newest], "ACP retirement incomplete")


def _free(sample):
    free = sample()
    require(type(free) is int and free >= 0, "invalid free-space measurement")
    return free


def collect(base, lock, sample, *, apply=False):
    """Inspect at most two stores, removing at most one prior disk per store."""
    report = dict(dry_run=not apply, threshold_bytes=THRESHOLD, stores={}, pruned=0)
    private_dir(base)
    prior = lock.lstat()  # status_lock normally permits creation; GC does not.
    with ExitStack() as stack:
        try:
            held = stack.enter_context(status_lock(lock))
        except BlockingIOError:
            return dict(report, status="busy")
        require(
            os.path.samestat(prior, os.fstat(held.fileno())), "status lock replaced"
        )
        histories = {name: _history(base / name) for name in STORES}
        free = report["free_bytes"] = _free(sample)
        for name, history in histories.items():
            row = dict(count=len(history), action="keep")
            report["stores"][name] = row
            if len(history) < 2 or free >= THRESHOLD:
                continue
            row.update(action="would_prune", key=history[1]["key"])
            if apply:
                require(os.path.samestat(prior, lock.lstat()), "status lock changed")
                retire(base / name, history)
                row["action"] = "pruned"
                report["pruned"] += 1
                free = _free(sample)
        return dict(report, status="ok", free_after_bytes=free)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--dry-run", action="store_true", help="report only (default)")
    mode.add_argument("--apply", action="store_true", help="apply the bounded policy")
    args = parser.parse_args()
    base = g.a.BASE
    require(base == HOME / ".local/share/acp-r19", "unexpected ACP installation")
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", base),
    )
    # usage().free is min(Btrfs free minimum, statfs). Do not use work_lock or
    # replay_lock: insufficient build headroom is precisely when GC is needed.
    return collect(base, LOCK, lambda: usage().free, apply=args.apply)


if __name__ == "__main__":
    os.umask(0o077)
    try:
        print(json.dumps(main(), sort_keys=True))
    except Exception as exc:
        print(json.dumps(dict(status="failed", error=str(exc))))
        sys.exit(1)
