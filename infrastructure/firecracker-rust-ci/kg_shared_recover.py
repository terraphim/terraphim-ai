"""Verify a same-driver, same-task KG test recovery. Caller owns the JSON lock.

Only the Rust driver sees the nonce-qualified test outcome and captures the
checkpoint. Never infer a retry from its exit status or truncated serial.log.
"""

import json
import os
from pathlib import Path
import re
import socket
import sys
import tempfile

import kg_workspace as w
from kg_baked import debug
from kg_base import check_disk, disk_identity, require

_RESTORE = "KG_RESTORE test transport_loss"
_BOOT = r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}"
_TEST = "            cargo test --workspace --no-fail-fast\n"
# PID 1 runs this phase in a subshell. The initial test follows remount, but
# the driver's test-only restore boots a new PID 1 with previous=none. Never
# induce loss after invoking Cargo, even when the assertion would fail.
_INTERRUPT = """            case $previous in
                resume)
                    printf 'b\\n' > /proc/sysrq-trigger
                    return 125 ;;
                none) echo KG_R15_RESTORED ;;
                *) return 125 ;;
            esac
"""


def _interrupt_script(script):
    require(
        script.count(_TEST) == 1
        and "            [[ $(</work/marker) == compiled ]]\n" + _TEST in script
        and "KG_R15_RESTORED" not in script,
        "unexpected shared test script",
    )
    return script.replace(_TEST, _INTERRUPT + _TEST)


def _diagnostic_root(folder, root):
    # Never edit the published root, the source, or either work disk.
    disk = folder / "interrupt.ext4"
    w.clone(root, disk)
    debug(folder, disk, "dump /kg-workspace original")
    script = _interrupt_script((folder / "original").read_text())
    (folder / "interrupt.sh").write_text(script)
    debug(folder, disk, "rm /kg-workspace", True)
    debug(folder, disk, "write interrupt.sh /kg-workspace", True)
    debug(folder, disk, "dump /kg-workspace readback")
    require(
        (folder / "readback").read_bytes() == script.encode(), "interrupt hook drift"
    )
    check_disk(disk)
    disk.chmod(0o400)
    return disk


def verify(log, *, interrupt=False):
    """Require the exact host/guest transition sequence, not just a restore count."""
    records = []
    boots = []
    for line in log.splitlines():
        if line.startswith("KG_SERIAL KG_STATE"):
            match = re.fullmatch(
                rf"KG_SERIAL KG_STATE phase=(\w+) boot=({_BOOT}) previous=(\w+)", line
            )
            require(match, "invalid guest state")
            boots.append(match[2])
            records.append((match[1], match[3]))
        elif line.startswith(("KG_DONE", "KG_RESTORE", "KG_SERIAL KG_R15")):
            records.append(line)
    restored = _RESTORE in records
    require(not interrupt or restored, "interruption did not restore")
    expected = [
        ("build", "none"),
        "KG_DONE build 0",
        ("quiesce", "build"),
        "KG_DONE quiesce 0",
        ("resume", "quiesce"),
        "KG_DONE resume 0",
    ]
    if restored:
        expected.append(_RESTORE)
    expected.append(("test", "none" if restored else "resume"))
    if interrupt:
        expected.append("KG_SERIAL KG_R15_RESTORED")
    expected.extend(["KG_DONE test 0", "KG_DONE stop 0"])
    require(records == expected, "invalid KG recovery sequence")
    require(
        len(set(boots[:3])) == 1 and (boots[3] != boots[0]) == restored,
        "guest boot mismatch",
    )
    return restored


def serial_run(
    cwd, root, source, warm, guard, diagnostics, *, interrupt=False, **options
):
    """Drop-in for the shared job's serial call, returning the unmodified transcript.

    Keep the caller's evidence(), shared suite and cache checks. interrupt=True
    is an offline diagnostic only; discard its scratch and never publish it.
    """
    require(
        not warm and options.get("metrics") is True and options.get("profile_sha"),
        "expected pinned shared driver",
    )
    saved = cwd / "checkpoint.ext4"
    require(not os.path.lexists(saved), "stale task checkpoint")
    before = disk_identity(root)
    guard()
    with tempfile.TemporaryDirectory(dir=cwd) as tmp:
        boot = _diagnostic_root(Path(tmp), root) if interrupt else root
        guard()
        # Native test_step owns loss classification, stopped restore, and the
        # only retry. In particular GuestFailure, timeout and EOF escape here.
        log = w.serial_run(cwd, boot, source, False, guard, diagnostics, **options)
        verify(log, interrupt=interrupt)
        require(disk_identity(saved)[2] == w.WORK_MB << 20, "invalid task checkpoint")
        require(disk_identity(root) == before, "shared root changed")
    guard()
    return log


def trial(revision):
    """Operator-only forced loss, exact binary cache hit, no Gitea or publication."""
    from kg_compare import usage
    from kg_guest_cache import cache_counts
    from kg_mbx_trial import deltas
    from kg_ram_trial import inputs
    from kg_shared_cache import select
    from kg_shared_job import PROFILE, ROOT, STORE, binding, verify_root
    from kg_shared_runner import private_dir, work_lock
    from kg_shared_suite import validate

    require(re.fullmatch(r"[0-9a-f]{40}", revision), "expected full SHA")
    w.check_mount(
        socket.gethostname(),
        os.getuid(),
        w.command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", w.HOME),
    )
    with work_lock():
        private_dir(w.CACHE)
        private_dir(STORE)
        baseline = usage()

        def guard():
            w.admit(usage(), w.LIMIT, baseline)

        guard()
        with tempfile.TemporaryDirectory(dir=STORE) as temp:
            work = Path(temp)
            project = work / "src"
            w.checkout(revision, project)
            proof = inputs(project)
            key = binding(proof)
            identity = verify_root(key)
            prior, mode = select(STORE, identity, revision)
            require(
                mode == "binary" and prior is not None,
                "exact binary checkpoint required",
            )
            before = disk_identity(prior)

            def unchanged():
                guard()
                require(
                    inputs(project) == proof
                    and verify_root(key) == identity
                    and select(STORE, identity, revision) == (prior, mode)
                    and disk_identity(prior) == before,
                    "shared input drift",
                )

            source = work / "source.ext4"
            w.image(project, source, 32)
            w.clone(prior, work / "live.ext4")
            unchanged()
            log = serial_run(
                work,
                ROOT,
                source,
                False,
                guard,
                work,
                timeout=300,
                profile_sha=PROFILE,
                metrics=True,
                interrupt=True,
            )
            report = w.evidence(log, False, full=True, precompiled=True)
            require(report["restores"] == 1, "missing test recovery")
            validate(log, report)
            counts = cache_counts(log, False, baseline=True)
            delta = deltas(counts[0], counts[-1])
            unchanged()
        guard()
        require(not work.exists(), "scratch left")
        return dict(
            sha=revision,
            mode=mode,
            tests=report["tests"],
            case_digest=w.fingerprint(report["cases"]),
            restores=1,
            cleanup=True,
            **delta,
        )


def main():
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(HOME=str(w.HOME), PATH="/usr/bin", LC_ALL="C")
    require(len(sys.argv) == 2, "usage: kg_shared_recover.py REVISION")
    print(json.dumps(trial(sys.argv[1])))


if __name__ == "__main__":
    main()
