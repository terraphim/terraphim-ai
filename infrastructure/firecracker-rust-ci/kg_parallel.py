"""Operator only: python3 -B kg_parallel.py LEFT_FULL_SHA RIGHT_FULL_SHA.

Two private cold boots of retained pre-test disks. No store publication,
recovery checkpoints, provider tasks or resource-limit overrides.
"""

import argparse
from contextlib import ExitStack, contextmanager
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import secrets
import signal
import socket
import subprocess
import tempfile
import time

import kg_shared_job as shared
import kg_workspace as w
from kg_base import check_disk, disk_identity, require
from kg_guest_cache import cache_counts
from kg_mbx_trial import deltas
from kg_ram_trial import FC, FC_SHA
from kg_ram_vm import VM
from kg_shared_runner import private_dir, work_lock
from kg_shared_suite import validate

MIB = 1 << 20
LIVE_MB = 3584
SOURCE_MB = 32
PHASES = ("build", "quiesce", "resume", "test")


def scratch_peak(original, reduced):
    # Sequential shrink: never two full-sized writable disks. Immutable retained
    # files already exist in baseline; neither root nor binaries are recopied.
    require(0 < reduced <= original, "invalid shrink geometry")
    peak = (original + reduced + 2 * SOURCE_MB + 256) * MIB
    require(peak <= w.LIMIT, "parallel scratch exceeds existing limit")
    return peak


def shrink(path, size_mb, *, tool_path="/usr/bin:/usr/sbin:/sbin"):
    """Offline, on a private writable clone only. Verify geometry before truncating."""
    st = path.lstat()
    require(
        st.st_mode == 0o100600
        and st.st_nlink == 1
        and st.st_uid == os.getuid()
        and 0 < size_mb * MIB < st.st_size,
        "unsafe shrink input",
    )

    def tool(*args):
        return subprocess.run(
            args,
            env={"PATH": tool_path, "LC_ALL": "C"},
            stdin=subprocess.DEVNULL,
            capture_output=True,
            text=True,
            timeout=150,
            check=True,
        ).stdout

    tool("e2fsck", "-fp", path)
    tool("resize2fs", path, f"{size_mb}M")
    header = tool("dumpe2fs", "-h", path)

    def number(field):
        (value,) = re.findall(rf"^{field}:\s*([0-9]+)$", header, re.M)
        return int(value)

    require(
        number("Block count") * number("Block size") == size_mb * MIB
        and path.stat().st_size >= size_mb * MIB,
        "resize geometry mismatch",
    )
    os.truncate(path, size_mb * MIB)
    tool("e2fsck", "-fn", path)


def exact(project, revision):
    identity = shared.verify_root(shared.binding(shared.inputs(project)))
    return retained(shared.STORE, identity, revision)


def retained(store, identity, revision):
    disk, mode = shared.select(store, identity, revision)
    require(mode == "binary" and disk is not None, "exact retained binary required")
    return identity, disk, disk_identity(disk)


def executable_identity(st):
    return st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns


def pinned_binary(path, expected):
    with path.open("rb") as stream:
        identity = executable_identity(os.fstat(stream.fileno()))
        require(
            hmac.compare_digest(
                hashlib.file_digest(stream, "sha256").hexdigest(), expected
            )
            and executable_identity(os.fstat(stream.fileno())) == identity,
            "Firecracker digest or file identity changed",
        )
    return identity


@contextmanager
def cancellation():
    # Never throw asynchronously between Popen and cleanup registration (or
    # during kill/reap). VM monitors also call check while serial is idle.
    pending = None

    def mark(signum, frame):
        nonlocal pending
        if pending is None:
            pending = signum

    def check():
        if pending is not None:
            raise SystemExit(128 + pending)

    with ExitStack() as stack:
        for sig in (signal.SIGINT, signal.SIGTERM, signal.SIGHUP):
            previous = signal.signal(sig, mark)
            stack.callback(signal.signal, sig, previous)
        yield check
        check()


def overlap(vms, identity):
    rows = []
    for vm in vms:
        p = vm.proc
        root = Path("/proc") / str(p.pid)
        require(
            p.poll() is None
            and executable_identity((root / "exe").stat()) == identity
            and (root / "cwd").samefile(vm.folder),
            "unverified live Firecracker cwd",
        )
        rows.append(dict(pid=p.pid, cwd=str(vm.folder)))
    require(
        len(rows) == len({r["pid"] for r in rows}) == len({r["cwd"] for r in rows}) == 2
        and all(vm.proc.poll() is None for vm in vms),
        "no distinct live VMM pair",
    )
    return rows


def guest_report(raw, revision, confirmed):
    states = re.findall(
        r"^KG_STATE phase=(\w+) boot=([a-f0-9-]{36}) previous=(\w+)$", raw, re.M
    )
    require(
        tuple(confirmed) == (*PHASES, "stop")
        and len({b for _, b, _ in states}) == 1
        and [(p, prev) for p, _, prev in states]
        == list(zip(PHASES, ("none", *PHASES[:-1]))),
        "invalid guest phase chain",
    )
    log = "\n".join(
        ["KG_SERIAL " + line for line in raw.splitlines()]
        + [f"KG_DONE {p} 0" for p in confirmed]
    )
    report = w.evidence(log, False, full=True, precompiled=True)
    validate(log, report)
    counts = cache_counts(log, False, baseline=True)
    return dict(
        **report,
        **deltas(counts[0], counts[-1]),
        boot=states[0][1],
        mode="binary",
        sha=revision,
    )


def run(left_sha, right_sha):
    """Run on the operator process main thread; restore signal handlers on exit."""
    with cancellation() as check:
        return _run(left_sha, right_sha, check)


def _run(left_sha, right_sha, check):
    revisions = (left_sha, right_sha)
    require(
        all(re.fullmatch("[0-9a-f]{40}", s) for s in revisions),
        "expected two full SHAs",
    )
    w.check_mount(
        socket.gethostname(),
        os.getuid(),
        w.command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", w.HOME),
    )
    peak = scratch_peak(w.WORK_MB, LIVE_MB)
    with work_lock():
        baseline = shared.usage()

        def guard():
            check()
            w.admit(shared.usage(), peak, baseline)

        guard()
        private_dir(w.CACHE)
        private_dir(shared.STORE)
        with tempfile.TemporaryDirectory(dir=shared.STORE) as tmp:
            jobs = [Path(tmp) / str(i) for i in range(2)]
            proofs = []
            for job, rev in zip(jobs, revisions):
                job.mkdir(mode=0o700)
                w.checkout(rev, job / "src")
                proofs.append(exact(job / "src", rev))
            for job, (_, disk, _) in zip(jobs, proofs):
                guard()
                source, live = job / "source.ext4", job / "live.ext4"
                w.image(job / "src", source, SOURCE_MB)
                w.clone(disk, live)
                shrink(live, LIVE_MB)
                cfg = w.guest_config(job, shared.ROOT, live, source, "/kg-init")
                data = json.loads(cfg.read_text())
                require(not data.get("network-interfaces"), "unexpected network")
                data["machine-config"] = w.machine_config()
                data["drives"][1].update(cache_type="Writeback", io_engine="Sync")
                cfg.write_text(json.dumps(data))

            def verify():
                require(
                    [exact(job / "src", rev) for job, rev in zip(jobs, revisions)]
                    == proofs,
                    "retained proof drift",
                )
                guard()

            verify()
            (available,) = re.findall(
                r"^MemAvailable:\s+(\d+) kB$", Path("/proc/meminfo").read_text(), re.M
            )
            require(
                int(available)
                >= (2 * w.machine_config()["mem_size_mib"] + 1024) * 1024,
                "insufficient host RAM",
            )
            identity = pinned_binary(FC, FC_SHA)
            with ExitStack() as stack:
                vms = [stack.enter_context(VM(job, guard)) for job in jobs]
                for vm in vms:
                    vm.until("KG_READY", 45)
                witness = overlap(vms, identity)
                start = time.monotonic_ns()
                confirmed = [[], []]
                for phase in PHASES:
                    nonces = [secrets.token_hex(16) for _ in vms]
                    for vm, nonce in zip(vms, nonces):
                        vm.send(f"{phase} {nonce}")
                    for vm, nonce, phases in zip(vms, nonces, confirmed):
                        vm.until(f"__FCCTL_DONE_{nonce}:0", 180)
                        phases.append(phase)
                require(overlap(vms, identity) == witness, "lost VMM overlap")
                overlap_us = (time.monotonic_ns() - start) // 1000
                for vm in vms:
                    vm.send("stop")
                reports = []
                for vm, rev, phases in zip(vms, revisions, confirmed):
                    raw = vm.until("KG_STOPPED", 30)
                    vm.finish()
                    phases.append("stop")
                    reports.append(guest_report(raw, rev, phases))
            require(reports[0]["boot"] != reports[1]["boot"], "duplicate boot identity")
            if left_sha == right_sha:
                require(
                    reports[0]["cases"] == reports[1]["cases"],
                    "same-revision suite mismatch",
                )
            for job in jobs:
                check_disk(job / "live.ext4")
            verify()
        guard()
        require(not Path(tmp).exists(), "parallel scratch left")
    return dict(
        fc_sha256=FC_SHA,
        jobs=reports,
        overlap=witness,
        overlap_us=overlap_us,
        scratch_peak_bytes=peak,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("revision", nargs=2)
    args = parser.parse_args()
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(HOME=str(w.HOME), PATH="/usr/bin", LC_ALL="C")

    print(json.dumps(run(*args.revision), sort_keys=True))
