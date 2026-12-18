"""Offline push 57561: build a pre-test disk, replay three independent reflinks.

Never published, persisted or selected by provider jobs. Each leg still runs
fmt, Clippy, build, test --no-run and the complete test suite including docs.
"""

import argparse
import json
import os
import re
import socket
import subprocess
import tempfile
import time
from pathlib import Path
from kg_full_verify import ROOT_KEY, DEPS_KEY
import kg_workspace as w
from kg_base import require, check_disk, disk_identity, sha
from kg_full import SHA
from kg_suite import suite
from checkpoint_preflight import status_lock, check_mount, command


def debug(cwd, disk, cmd, write=False):
    return subprocess.run(
        ["/usr/bin/debugfs", *(["-w"] if write else []), "-R", cmd, disk],
        cwd=cwd,
        check=True,
        capture_output=True,
        timeout=10,
        text=True,
    ).stdout


def inventory(cwd, disk):
    base = "/project/target/debug/build"
    dirs = re.findall(
        r"^/\d+/04\d+/\d+/\d+/([a-zA-Z0-9_-]+)//$",
        debug(cwd, disk, "ls -p " + base),
        re.M,
    )

    def batch(paths):
        cmds = "".join("ls -p " + path + "\n" for path in paths)
        return subprocess.run(
            ["/usr/bin/debugfs", "-f", "-", disk],
            input=cmds,
            check=True,
            capture_output=True,
            text=True,
            timeout=15,
        ).stdout

    parent = None
    paths = []
    for line in batch([base + "/" + d for d in dirs]).splitlines():
        if line.startswith("debugfs: ls -p "):
            parent = line.split()[-1]
        m = re.fullmatch(r"/\d+/04\d+/\d+/\d+/([a-f0-9]{16})//", line)
        if m:
            require(parent is not None, "missing artifact parent")
            paths.append(parent + "/" + m[1] + "/out")
    listing = batch(paths)
    names = [r.split("/")[5] for r in listing.splitlines() if r.startswith("/")]
    counts = {
        ext: sum(n.endswith(ext) for n in names) for ext in (".rlib", ".rmeta", ".so")
    }
    counts["vendor_entries"] = (
        sum(r.startswith("/") for r in debug(cwd, disk, "ls -p /vendor").splitlines())
        - 2
    )
    require(
        counts[".rlib"] and counts[".rmeta"] and counts["vendor_entries"] > 0,
        "missing dependency artifacts",
    )
    return counts


def run(cwd, root, source, warm, guard, diagnostics, *, report, revision, mode, **kw):
    require(
        revision == SHA == "704564dcc55a27fc0bd717aae8c4d35fcd69173e"
        and not warm
        and report["dependency_key"] == DEPS_KEY
        and report["root_key"] == ROOT_KEY,
        "pin drift",
    )
    from kg_guest_cache import install, drive_metrics, cache_counts

    require(mode in ("binary", "metrics", "mbx"), "unknown trial mode")
    metrics = mode != "binary"
    mbx = mode == "mbx"
    report["mode"] = mode
    guard()
    trial = cwd / "template.ext4"
    w.clone(root, trial)
    debug(cwd, trial, "dump /kg-workspace before.sh")
    script = (w.HERE / "kg-full.sh").read_text()
    require((cwd / "before.sh").read_text() == script, "root drift")
    copy = "cp -R /source/. /work/project/"
    marker = "echo compiled > /work/marker"
    require(script.count(copy) == script.count(marker) == 1, "script drift")
    script = script.replace(
        copy, "if [[ ! -f /work/marker ]]; then " + copy + "; fi"
    ).replace(marker, "cargo test --workspace --no-run\n            " + marker)
    if mbx:
        script = install(cwd, trial, script, debug)
    (cwd / "trial.sh").write_text(script)
    debug(cwd, trial, "rm /kg-workspace", True)
    debug(cwd, trial, "write trial.sh /kg-workspace", True)
    debug(cwd, trial, "dump /kg-workspace after.sh")
    require((cwd / "after.sh").read_text() == script, "trial mismatch")
    check_disk(trial)
    trial.chmod(0o400)
    report["artifacts"] = inventory(cwd, cwd / "live.ext4")
    report["script"] = sha(cwd / "trial.sh")
    report["legs"] = []
    saved = cwd / "checkpoint.ext4"
    boots = set()
    identity = None
    # The seed is captured after --no-run and before any tests. Never clone
    # the post-test live disk, or accept a layer supplied by a previous job.
    arms = (
        ("seed", "cache", "combined", "cache")
        if mbx
        else ("seed", "binary", "binary", "binary")
    )
    for i, arm in enumerate(arms):
        guard()
        start = time.monotonic()
        with tempfile.TemporaryDirectory(dir=cwd) as tmp:
            folder = Path(tmp) if i else cwd
            if i:
                require(disk_identity(saved) == identity, "snapshot drift")
                if arm == "cache":
                    w.clone(
                        w.CACHE / f"deps-{DEPS_KEY}/disk.ext4", folder / "live.ext4"
                    )
                else:
                    w.clone(saved, folder / "live.ext4")
            log = w.serial_run(
                folder,
                trial,
                source,
                False,
                guard,
                diagnostics,
                metrics=metrics,
                cache_source=saved if arm == "cache" else None,
                **kw,
            )
            elapsed = time.monotonic() - start
            if not i:
                seed = log
                identity = disk_identity(saved)
                reference = w.evidence(log, False, full=True)
                require(
                    not reference["restores"] and reference["tests"] == 16,
                    "invalid seed",
                )
                executables = re.findall(
                    r"Executable .*?\((?:[^()]+/)?([\w-]+-[a-f0-9]+)\)", log
                )
                require(
                    len(executables) == len(set(executables)) == 5,
                    "test binary inventory: " + str(executables),
                )
                report["harnesses"] = executables
            else:
                if arm == "cache":
                    w.evidence(log, False, full=True)
                else:
                    require(
                        not re.search(r"\b(?:Compiling|Checking) ", log),
                        "unexpected recompilation",
                    )
                require(
                    re.findall(r"^KG_DONE (\w+) (\d+)$", log, re.M)
                    == [(x, "0") for x in reference["phases"]]
                    and "KG_RESTORE" not in log,
                    "phase mismatch",
                )
                require(
                    re.findall(r"^KG_SERIAL KG_CHECK_OK (\d+)$", log, re.M)
                    == list("0123"),
                    "missing check",
                )
                require(
                    suite(log)["cases"] == reference["cases"]
                    and disk_identity(saved) == identity,
                    "case or snapshot drift",
                )
            require(
                sorted(
                    re.findall(r"Running .*?\((?:[^()]+/)?([\w-]+-[a-f0-9]+)\)", log)
                )
                == sorted(executables),
                "test binary drift",
            )
            ids = set(re.findall(r"KG_STATE phase=\w+ boot=([a-f0-9-]{36})", log))
            require(len(ids) == 1 and not boots.intersection(ids), "boot drift")
            boots.update(ids)
            records = w.profile_records(log)
            require("driver_read_bytes" in records, "missing R8 counters")
            records["arm"] = arm
            if metrics:
                records["block"] = drive_metrics(folder, log, arm == "cache")
            if mbx:
                records["mbx"] = cache_counts(log, arm == "cache")
            report["legs"].append(
                dict(seconds=elapsed, tests=suite(log)["tests"], **records)
            )
    return seed


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--profile-sha256", required=True)
    parser.add_argument(
        "--mode", choices=("binary", "metrics", "mbx"), default="binary"
    )
    args = parser.parse_args()
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(
        HOME=str(w.HOME),
        PATH=f"{w.HOME}/.local/bin:{w.HOME}/.cargo/bin:/usr/bin",
        LC_ALL="C",
    )
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", w.HOME),
    )
    lock = w.HOME / ".terraphim-checkpoint-probe.json"
    require(lock.is_file(), "missing status lock")
    report = {}
    with status_lock(lock):
        w.execute(
            SHA,
            False,
            report,
            full=True,
            profile_sha=args.profile_sha256,
            binary_trial=True,
            trial_mode=args.mode,
        )
        require(report["cleanup"] and report["status"] == "passed", "cleanup")
    print(json.dumps(dict(sha=SHA, lock=w.LOCK, result=report)))


if __name__ == "__main__":
    main()
