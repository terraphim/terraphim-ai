"""Ephemeral R15 roundtrip. Run python3 -B -s kg_distribution_trial.py [root|deps]
as the normal host user, never under sudo or an outer unshare.
"""

from contextlib import closing, contextmanager
import hashlib
import hmac
from http.client import HTTPConnection, HTTPException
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

import kg_workspace as w
from kg_base import disk_identity, require
from kg_compare import usage
from kg_distribution import Layer, import_layer, publish_layer
from kg_full import PINS
from kg_full_verify import ROOT_KEY, DEPS_KEY
from kg_shared_runner import private_dir, work_lock

WEED_SHA = "d257be3e600115ebbe5816212ff891b29550ffd6e823f32d68494455712a1365"
LAYERS = {"root": (ROOT_KEY, w.ROOT_MB), "deps": (DEPS_KEY, w.WORK_MB)}
RESERVE = 256 << 20
ENV = dict(PATH="/usr/bin:/usr/sbin:/bin:/sbin", LC_ALL="C", HOME=str(w.HOME))


def _selection(args):
    require(not args or (len(args) == 1 and args[0] in LAYERS), "expected root or deps")
    return args[0] if args else "root"


def _pin(kind, proof):
    require(proof["key"] == LAYERS[kind][0], "wrong layer key")
    # No receipt or filesystem identities leave the host-side admission process.
    return dict(kind=kind, sha256=proof["sha256"], binding=w.fingerprint(proof))


def _layer(pin):
    kind = pin["kind"]
    key, size = LAYERS[kind]
    return Layer(kind, key, pin["sha256"], size << 20)


def _receipt(folder):
    # Reconstruct the approved full-suite receipt name, never pick a glob match.
    project = folder / "src"
    w.checkout(PINS["b"][1], project)
    manifests = {
        str(p.relative_to(project)): w.sha(p) for p in project.rglob("Cargo.toml")
    }
    inputs = w.receipt_inputs(project, manifests, True)
    path = w.CACHE / f"verified-{inputs}.json"
    receipt = w.load_receipt(path, inputs)
    require(
        receipt["kernel"] == w.kernel_identity()
        and receipt["root"]["key"] == ROOT_KEY
        and receipt["deps"]["key"]
        == DEPS_KEY
        == w.dependency_key(receipt["root"]["sha256"], manifests),
        "unapproved KG receipt",
    )
    return path, receipt


@contextmanager
def _binary():
    # Execute the same open inode that was hashed, not a second path lookup.
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(w.HERE / "weed", flags), "rb") as source:
        info = os.fstat(source.fileno())
        require(
            stat.S_ISREG(info.st_mode)
            and info.st_uid in (0, os.getuid())
            and info.st_mode & 0o111
            and not info.st_mode & 0o6022,
            "unsafe weed executable",
        )
        require(
            hmac.compare_digest(
                hashlib.file_digest(source, "sha256").hexdigest(), WEED_SHA
            ),
            "weed SHA mismatch",
        )
        yield source.fileno()


def _ready(server, layer):
    deadline = time.monotonic() + 45
    while time.monotonic() < deadline:
        require(server.poll() is None, "weed exited during startup")
        try:
            with closing(HTTPConnection("127.0.0.1", 18888, timeout=1)) as client:
                client.request("HEAD", layer.object_path)
                with client.getresponse() as response:
                    if response.status == 404:
                        return
                    require(response.status >= 500, "Filer namespace is not empty")
        except (OSError, HTTPException):
            pass
        time.sleep(0.2)
    raise TimeoutError("weed Filer not ready")


@contextmanager
def _server(folder, fd, kind):
    data = folder / "weed-data"
    data.mkdir(mode=0o700)
    require(type(fd) is int and fd > 2, "bad weed descriptor")
    args = [
        "weed",
        "server",
        f"-dir={data}",
        "-ip=127.0.0.1",
        "-ip.bind=127.0.0.1",
        "-filer",
        "-filer.port=18888",
        "-volume.max=8",
        # Allow for chunk headers and uneven distribution on the 4 GiB upload.
        f"-master.volumeSizeLimitMB={768 if kind == 'deps' else 512}",
        "-volume.minFreeSpace=128GiB",
    ]
    with subprocess.Popen(
        args,
        executable=f"/proc/self/fd/{fd}",
        cwd=data,
        env=dict(ENV, HOME=str(data), TMPDIR=str(data)),
        pass_fds=(fd,),
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
    ) as server:
        try:
            yield server
        finally:
            if server.poll() is None:
                server.terminate()
                try:
                    server.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    server.kill()
                    server.wait()


def _ms(start):
    return round((time.monotonic() - start) * 1000, 3)


class _Sparse:
    """Charge each nonzero extent before writing; holes still count in SHA-256."""

    def __init__(self, output, remaining):
        self.output = output
        self.remaining = remaining

    def write(self, data):
        # Group adjacent extents: at most one seek/write per run, not per 64 KiB.
        block = 64 << 10
        zeros = bytes(block)
        first = 0
        hole = None
        for start in range(0, len(data), block):
            piece = data[start : start + block]
            empty = piece == zeros[: len(piece)]
            if not empty:
                require(
                    self.remaining >= block, "dependency disk exceeds scratch budget"
                )
                self.remaining -= block
            if hole is not None and empty != hole:
                self._emit(data, first, start, hole)
                first = start
            hole = empty
        self._emit(data, first, len(data), hole)

    def _emit(self, data, first, end, hole):
        if hole:
            self.output.seek(end - first, os.SEEK_CUR)
        else:
            self.output.write(memoryview(data)[first:end])


def _download_ranges(layer, output, window=64 << 20):
    # A single 4 GiB GET was canceled mid-stream by the 3.97 Filer. Bound each
    # request, but never accept a range or a partial file as a verified layer.
    digest = hashlib.sha256()
    for start in range(0, layer.size, window):
        end = min(start + window, layer.size)
        span = f"{start}-{end - 1}"
        headers = {"Range": f"bytes={span}", "Accept-Encoding": "identity"}
        with closing(HTTPConnection("127.0.0.1", 18888, timeout=30)) as client:
            client.request("GET", layer.object_path, headers=headers)
            with client.getresponse() as response:
                require(
                    response.status == 206
                    and response.getheader("Content-Range")
                    == f"bytes {span}/{layer.size}"
                    and response.getheader("Content-Length") == str(end - start)
                    and response.getheader("Transfer-Encoding") is None
                    and response.getheader("Content-Encoding") is None,
                    f"unexpected Filer response {response.status} for range {span}",
                )
                offset = start
                while offset < end:
                    block = response.read(min(1 << 20, end - offset))
                    require(block, f"truncated layer at byte {offset} in range {span}")
                    digest.update(block)
                    output.write(block)
                    offset += len(block)
    require(
        hmac.compare_digest(digest.hexdigest(), layer.sha256), "layer SHA-256 mismatch"
    )


def _sparse_import(layer, directory, remaining):
    # Two dense 4 GiB copies leave no room for the Filer.
    private_dir(directory)
    require(layer.kind == "deps" and remaining > 0, "invalid sparse import")
    disk = directory / "disk.ext4"
    with tempfile.NamedTemporaryFile(dir=directory) as output:
        _download_ranges(layer, _Sparse(output, remaining))
        require(output.tell() == layer.size, "incomplete sparse disk")
        output.truncate(layer.size)
        output.flush()
        os.fchmod(output.fileno(), 0o400)
        os.fsync(output.fileno())
        os.link(output.name, disk, follow_symlinks=False)
    return disk


def _child():
    """Internal subprocess entry; no host checks run under the mapped UID."""
    plan = json.load(sys.stdin)
    require(
        os.getuid() == 0
        and plan["uid"] > 0
        and Path("/proc/self/uid_map").read_text().split()
        == ["0", str(plan["uid"]), "1"]
        and os.readlink("/proc/self/ns/net") != plan["host_net"]
        and [name for _, name in socket.if_nameindex()] == ["lo"],
        "private user/network namespace required",
    )
    subprocess.run(["ip", "link", "set", "lo", "up"], check=True, timeout=5)
    folder = Path(plan["folder"])
    private_dir(folder)
    require(folder.parent == w.CACHE, "invalid scratch directory")
    pin = plan["pin"]
    layer = _layer(pin)
    proof = w.layer_proof(w.CACHE, layer.kind, layer.key, layer.size >> 20)
    require(_pin(layer.kind, proof) == pin, "source no longer matches approved receipt")
    source = w.CACHE / f"{layer.kind}-{layer.key}"
    destination = folder / source.name
    destination.mkdir(mode=0o700)
    started = time.monotonic()
    with _server(folder, plan["fd"], layer.kind) as server:
        _ready(server, layer)
        startup = _ms(started)
        started = time.monotonic()
        publish_layer(layer, source, proof=proof)
        upload = _ms(started)
        started = time.monotonic()
        if layer.kind == "deps":
            remaining = w.LIMIT - RESERVE - max(layer.size, _scratch_usage(folder))
            disk = _sparse_import(layer, destination, remaining)
        else:
            disk = import_layer(layer, destination)
        download = _ms(started)
        require(
            disk_identity(disk)[2] == layer.size and server.poll() is None,
            "incomplete trial",
        )
    print(json.dumps(dict(startup_ms=startup, publish_ms=upload, import_ms=download)))


def _scratch_usage(folder):
    # The Filer may rotate temporary files while we traverse its private tree.
    allocated = 0
    for entry in folder.rglob("*"):
        try:
            allocated += entry.lstat().st_blocks * 512
        except FileNotFoundError:
            continue
    return allocated


def _isolated(folder, pin, baseline, fd):
    plan = dict(
        folder=str(folder),
        uid=os.getuid(),
        fd=fd,
        pin=pin,
        host_net=os.readlink("/proc/self/ns/net"),
    )
    # The PID namespace and kill-child also reap the Filer if the worker dies.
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
        "from kg_distribution_trial import _child; _child()",
    ]
    deadline = time.monotonic() + 300
    with subprocess.Popen(
        args,
        cwd=w.HERE,
        env=ENV,
        pass_fds=(fd,),
        start_new_session=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as worker:
        peak = 0
        payload = json.dumps(plan)
        try:
            while True:
                try:
                    output, _ = worker.communicate(payload, timeout=0.5)
                except subprocess.TimeoutExpired:
                    payload = None
                size = _scratch_usage(folder)
                peak = max(peak, size)
                require(peak < w.LIMIT, "trial exceeded scratch budget")
                w.admit(usage(), w.LIMIT, baseline)
                require(time.monotonic() < deadline, "trial deadline exceeded")
                if worker.returncode is not None:
                    require(worker.returncode == 0, "isolated trial failed")
                    return dict(json.loads(output), sampled_peak_bytes=peak)
        finally:
            if worker.poll() is None:
                os.killpg(worker.pid, signal.SIGKILL)
                worker.wait()


def trial(kind="root"):
    """Run only on the admitted pilot host; never install a cache entry."""
    with work_lock():
        w.check_mount(
            socket.gethostname(),
            os.getuid(),
            w.command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", w.CACHE),
        )
        private_dir(w.CACHE)
        baseline = usage()
        w.admit(baseline, w.LIMIT)
        with _binary() as fd, tempfile.TemporaryDirectory(dir=w.CACHE) as name:
            folder = Path(name)
            path, receipt = _receipt(folder)
            pin = _pin(kind, receipt[kind])
            layer = _layer(pin)
            report = _isolated(folder, pin, baseline, fd)
            require(
                w.load_receipt(path, receipt["inputs"]) == receipt
                and w.kernel_identity() == receipt["kernel"],
                "source changed during transfer",
            )
        require(not os.path.lexists(folder), "scratch cleanup failed")
        w.admit(usage(), w.LIMIT, baseline)
        return dict(
            report,
            status="verified",
            cleanup=True,
            root_key=ROOT_KEY,
            kind=kind,
            layer_key=layer.key,
            sha256=layer.sha256,
            size_bytes=layer.size,
            weed_sha256=WEED_SHA,
        )


def _interrupt(signum, frame):
    raise InterruptedError(f"signal {signum}")


if __name__ == "__main__":
    for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(sig, _interrupt)
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(ENV)
    try:
        require(
            os.getuid() != 0,
            "run as normal user",
        )
        print(json.dumps(trial(_selection(sys.argv[1:])), sort_keys=True))
    except Exception as exc:
        print(json.dumps(dict(status="failed", error=str(exc))))
        sys.exit(1)
