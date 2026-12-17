"""One cache-only injected KG lease. Stdout is exclusively the parent's anonymous pipe."""

import json
import os
from pathlib import Path
import secrets
import shutil
import signal
import stat
import subprocess
import sys
import tempfile
import time
import uuid

from kg_base import HERE, HOME, MEMBER, PROJECT, guest_config, main as base_main, require, sha
from kg_native import endpoint
from kg_recovery import clone, prepare_root
from kg_runner import stop_group


EVENTS = ["allocate", "build", "capture", "test", "restore", "test", "release"]


SOURCES = {name: str(MEMBER / "src" / name) for name in ("lib.rs", "manifest.rs", "error.rs")}
FIXTURE = str(MEMBER / "fixtures/manifest-minimal.toml")
INPUTS = {"Cargo.toml", "Cargo.lock", str(MEMBER / "Cargo.toml"), FIXTURE, *SOURCES.values()}


def verified_inputs():
    manifest = HERE / "inputs.json"
    require(manifest.is_file() and not manifest.is_symlink() and manifest.stat().st_size <= 4096,
            "unsafe deployment input manifest")
    pins = json.loads(manifest.read_bytes())
    require(isinstance(pins, dict) and pins.keys() == INPUTS, "wrong deployment input set")
    for name in INPUTS:
        path = PROJECT / name
        require(path.resolve(strict=True) == path and path.is_file() and sha(path) == pins[name],
                "deployment input mismatch")
    return pins


def verify_copy(report, pins):
    require(report["sources"] == {name: pins[key] for name, key in SOURCES.items()}
            and report["fixture_sha256"] == pins[FIXTURE]
            and report["lock_sha256"] == pins["Cargo.lock"], "prepared input mismatch")


class Cancellation:
    """Defer interrupts during spawn and reap, so no owned child escapes cleanup."""

    def __init__(self):
        self.requested = False
        self.deferred = False

    def interrupt(self, _signum, _frame):
        if not self.requested:
            self.requested = True
            if not self.deferred:
                raise InterruptedError("lease cancelled")

    def check(self):
        if self.requested:
            raise InterruptedError("lease cancelled")


def serve(cwd, pipe, cancel):
    lease = str(uuid.uuid4())
    token = secrets.token_urlsafe(32)
    server = None
    deadline = time.monotonic() + 420
    try:
        cancel.deferred = True
        server = subprocess.Popen(
            [HERE / "fcctl-kg"], cwd=cwd,
            env={"PATH": "/usr/bin", "FCCTL_KG_LEASE": lease,
                 "FIRECRACKER_AUTH_TOKEN": token, "KG_INJECT": "1"},
            stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
            start_new_session=True, umask=0o077,
        )
        cancel.deferred = False
        cancel.check()
        url = endpoint(cwd / "endpoint", server)
        print(json.dumps({"url": url, "lease": lease, "token": token}), file=pipe, flush=True)
        pipe.close()  # The parent can read through EOF before starting the job.
        require(server.wait(timeout=max(0, deadline - time.monotonic())) == 0,
                "fcctl-kg did not exit successfully")
        # The only durable evidence is the allowlisted event sequence, never the grant.
        with (cwd / "events").open("rb") as events:
            require(events.read(129).decode("ascii").splitlines() == EVENTS,
                    "unexpected checkpoint lifecycle")
    finally:
        cancel.deferred = True
        try:
            if server is not None:
                stop_group(server)
        finally:
            cancel.deferred = False
    cancel.check()


def run():
    require(len(sys.argv) == 1, "no job arguments accepted")
    fd = sys.stdout.fileno()
    require(stat.S_ISFIFO(os.fstat(fd).st_mode) and
            os.readlink(f"/proc/self/fd/{fd}").startswith("pipe:["),
            "parent must supply an anonymous stdout pipe")
    cancel = Cancellation()
    signal.signal(signal.SIGTERM, cancel.interrupt)
    signal.signal(signal.SIGINT, cancel.interrupt)
    # Redirect fd 1 itself: base_main's final JSON and any tools it launches must
    # not share the grant channel. The duplicate descriptor is non-inheritable.
    with os.fdopen(os.dup(fd), "w", encoding="ascii") as pipe, open(os.devnull, "w") as sink:
        os.dup2(sink.fileno(), fd)
        os.environ.clear()
        os.environ.update(HOME=str(HOME), PATH=f"{HOME}/.cargo/bin:{HOME}/.local/bin:/usr/local/bin:/usr/bin", LC_ALL="C")

        pins = verified_inputs()

        def job(report, tmp, root, seed, source, guard):
            verify_copy(report, pins)
            guard()
            root = prepare_root(tmp, root, HERE / "kg-session.sh")
            with tempfile.TemporaryDirectory(dir=tmp, prefix="lease-") as private:
                cwd = Path(private)
                live = cwd / "live.ext4"
                clone(seed, live)
                fixture = cwd / "fixture"
                shutil.copyfile(tmp / "fixture", fixture)
                require(sha(fixture) == report["fixture_sha256"], "fixture changed")
                cfg = guest_config(cwd, root, live, source, "/kg-step")
                config = json.loads(cfg.read_text())
                config["drives"][1].update(cache_type="Writeback", io_engine="Sync")
                cfg.write_text(json.dumps(config))
                guard()
                serve(cwd, pipe, cancel)
            require(not cwd.exists(), "lease scratch cleanup failed")
            guard()
            report["events"] = EVENTS.copy()

        base_main(job, cache_only=True)  # Holds the persistent status JSON inode lock throughout.


if __name__ == "__main__":
    try:
        run()
    except Exception as exc:
        # Do not serialize exceptions, process environments, or raw service output.
        sys.exit(f"KG lease failed ({type(exc).__name__})")
