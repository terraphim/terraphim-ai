"""Run the approved firecracker-rust disk module in a networkless guest."""

import hashlib
import json
import os
from pathlib import Path
import socket
import sys
import tempfile
import time

from checkpoint_preflight import (
    admit,
    check_mount,
    command,
    parse_usage,
    status_lock,
    write_status,
)
from fc_approval import approved
from fc_evidence import evidence
from kg_base import (
    HERE,
    HOME,
    KERNEL,
    KERNEL_SHA,
    LIMIT,
    check_disk,
    disk_identity,
    image,
    require,
    sha,
)
from kg_recovery import clone
from kg_workspace import CACHE, serial_run

ROOT_KEY = "d656c4fdfb773f02c537b5484ee8f77cd97edae1599a80ebf3a97444fb56ce33"
ROOT_SHA = "11f8ea14aa3238f4e229690905c11e3e620ce39af62e5406363907c270f61029"
DRIVER_SHA = "2bf9133d3e5b3523b940517613652a8b2b3fe477447d55dc3f80ab78580fab84"


def verify_file(disk, guest_path, output, digest):
    command("debugfs", "-R", f"dump {guest_path} {output}", disk)
    require(sha(output) == digest, "image content mismatch")


def prepare_root(tmp, base):
    root = tmp / "root.ext4"
    clone(base, root)
    require(
        not root.samefile(base) and root.is_file() and not root.is_symlink(),
        "unsafe clone",
    )
    check_disk(root)
    script = HERE / "fc-disk.sh"
    command("debugfs", "-w", "-R", "rm /kg-workspace", root)
    command("debugfs", "-w", "-R", f"write {script} /kg-workspace", root)
    verify_file(root, "/kg-workspace", tmp / "guest-script", sha(script))
    check_disk(root)
    root.chmod(0o400)
    return root


def prepare(tmp, source, digest):
    tree = tmp / "source"
    tree.mkdir()
    (tree / "disk.rs").write_bytes(source)
    disk = tmp / "source.ext4"
    image(tree, disk, 16)
    verify_file(disk, "/disk.rs", tmp / "verified-source", digest)
    disk.chmod(0o400)
    (tmp / "work/project").mkdir(parents=True)
    image(tmp / "work", tmp / "live.ext4", 128)
    return disk


def storage_guard():
    def usage():
        return parse_usage(command("btrfs", "filesystem", "usage", "-b", "/home"))

    baseline = usage()

    def guard():
        admit(usage(), LIMIT, baseline)

    guard()
    return guard


def proof(root, script):
    # Trusted operator account. st_ctime_ns changes on writes and chmod even
    # when mtime is restored. Never auto-enrol a missing or changed root.
    return dict(
        schema="fc-root-v1",
        base=ROOT_SHA,
        script=sha(script),
        identity=list(disk_identity(root)),
    )


def provision():
    guard = storage_guard()
    base = CACHE / f"root-{ROOT_KEY}/disk.ext4"
    identity = disk_identity(base)
    require(base.resolve() == base and sha(base) == ROOT_SHA, "toolchain drift")
    check_disk(base)
    dest = HERE / "toolchain"
    require(
        not dest.exists() and not dest.is_symlink(), "toolchain already provisioned"
    )
    with tempfile.TemporaryDirectory(dir=HERE) as directory:
        tmp = Path(directory)
        root = prepare_root(tmp, base)
        require(disk_identity(base) == identity, "base changed")
        publish = tmp / "verified"
        publish.mkdir(mode=0o700)
        root = root.rename(publish / "root.ext4")
        record = proof(root, HERE / "fc-disk.sh")
        (publish / "identity.json").write_text(json.dumps(record))
        guard()
        publish.rename(dest)


def verified_root(folder, script):
    root = folder / "root.ext4"
    receipt = folder / "identity.json"
    require(
        folder.resolve() == folder
        and folder.stat().st_uid == os.getuid()
        and folder.stat().st_mode & 0o7777 == 0o700,
        "unsafe toolchain directory",
    )
    info = receipt.lstat()
    require(
        not receipt.is_symlink()
        and receipt.is_file()
        and info.st_nlink == 1
        and info.st_uid == os.getuid()
        and info.st_mode & 0o7777 == 0o600
        and 0 < info.st_size < 4096,
        "unsafe root receipt",
    )
    record = proof(root, script)
    require(
        json.loads(receipt.read_text()) == record,
        "toolchain changed; reprovision offline",
    )
    return root, record["identity"]


def execute(source, report):
    guard = storage_guard()
    require(
        sha(KERNEL) == KERNEL_SHA and sha(HERE / "kg_workspace") == DRIVER_SHA,
        "runtime drift",
    )
    start = time.monotonic()
    root, identity = verified_root(HERE / "toolchain", HERE / "fc-disk.sh")
    report.update(
        root_hit=True,
        root_key=ROOT_KEY,
        root_check_ms=round((time.monotonic() - start) * 1000, 3),
    )
    with tempfile.TemporaryDirectory(dir=HERE) as directory:
        tmp = Path(directory)
        disk = prepare(tmp, source, report["source_sha256"])
        guard()
        require(list(disk_identity(root)) == identity, "toolchain changed")
        before_vm = time.monotonic()
        log = serial_run(tmp, root, disk, False, guard, HERE)
        report["vm_seconds"] = round(time.monotonic() - before_vm, 3)
        try:
            report.update(evidence(log))
        except ValueError:
            (HERE / "last-failure.log").write_text(log[-65536:])
            raise
    guard()
    require(
        not tmp.exists() and list(disk_identity(root)) == identity,
        "cleanup or root identity failed",
    )
    report.update(cleanup=True, status="passed")


def main(revision):
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(HOME=str(HOME), PATH="/usr/bin", LC_ALL="C")
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HERE),
    )
    with status_lock(HOME / ".terraphim-checkpoint-probe.json") as lock:
        # Reject before allocating a VM or replacing the last successful report.
        if revision == "--provision":
            provision()
            return
        started = time.monotonic()
        source = approved(HERE, revision)
        report = dict(
            admission_ms=round((time.monotonic() - started) * 1000, 3),
            project="firecracker-rust",
            workload="disk",
            sha=revision,
            source_sha256=hashlib.sha256(source).hexdigest(),
            started_unix=int(time.time()),
            status="running",
        )
        write_status(lock, report)
        try:
            execute(source, report)
        except BaseException as exc:
            report.update(status="failed", error=type(exc).__name__)
            raise
        finally:
            report["seconds"] = round(time.monotonic() - started, 3)
            write_status(lock, report)
        print(
            f"firecracker-rust {revision}: tests={report['tests']} restores={report['restores']} root_hit=true cleanup=true seconds={report['seconds']}"
        )


if __name__ == "__main__":
    if len(sys.argv) != 2:
        raise SystemExit("expected one approved commit")
    main(sys.argv[1])
