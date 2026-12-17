"""Cache-only, single-task Gitea and synthetic GitHub trials with the native runner and fcctl-kg."""

import json
import os
import re
import secrets
import shutil
import subprocess
import tempfile
import time
import uuid
from pathlib import Path

from kg_base import HERE, guest_config, main, require, sha
from kg_recovery import BUILD, TEST, clone, prepare_root
from kg_runner import NativeRunner, run_tasks, stop_group


def endpoint(path, server):
    deadline = time.monotonic() + 10
    while not path.exists():
        require(server.poll() is None, "fcctl-kg exited before readiness")
        if time.monotonic() >= deadline:
            raise TimeoutError("fcctl-kg readiness timeout")
        time.sleep(0.02)
    require(
        path.is_file() and not path.is_symlink() and path.stat().st_size <= 32,
        "unsafe endpoint file",
    )
    url = path.read_text(encoding="ascii")
    match = re.fullmatch(r"http://127\.0\.0\.1:([1-9][0-9]{0,4})", url)
    require(match and int(match[1]) <= 65535, "noncanonical fcctl-kg endpoint")
    require(server.poll() is None, "fcctl-kg exited during startup")
    return url


def evidence(result, events, inject):
    expected = ["allocate", "build", "capture", "test"]
    if inject:
        expected.extend(["restore", "test"])
    expected.append("release")
    require(events == expected, "wrong native checkpoint lifecycle")
    logs = "\n".join(result["logs"])
    failure = "load_fixture_toml ... FAILED (101)"
    success = "11 passed"
    require(
        result["result"] == 1
        and logs.count(success) == 1
        and logs.count(failure) == int(inject)
        and (not inject or logs.index(failure) < logs.index(success)),
        "wrong native runner outcome or missing diagnostics",
    )
    # Publish only matched evidence, never raw runner logs, credentials or lease IDs.
    return dict(
        mode="injected" if inject else "ordinary",
        events=events,
        seconds=round(result["seconds"], 5),
        result=result["result"],
        evidence=([failure] if inject else []) + [success],
    )


def github_trial(cwd, native):
    # No webhook, registration, GitHub API, shell command, checkout or job input.
    start = time.monotonic()
    output = subprocess.run(
        [native.binary],
        cwd=cwd,
        env={
            "PATH": "/usr/bin",
            "FCCTL_URL": native.endpoint,
            "FCCTL_KG_LEASE": native.lease,
            "FIRECRACKER_AUTH_TOKEN": native.token,
            "RUNNER_KG_CHECKPOINTS": "1",
        },
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        timeout=410,
        check=True,
    ).stdout
    reply = json.loads(output)
    require(
        reply["success"] is True and isinstance(reply["logs"], list),
        "dispatch did not succeed",
    )
    return dict(result=1, logs=reply["logs"], seconds=time.monotonic() - start)


def trial(cwd, server_bin, runner_bin, inject, adapter):
    lease = str(uuid.uuid4())
    token = secrets.token_urlsafe(32)
    server = subprocess.Popen(
        [server_bin],
        cwd=cwd,
        env={
            "PATH": "/usr/bin",
            "FCCTL_KG_LEASE": lease,
            "FIRECRACKER_AUTH_TOKEN": token,
            "KG_INJECT": str(int(inject)),
        },
        start_new_session=True,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.DEVNULL,
        umask=0o077,
    )
    try:
        url = endpoint(cwd / "endpoint", server)
        native = NativeRunner(runner_bin, url, lease, token, server)
        if adapter == "github-synthetic":
            result = github_trial(cwd, native)
        else:
            (result,) = run_tasks(cwd, [[BUILD, TEST]], native=native)
        require(server.wait(timeout=5) == 0, "fcctl-kg failed to release")
        events = (cwd / "events").read_text(encoding="ascii").splitlines()
        return dict(adapter=adapter, **evidence(result, events, inject))
    finally:
        stop_group(server)


def benchmark(report, tmp, root, seed, source, guard):
    binaries = Path(os.environ["KG_BIN_DIR"])
    require(binaries.is_absolute(), "KG_BIN_DIR must be absolute")
    server = binaries / "fcctl-kg"
    runner = binaries / "terraphim-gitea-runner"
    dispatch = binaries / "examples/kg_dispatch"
    for binary in (server, runner, dispatch):
        require(binary.is_file() and os.access(binary, os.X_OK), "missing pilot binary")
    init = HERE / "kg-session.sh"
    root = prepare_root(tmp, root, init)
    report.update(
        scope="isolated loopback RunnerService; native single-lease KG checkpoint server",
        runner_sha256=sha(runner),
        dispatch_sha256=sha(dispatch),
        server_sha256=sha(server),
        init_sha256=sha(init),
        trials=[],
    )
    for adapter, binary, inject in [
        ("gitea", runner, False),
        ("gitea", runner, True),
        ("github-synthetic", dispatch, False),
        ("github-synthetic", dispatch, True),
    ]:
        guard()
        with tempfile.TemporaryDirectory(prefix="native-", dir=tmp) as private:
            cwd = Path(private).resolve()
            live = cwd / "live.ext4"
            clone(seed, live)
            shutil.copyfile(tmp / "fixture", cwd / "fixture")
            require(sha(cwd / "fixture") == report["fixture_sha256"], "fixture changed")
            cfg = guest_config(cwd, root, live, source, "/kg-step")
            config = json.loads(cfg.read_text())
            config["drives"][1].update(cache_type="Writeback", io_engine="Sync")
            cfg.write_text(json.dumps(config))
            guard()
            report["trials"].append(trial(cwd, server, binary, inject, adapter))
            guard()
        guard()


if __name__ == "__main__":
    main(benchmark, cache_only=True)
