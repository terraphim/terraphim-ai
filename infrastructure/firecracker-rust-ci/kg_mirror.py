"""R16: python3 -B -s kg_mirror.py publish|restore root|deps [--retain].

Only restore accepts --retain. Retained disks are quarantined, not runnable cache
entries. The operator must qualify them independently. Never replace a generation.
"""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import signal
import socket
import stat
import subprocess
import sys
import tempfile
import time

import kg_distribution_trial as t
from kg_base import disk_identity, require
from kg_distribution import import_layer, publish_layer
from kg_shared_runner import private_dir, work_lock

STORE = t.w.CACHE / "mirror-v1"
RESTORED = t.w.CACHE / "mirror-restore-v1"
# Reviewed R15 weed.json and weed-range.json. Restore needs neither live layers
# nor their local verification receipts. A changed pin needs operator review.
DIGEST = {
    "root": "2d7dbe205d090dbd76fca3d6e40deabf5d2666d63dc2e65d23e7786c42c06a83",
    "deps": "ea491d8f0135a885cc33c9351b5bee870b9e7e17283999546adf23999d9beb4e",
}


def selection(args):
    require(
        len(args) == 2 and args[0] in ("publish", "restore") and args[1] in DIGEST,
        "expected publish|restore root|deps [--retain]",
    )
    return tuple(args)


def layer(kind):
    return t._layer(dict(kind=kind, sha256=DIGEST[kind]))


def approval(item):
    return dict(
        schema="kg-mirror-v1",
        kind=item.kind,
        key=item.key,
        sha256=item.sha256,
        size_mib=item.size >> 20,
        weed_sha256=t.WEED_SHA,
    )


def allowance(used, needed=0):
    remaining = t.w.LIMIT - t.RESERVE - used
    require(
        remaining > 0 and remaining >= needed, "mirror exceeds 8 GiB storage budget"
    )
    return remaining


def _allocated():
    return t._scratch_usage(STORE) + t._scratch_usage(RESTORED)


def _sync(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _record(path, doc):
    with path.open("x") as output:
        os.fchmod(output.fileno(), 0o600)
        json.dump(doc, output, sort_keys=True)
        output.flush()
        os.fsync(output.fileno())
    _sync(path.parent)


def validate_store(store):
    private_dir(store)
    data = store / "weed-data"
    private_dir(data)
    require(
        t.w.private_json(store / "approval.json")[0] == approval(layer(store.name)),
        "unapproved mirror",
    )
    _validate_data(data)


def _validate_data(data):
    for entry in data.rglob("*"):
        st = entry.lstat()
        require(
            st.st_uid == os.getuid()
            and not st.st_mode & 0o022
            and (
                stat.S_ISDIR(st.st_mode)
                or (stat.S_ISREG(st.st_mode) and st.st_nlink == 1)
            ),
            "unsafe Filer data",
        )


def install(data, store):
    # Write the approval last. Interrupted installs remain unapproved and cannot
    # be reused or overwritten by another command, even if the directory is empty.
    private_dir(data)
    _validate_data(data)
    for entry in data.rglob("*"):
        _sync(entry)
    _sync(data)
    store.mkdir(mode=0o700)
    data.rename(store / "weed-data")
    _record(store / "approval.json", approval(layer(store.name)))
    _sync(store.parent)
    validate_store(store)


def retain(disk, target, item):
    require(disk_identity(disk)[2] == item.size, "incorrect imported length")
    target.mkdir(mode=0o700)
    final = target / "disk.ext4"
    disk.rename(final)
    _record(
        target / "manifest.json",
        dict(approval(item), identity=list(disk_identity(final))),
    )
    _sync(target.parent)


def restore(item, scratch, remaining):
    directory = scratch / f"{item.kind}-{item.key}"
    directory.mkdir(mode=0o700)
    if item.kind == "deps":
        return t._sparse_import(item, directory, remaining)
    require(item.size <= remaining, "insufficient root staging space")
    return import_layer(item, directory)


@contextmanager
def _server(data, fd, item):
    # Unlike the trial's fresh-only server, reopen a persistent Filer and allow
    # enough time for the volume server's ten-second graceful shutdown.
    private_dir(data)
    require(type(fd) is int and fd > 2, "bad weed descriptor")
    args = [
        "weed",
        "-logtostderr",
        "server",
        f"-dir={data}",
        "-ip=127.0.0.1",
        "-ip.bind=127.0.0.1",
        "-filer",
        "-filer.port=18888",
        "-volume.max=8",
        f"-master.volumeSizeLimitMB={768 if item.kind == 'deps' else 512}",
        "-volume.minFreeSpace=128GiB",
    ]
    with subprocess.Popen(
        args,
        executable=f"/proc/self/fd/{fd}",
        cwd=data,
        env=dict(t.ENV, HOME=str(data), TMPDIR=str(data)),
        pass_fds=(fd,),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
    ) as server:
        try:
            yield server
            require(server.poll() is None, "Filer exited unexpectedly")
        finally:
            if server.poll() is None:
                server.terminate()
                try:
                    server.wait(timeout=90)  # Filer can still be draining large reads.
                except subprocess.TimeoutExpired:
                    server.kill()
                    raise


def _child():
    plan = json.load(sys.stdin)
    require(
        os.getuid() == 0
        and plan["uid"] > 0
        and Path("/proc/self/uid_map").read_text().split()
        == ["0", str(plan["uid"]), "1"]
        and os.readlink("/proc/self/ns/net") != plan["host_net"]
        and [name for _, name in socket.if_nameindex()] == ["lo"],
        "private namespace required",
    )
    subprocess.run(["ip", "link", "set", "lo", "up"], check=True, timeout=5)
    action, kind = selection(plan["command"])
    item = layer(kind)
    scratch = Path(plan["scratch"])
    private_dir(scratch)
    require(scratch.parent == STORE, "invalid scratch directory")
    data = (scratch if action == "publish" else STORE / kind) / "weed-data"
    started = time.monotonic()
    with _server(data, plan["fd"], item) as server:
        # Probe a known-absent path on restart, not the published object.
        probe = t.Layer(kind, item.key, "0" * 64, item.size)
        t._ready(server, probe)
        startup = t._ms(started)
        started = time.monotonic()
        if action == "publish":
            proof = t.w.layer_proof(t.w.CACHE, kind, item.key, item.size >> 20)
            require(t._pin(kind, proof) == plan["pin"], "unapproved source")
            publish_layer(item, t.w.CACHE / f"{kind}-{item.key}", proof=proof)
        else:
            disk = restore(item, scratch, allowance(_allocated()))
            require(disk_identity(disk)[2] == item.size, "incomplete restore")
        transfer = t._ms(started)
    print(json.dumps(dict(startup_ms=startup, transfer_ms=transfer)))


def _isolated(plan, fd, baseline):
    args = [
        "/usr/bin/unshare",
        "-Urn",
        "--pid",
        "--fork",
        "--kill-child=KILL",
        sys.executable,
        "-B",
        "-s",
        "-c",
        "from kg_mirror import _child; _child()",
    ]
    deadline = time.monotonic() + 300
    payload = json.dumps(
        dict(plan, fd=fd, uid=os.getuid(), host_net=os.readlink("/proc/self/ns/net"))
    )
    with subprocess.Popen(
        args,
        cwd=t.w.HERE,
        env=t.ENV,
        pass_fds=(fd,),
        start_new_session=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as worker:
        peak = 0
        try:
            while True:
                try:
                    output, _ = worker.communicate(payload, timeout=0.5)
                except subprocess.TimeoutExpired:
                    payload = None
                peak = max(peak, _allocated())
                require(peak < t.w.LIMIT, "mirror exceeded storage budget")
                t.w.admit(t.usage(), t.w.LIMIT, baseline)
                require(time.monotonic() < deadline, "mirror deadline exceeded")
                if worker.returncode is not None:
                    require(worker.returncode == 0, "isolated mirror failed")
                    return dict(json.loads(output), sampled_peak_bytes=peak)
        finally:
            if worker.poll() is None:
                os.killpg(worker.pid, signal.SIGKILL)
                worker.wait()


def run(action, kind, keep=False):
    selection([action, kind])
    require(not keep or action == "restore", "--retain is restore-only")
    item = layer(kind)
    store = STORE / kind
    target = RESTORED / f"{kind}-{item.key}"
    with work_lock():
        t.w.check_mount(
            socket.gethostname(),
            os.getuid(),
            t.w.command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", t.w.CACHE),
        )
        private_dir(t.w.CACHE)
        baseline = t.usage()
        t.w.admit(baseline, t.w.LIMIT)
        for parent, create in ((STORE, action == "publish"), (RESTORED, keep)):
            if create:
                parent.mkdir(mode=0o700, exist_ok=True)
            if create or os.path.lexists(parent):
                private_dir(parent)
                require(
                    parent.stat().st_dev == t.w.CACHE.stat().st_dev,
                    "different filesystem",
                )
        if action == "publish":
            require(not os.path.lexists(store), "mirror already present")
            allowance(_allocated(), item.size)
        else:
            validate_store(store)
            require(
                not keep or not os.path.lexists(target), "retained destination exists"
            )
            allowance(_allocated(), item.size if kind == "root" else 0)
        with t._binary() as fd, tempfile.TemporaryDirectory(dir=STORE) as name:
            scratch = Path(name)
            plan = dict(command=[action, kind], scratch=name)
            if action == "publish":
                path, receipt = t._receipt(scratch)
                plan["pin"] = t._pin(kind, receipt[kind])
                require(t._layer(plan["pin"]) == item, "receipt differs from R15 pin")
                (scratch / "weed-data").mkdir(mode=0o700)
            report = _isolated(plan, fd, baseline)
            if action == "publish":
                require(
                    t.w.load_receipt(path, receipt["inputs"]) == receipt
                    and t.w.kernel_identity() == receipt["kernel"],
                    "source changed",
                )
                install(scratch / "weed-data", store)
            elif keep:
                retain(scratch / target.name / "disk.ext4", target, item)
        require(not os.path.lexists(scratch), "scratch cleanup failed")
        t.w.admit(t.usage(), t.w.LIMIT, baseline)
        return dict(
            report,
            status="published" if action == "publish" else "verified",
            action=action,
            kind=kind,
            retained=keep,
            cleanup=True,
            size_bytes=item.size,
            sha256=item.sha256,
            layer_key=item.key,
            weed_sha256=t.WEED_SHA,
            persistent_bytes=_allocated(),
        )


if __name__ == "__main__":
    for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(sig, t._interrupt)
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(t.ENV)
    try:
        require(os.getuid() != 0, "run as normal user")
        keep = sys.argv[-1] == "--retain"
        command = selection(sys.argv[1:-1] if keep else sys.argv[1:])
        print(json.dumps(run(*command, keep=keep), sort_keys=True))
    except Exception as exc:
        print(json.dumps(dict(status="failed", error=str(exc))))
        sys.exit(1)
