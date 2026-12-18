"""Exact-tree ACP pre-test layers. Caller holds the source lock through replay."""

from contextlib import contextmanager
import os
from pathlib import Path
import re
import time
import shutil
import subprocess
import tempfile

import acp_generation as store
import acp_prime
import acp_select
import acp_trial as a
from kg_base import disk_identity, require, sha
from kg_workspace import fingerprint


def proof(key):
    for entry in store._history(a.BASE / "workspaces"):
        if entry["key"] == key:
            return fingerprint(entry)
    raise ValueError("missing published ACP workspace")


def key_for(files, parent):
    # Include paths, executable bits and reviewed workflow blobs. No job or commit
    # IDs: distinct approved commits with identical contents can share the image.
    return fingerprint(
        dict(
            schema="acp-workspace-v1",
            parent=parent,
            prime=sha(acp_prime.SCRIPT),
            selector=sha(acp_select.SCRIPT),
            files={
                name: [executable, digest.hex()]
                for name, (executable, digest) in files.items()
            },
        )
    )


def _prime(tmp, src, source, log, guard):
    tree = tmp / "input"
    shutil.copytree(src, tree / "src", symlinks=True)
    plan = acp_prime.prepare(tree, a.BASE / "src")
    live = tmp / "live.ext4"
    subprocess.run(
        ["/usr/bin/cp", "--reflink=always", source, live], check=True, timeout=15
    )
    live.chmod(0o600)
    guard()
    _, text = a.launch(tmp, "prepare", log, timeout=120, guard=guard)
    report = acp_prime.check(text, plan)
    require(
        report["dependency_builds"] == 0 and 1 <= report["workspace_builds"] <= 8,
        "invalid ACP prime",
    )
    live.chmod(0o400)
    return live, report["workspace_builds"]


@contextmanager
def seal(live, identity, guard, *, timeout=90):
    """Hash the pre-test disk while its disposable clone runs. Fail closed."""

    def verify(fd):
        info = os.fstat(fd)
        require(
            (info.st_dev, info.st_ino, info.st_size, info.st_ctime_ns) == identity
            and disk_identity(live) == identity,
            "ACP seal identity changed",
        )

    with os.fdopen(
        os.open(live, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK), "rb"
    ) as stream:
        verify(stream.fileno())
        require(0 < timeout <= 90, "invalid workspace hash timeout")
        deadline = time.monotonic() + timeout
        with subprocess.Popen(
            ["/usr/bin/sha256sum"],
            stdin=stream,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            env={"LC_ALL": "C"},
        ) as proc:

            def check():
                guard()
                status = proc.poll()
                require(status in (None, 0), "workspace hash failed")
                require(
                    status is not None or time.monotonic() < deadline,
                    "workspace hash deadline",
                )

            receipt = {}
            try:
                yield check, receipt
                check()
                while proc.poll() is None:
                    try:
                        proc.wait(timeout=0.25)
                    except subprocess.TimeoutExpired:
                        check()
                check()
                row = proc.stdout.read(69)
                require(
                    re.fullmatch(rb"[0-9a-f]{64}  -\n", row), "invalid workspace hash"
                )
                verify(stream.fileno())
                receipt["sha256"] = row[:64].decode("ascii")
            finally:
                if proc.poll() is None:
                    proc.kill()
                proc.wait()


@contextmanager
def ensure(src: Path, source: Path, parent, log, guard):
    """Expose only a sealed disk to the caller, never the post-test writable clone."""
    guard()
    require(list(disk_identity(source)) == parent["identity"], "ACP checkpoint changed")
    files = acp_select._files(src)
    key = key_for(files, parent)
    root = a.BASE / "workspaces"
    root.mkdir(mode=0o700, exist_ok=True)
    cached = store._reuse(root, key)
    if cached is not None:
        before = proof(key)
        yield cached, key, 0, guard
        guard()
        require(proof(key) == before, "ACP workspace changed during replay")
        return
    history = store._history(root)
    with tempfile.TemporaryDirectory(dir=root) as folder:
        tmp = Path(folder)
        live, builds = _prime(tmp, src, source, log, guard)
        identity = disk_identity(live)
        require(
            identity[2] == store.SIZE and acp_select._files(tmp / "input/src") == files,
            "ACP prime input changed",
        )
        guard()
        # Test only a reflink. A failure exits without touching the prior index.
        with seal(live, identity, guard) as (check, receipt):
            yield live, key, builds, check
        guard()
        require(
            disk_identity(live) == identity
            and list(disk_identity(source)) == parent["identity"]
            and key_for(files, parent) == key,
            "ACP workspace changed during qualification",
        )
        store._publish(root, history, key, live, receipt["sha256"])
