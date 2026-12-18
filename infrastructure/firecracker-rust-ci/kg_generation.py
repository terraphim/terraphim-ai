"""Offline operator rebuild. Only the generation pointer, never a live receipt, is replaced."""

import argparse
from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import shutil
import socket
import tempfile

import kg_vendor
import kg_workspace as w
from kg_baked import baked_proof
from kg_base import require
from kg_shared_refresh import refresh_request
from kg_shared_suite import validate_cases

SCHEMA = "kg-generation-v1"


def _private(path):
    info = path.lstat()
    require(
        path.resolve() == path
        and info.st_mode == 0o40700
        and info.st_uid == os.getuid(),
        "unsafe generation directory",
    )


def _compatible(request):
    # An explicit rebuild of identical inputs is also a valid recovery drill.
    allowed = {"Cargo.toml", *(f"crates/{member}/Cargo.toml" for member in w.MEMBERS)}
    require(
        not request["tracked_lock_conflict"] and not request["changed_seed_targets"],
        "lock or target layout changed",
    )
    for change in request["changed_manifests"]:
        require(
            change["path"] in allowed
            and change["baseline_sha256"]
            and change["candidate_sha256"],
            "only edits to existing KG manifests supported",
        )


def _offline(*args):
    raise ValueError(
        "offline refresh requires all locked archives in the local Cargo cache"
    )


@contextmanager
def _isolated(folder):
    # Serialized by the checkpoint lock. Workspace helpers resolve CACHE at call time.
    live, download = w.CACHE, kg_vendor._download
    require(folder != live, "refusing live cache")
    try:
        w.CACHE, kg_vendor._download = folder, _offline
        yield
    finally:
        w.CACHE, kg_vendor._download = live, download


def _capacity(store):
    # Count interrupted attempts too. Only an operator may retire a generation.
    require(
        sum(p.name.startswith("gen-") for p in store.iterdir()) < 2,
        "generation capacity",
    )


def _usage():
    return w.parse_usage(w.command("btrfs", "filesystem", "usage", "-b", "/home"))


@contextmanager
def _budget(start):
    # execute() takes a fresh baseline for each phase. Preserve those checks and
    # apply the initial budget to every sample, including the VM watchdog polls.
    admit = w.admit

    def guard(usage, peak, baseline=None):
        admit(usage, peak, baseline)
        admit(usage, peak, start)
        require(start.free - usage.free <= w.LIMIT, "generation storage limit")

    guard(start, w.LIMIT)
    try:
        w.admit = guard
        yield
    finally:
        w.admit = admit


@contextmanager
def _stage(store):
    folder = Path(tempfile.mkdtemp(prefix="gen-", dir=store))
    try:
        yield folder
    except BaseException:
        shutil.rmtree(folder)
        raise


def _check_reports(warm, audit, run):
    for report, state, hit in (
        (warm, "passed", False),
        (audit, "verified", True),
        (run, "passed", True),
    ):
        require(
            report["status"] == state
            and report["deps_hit"] is hit
            and report["root_hit"] is hit,
            "unexpected generation phase",
        )
        require(
            all(report[k] == warm[k] for k in ("root_key", "dependency_key", "baked")),
            "generation drift between phases",
        )
    require(
        warm["cleanup"] is True and run["cleanup"] is True and run["restores"] == 0,
        "unclean generation replay",
    )
    validate_cases(run["cases"])
    require(run["tests"] == len(run["cases"]), "test count mismatch")


def _sync(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _publish(store, pointer):
    # Keep the old generation available even if a reader already opened its pointer.
    with tempfile.TemporaryDirectory(dir=store) as tmp:
        pending = Path(tmp) / "current.json"
        pending.write_text(json.dumps(pointer, sort_keys=True))
        pending.chmod(0o600)
        _sync(pending)
        pending.replace(store / "current.json")
        _sync(store)


def _verify(folder, pointer):
    _private(folder)
    inputs = pointer["inputs"]
    path = folder / f"verified-{inputs}.json"
    receipt = w.load_receipt(path, inputs)
    require(
        w.fingerprint(receipt) == pointer["receipt_sha256"]
        and receipt["kernel"] == w.kernel_identity()
        and receipt["root"]["key"] == pointer["root_key"]
        and receipt["deps"]["key"] == pointer["dependency_key"],
        "generation receipt drift",
    )
    return baked_proof(folder, receipt)


def current(cache):
    """Return (generation directory, verified pointer), or None before first promotion."""
    _private(cache)
    store = cache / "generations"
    if not os.path.lexists(store):
        return None
    _private(store)
    path = store / "current.json"
    if not os.path.lexists(path):
        return None
    pointer, _ = w.private_json(path)
    checksum = pointer.pop("checksum", None)
    require(
        checksum == w.fingerprint(pointer)
        and pointer.get("schema") == SCHEMA
        and pointer.get("lock") == w.LOCK,
        "invalid generation pointer",
    )
    pointer["checksum"] = checksum
    require(
        re.fullmatch(r"gen-[a-z0-9_]+", pointer["generation"])
        and re.fullmatch("[0-9a-f]{64}", pointer["inputs"]),
        "invalid generation name or input key",
    )
    folder = store / pointer["generation"]
    _verify(folder, pointer)
    return folder, pointer


def _record_run(candidate, pointer, report, rows, steps):
    from kg_full import guest_steps

    require(
        report["status"] == "passed"
        and report["cleanup"] is True
        and report["root_hit"] is True
        and report["deps_hit"] is True
        and report["restores"] == 0
        and report["root_key"] == pointer["root_key"]
        and report["dependency_key"] == pointer["dependency_key"],
        "invalid promoted replay",
    )
    cases = report["cases"]
    validate_cases(cases)
    require(report["tests"] == len(cases), "test count mismatch")
    if candidate == pointer["revision"]:
        require(
            len(cases) == pointer["tests"]
            and w.fingerprint(cases) == pointer["cases_sha256"],
            "promoted suite drift",
        )
    # Full workspace evidence attests all four KG_CHECK_OK markers before returning.
    guest_steps(rows, steps, 4)
    rows.append(
        f"KG shared sha={candidate} mode=generation tests={len(cases)} "
        "restores=0 hits=0 misses=0"
    )
    rows.extend("PASS " + case for case in cases)
    return True


def run_promoted(candidate, rows, steps):
    """Run a compatible revision without provisioning. Caller holds the checkpoint lock."""
    cache = w.CACHE
    selected = current(cache)
    require(selected is not None, "no promoted generation")
    folder, pointer = selected

    def check_inputs(project):
        # Reject even a second, otherwise valid receipt in this generation.
        manifests = {
            str(path.relative_to(project)): w.sha(path)
            for path in project.rglob("Cargo.toml")
        }
        require(
            w.receipt_inputs(project, manifests, True) == pointer["inputs"],
            "candidate inputs do not match promoted receipt",
        )

    report = {}
    with _isolated(folder):
        w.execute(candidate, False, report, full=True, prepare=check_inputs)
    require(
        current(cache) == selected and _verify(folder, pointer) == report["baked"],
        "promoted generation changed during replay",
    )
    return _record_run(candidate, pointer, report, rows, steps)


def _build(folder, baseline, candidate):
    warm, audit, run = {}, {}, {}
    with _isolated(folder):
        w.execute(candidate, True, warm, full=True)
        w.execute(candidate, False, audit, full=True, audit=True)
        w.execute(candidate, False, run, full=True)
    _check_reports(warm, audit, run)
    (path,) = folder.glob("verified-*.json")
    receipt, _ = w.private_json(path)
    pointer = dict(
        schema=SCHEMA,
        generation=folder.name,
        baseline=baseline,
        revision=candidate,
        lock=w.LOCK,
        inputs=receipt["inputs"],
        receipt_sha256=w.fingerprint(receipt),
        root_key=run["root_key"],
        dependency_key=run["dependency_key"],
        tests=run["tests"],
        cases_sha256=w.fingerprint(run["cases"]),
    )
    require(
        path.name == f"verified-{pointer['inputs']}.json"
        and _verify(folder, pointer) == run["baked"],
        "unverified candidate",
    )
    pointer["checksum"] = w.fingerprint(pointer)
    return pointer, run


def rebuild(baseline, candidate, rows=None, steps=None):
    """Rebuild under the checkpoint lock (dedicated process, umask 077).

    Return the pointer. Optional provider lists receive the verified full replay
    only after successful promotion; do not run the candidate a second time.
    """
    require(
        (rows is None and steps is None)
        or (isinstance(rows, list) and isinstance(steps, list) and rows is not steps),
        "provide distinct rows and steps lists together",
    )
    cache = w.CACHE
    previous = current(cache)
    request = refresh_request(w.HERE / "revision", baseline, candidate)
    _compatible(request)
    require(w.sha(w.HERE / "Cargo.lock") == w.LOCK, "operator lock drift")
    store = cache / "generations"
    store.mkdir(mode=0o700, exist_ok=True)
    _private(store)
    _capacity(store)
    with _budget(_usage()), _stage(store) as folder:
        pointer, run = _build(folder, baseline, candidate)
        require(
            current(cache) == previous and w.sha(w.HERE / "Cargo.lock") == w.LOCK,
            "live generation or lock changed",
        )
        # The pointer must not reach disk before the files and directory entries.
        for root, dirs, files in os.walk(folder, topdown=False):
            for name in files:
                _sync(Path(root) / name)
            _sync(root)
        _sync(store)
        w.admit(_usage(), w.LIMIT)
    # Never clean up the candidate after rename: a failed directory fsync is ambiguous.
    _publish(store, pointer)
    if rows is not None:
        require(current(cache) == (folder, pointer), "promotion readback failed")
        _record_run(candidate, pointer, run, rows, steps)
    return pointer


def main():
    """Promote a compatible revision under the runner's exclusive checkpoint lock."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--provider",
        action="store_true",
        help="include the fresh replay rows and steps in the JSON response",
    )
    parser.add_argument("baseline")
    parser.add_argument("candidate")
    args = parser.parse_args()
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(
        HOME=str(w.HOME),
        PATH=f"{w.HOME}/.local/bin:{w.HOME}/.cargo/bin:/usr/bin",
        LC_ALL="C",
        CARGO_NET_OFFLINE="true",
        RUSTUP_AUTO_INSTALL="0",
    )
    w.check_mount(
        socket.gethostname(),
        os.getuid(),
        w.command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", w.HOME),
    )
    lock = w.HOME / ".terraphim-checkpoint-probe.json"
    require(lock.is_file(), "missing checkpoint lock")
    with w.status_lock(lock):
        if args.provider:
            # Reserve stdout for the single JSON response, including when tools
            # launched by the workspace inherit the standard file descriptors.
            with os.fdopen(os.dup(1), "w") as output:
                os.dup2(2, 1)
                try:
                    rows, steps = [], []
                    pointer = rebuild(args.baseline, args.candidate, rows, steps)
                finally:
                    os.dup2(output.fileno(), 1)
                print(
                    json.dumps(
                        dict(pointer=pointer, rows=rows, steps=steps), sort_keys=True
                    ),
                    file=output,
                )
        else:
            print(json.dumps(rebuild(args.baseline, args.candidate), sort_keys=True))


if __name__ == "__main__":
    main()
