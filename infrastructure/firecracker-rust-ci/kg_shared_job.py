"""KG-only shared artifacts: stage once, execute under the existing JSON lock."""

import json
import os
from pathlib import Path
import re
import socket
import sys
import tempfile

import kg_workspace as w
from kg_base import require, check_disk, disk_identity, sha
from kg_baked import debug
from kg_binary_trial import pretest_script
from kg_compare import usage
from kg_full import PINS, guest_steps
from kg_full_verify import ROOT_KEY, DEPS_KEY
from kg_guest_cache import install, cache_counts
from kg_mbx_trial import deltas
from kg_ram_trial import inputs, CASES
from kg_shared_cache import select, publish

PROFILE = "50ddc573746ec7cdef6437d1b868b0440792ff9693dbe074e725c6759ec8a1ba"
STORE = w.CACHE / "shared-v1"
ROOT = STORE / "root.ext4"
META = STORE / "root.json"


def binding(proof):
    recipe = [
        sha(w.HERE / name)
        for name in (
            "kg_shared_job.py",
            "kg_binary_trial.py",
            "kg_guest_cache.py",
            "kg-full.sh",
            "kg-session.sh",
        )
    ]
    return w.fingerprint([proof, w.LOCK, PROFILE, w.machine_config(), recipe])


def provision(tmp, key):
    require(not META.exists() and not ROOT.exists(), "already provisioned")
    disk = tmp / "root.ext4"
    w.clone(w.CACHE / f"root-{ROOT_KEY}/disk.ext4", disk)
    debug(tmp, disk, "dump /kg-workspace original")
    script = (tmp / "original").read_text()
    require(script == (w.HERE / "kg-full.sh").read_text(), "root drift")
    script = install(tmp, disk, pretest_script(script), debug)
    anchor = "if [[ ! -f /work/marker ]]; then"
    require(script.count(anchor) == 1, "missing pre-test hook")
    script = script.replace(
        anchor,
        "if [[ -d $HOME/.cache/mbx ]]; then cache_stats; fi\n            " + anchor,
    )
    (tmp / "job.sh").write_text(script)
    debug(tmp, disk, "rm /kg-workspace", True)
    debug(tmp, disk, "write job.sh /kg-workspace", True)
    debug(tmp, disk, "dump /kg-workspace check.sh")
    require((tmp / "check.sh").read_text() == script, "guest script mismatch")
    check_disk(disk)
    disk.chmod(0o400)
    with disk.open("rb") as f:
        os.fsync(f.fileno())
    disk.rename(ROOT)
    with META.open("x") as f:
        json.dump(dict(binding=key, root=disk_identity(ROOT)), f)
        f.flush()
        os.fsync(f.fileno())


def verify_root(key):
    meta, _ = w.private_json(META)
    require(
        meta == dict(binding=key, root=list(disk_identity(ROOT))), "shared root drift"
    )
    return w.fingerprint(meta)


def execute(revision, *, setup=False):
    baseline = usage()

    def guard():
        w.admit(usage(), w.LIMIT, baseline)

    guard()
    if setup:
        STORE.mkdir(mode=0o700, exist_ok=True)
    for directory in (w.CACHE, STORE):
        info = directory.lstat()
        require(
            directory.resolve() == directory
            and info.st_mode == 0o40700
            and info.st_uid == os.getuid(),
            "unsafe store",
        )
    with tempfile.TemporaryDirectory(dir=STORE) as temp:
        tmp = Path(temp)
        project = tmp / "src"
        w.checkout(revision, project)
        proof = inputs(project)
        key = binding(proof)
        if setup:
            provision(tmp, key)
        identity = verify_root(key)
        prior, mode = select(STORE, identity, revision)
        work = tmp / "job"
        work.mkdir(mode=0o700)
        source = work / "source.ext4"
        w.image(project, source, 32)
        cache = None
        if mode == "cache":
            cache = tmp / "checkpoint.ext4"
            w.clone(prior, cache)
            cache.chmod(0o400)
        base = prior if mode == "binary" else w.CACHE / f"deps-{DEPS_KEY}/disk.ext4"
        w.clone(base, work / "live.ext4")
        require(
            select(STORE, identity, revision) == (prior, mode)
            and inputs(project) == proof,
            "pre-boot drift",
        )
        log = w.serial_run(
            work,
            ROOT,
            source,
            False,
            guard,
            STORE,
            timeout=300,
            profile_sha=PROFILE,
            metrics=True,
            cache_source=cache,
        )
        report = w.evidence(log, False, full=True, precompiled=mode == "binary")
        expected = CASES["a"] if revision == PINS["a"][1] else CASES["b"]
        require(w.fingerprint(report["cases"]) == expected, "suite mismatch")
        built = re.findall(r"Executable .*?\((?:[^()]+/)?([\w-]+-[a-f0-9]+)\)", log)
        ran = re.findall(r"Running .*?\((?:[^()]+/)?([\w-]+-[a-f0-9]+)\)", log)
        require(
            len(set(built)) == 5 and sorted(built) == sorted(ran), "harness mismatch"
        )
        counts = cache_counts(log, mode == "cache", baseline=mode != "seed")
        delta = counts[-1] if mode == "seed" else deltas(counts[0], counts[-1])
        guard()
        require(
            inputs(project) == proof
            and verify_root(key) == identity
            and select(STORE, identity, revision) == (prior, mode),
            "post-run drift",
        )
        if mode != "binary":
            publish(STORE, identity, revision, work / "checkpoint.ext4")
        report.update(mode=mode, sha=revision, **delta)
    guard()
    require(not tmp.exists(), "scratch left")
    return report


def perform(revision, rows, steps):
    report = execute(revision)
    guest_steps(rows, steps, 4)
    rows.append(
        "KG shared sha={sha} mode={mode} tests={tests} restores={restores} hits={hits} misses={misses}".format(
            **report
        )
    )
    rows.extend("PASS " + case for case in report["cases"])
    return True


if __name__ == "__main__":
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(HOME=str(w.HOME), PATH="/usr/bin", LC_ALL="C")
    w.check_mount(
        socket.gethostname(),
        os.getuid(),
        w.command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", w.HOME),
    )
    mode, revision = sys.argv[1:]
    require(
        mode in ("provision", "test") and revision in (PINS["a"][1], PINS["b"][1]),
        "operator fixture only",
    )
    lock = w.HOME / ".terraphim-checkpoint-probe.json"
    require(lock.is_file(), "missing lock")
    with w.status_lock(lock):
        print(json.dumps(execute(revision, setup=mode == "provision")))
