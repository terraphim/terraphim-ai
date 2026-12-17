"""Drive the installed Gitea runner against private, in-memory loopback services."""

import base64
import json
import os
import secrets
import signal
import subprocess
import tempfile
import threading
import time
from dataclasses import dataclass, field
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path


_LABEL = "terraphim-fc-canary"
_REPO = "terraphim-kg-agents"
_SERVICE = "/api/actions/runner.v1.RunnerService/"
_COMMANDS = ("bash kg-step build", "bash kg-step test")


class _ProtocolError(RuntimeError):
    pass


def _require(ok, message):
    if not ok:
        raise _ProtocolError(message)


@dataclass
class _Task:
    commands: tuple
    start: float = 0
    seconds: float = 0
    result: int = 0
    vm: str = ""
    ready: bool = False
    deleted: bool = False
    busy: bool = False
    calls: int = 0
    failed: bool = False
    sealed: bool = False
    logs: list = field(default_factory=list)

    def complete(self):
        return self.result and self.deleted and self.sealed


@dataclass(frozen=True, repr=False)
class NativeRunner:
    binary: Path
    endpoint: str
    lease: str
    token: str
    server: subprocess.Popen


class _Fixture:
    def __init__(self, tasks, execute, native=None):
        self.native = native
        self.jobs = [_Task(tuple(commands)) for commands in tasks]
        self.execute = execute
        self.i = -1
        self.lock = threading.Lock()
        self.error = None
        self.gitea, self.fcctl, self.token, self.auth = (
            secrets.token_urlsafe(32) for _ in range(4)
        )

    def redact(self, text):
        for value in (self.gitea, self.fcctl, self.token, self.auth):
            text = text.replace(value, "[redacted]")
        if self.native:
            text = text.replace(self.native.token, "[redacted]").replace(
                self.native.lease, "[redacted]"
            )
        return text

    def rpc(self, method, body, headers):
        if method == "Register":
            _require(body["token"] == self.token, "wrong registration token")
            # The real runner saves these fields in .runner; neither is a secret.
            return {
                "runner": {
                    "id": 1,
                    "uuid": "fixture",
                    "token": "fixture",
                    "name": "fixture",
                    "labels": [_LABEL],
                }
            }
        _require(
            headers.get("x-runner-token") == "fixture"
            and headers.get("x-runner-uuid") == "fixture",
            "wrong runner identity",
        )
        if method == "Declare":
            _require(body["labels"] == [_LABEL], "unexpected runner labels")
            return {"version": body["version"], "labels": [_LABEL]}
        job = self.jobs[self.i] if self.i >= 0 else None
        if method == "FetchTask":
            if (job and not job.complete()) or self.i + 1 == len(self.jobs):
                return {"tasksVersion": self.i + 2}
            self.i += 1
            job = self.jobs[self.i]
            workflow = (
                "name: KG\njobs:\n  canary:\n    runs-on: "
                + _LABEL
                + "\n    steps:\n"
                + "".join(
                    f"      - name: Step {n}\n        run: {code}\n"
                    for n, code in enumerate(job.commands, 1)
                )
            )
            job.start = time.monotonic()
            return {
                "tasksVersion": self.i + 2,
                "task": {
                    "id": self.i + 1,
                    "workflowPayload": base64.b64encode(workflow.encode()).decode(),
                    "context": {"github": {"repository": "terraphim/" + _REPO}},
                    "secrets": {},
                    "vars": {},
                    "needs": {},
                },
            }
        _require(job is not None, "update before fetch")
        if method == "UpdateLog":
            _require(
                body["taskId"] == self.i + 1 and body["index"] == len(job.logs),
                "unexpected log task or index",
            )
            job.logs.extend(self.redact(row["content"]) for row in body["rows"])
            job.sealed |= body.get("noMore", False)
            return {"ackIndex": len(job.logs)}
        _require(method == "UpdateTask", "unexpected RunnerService method")
        state = body["state"]
        _require(state["id"] == self.i + 1, "wrong task ID")
        result = state["result"]
        if result:
            _require(not job.result and not job.busy, "unexpected terminal update")
            if self.native:
                # The real server, not this fixture, observes execution and release.
                _require(type(result) is int and result == 1, "native task failed")
            else:
                _require(
                    result == (2 if job.failed else 1)
                    and (job.failed or job.calls == len(job.commands)),
                    f"terminal result {result!r} disagrees with {job.calls} observed calls"
                    if type(result) is int
                    else "invalid result type",
                )
            job.result = result
            job.seconds = time.monotonic() - job.start
        return {"tasksVersion": self.i + 2, "sentOutputs": {}}

    def dispatch(self, verb, path, body, headers):
        with self.lock:
            _require(not self.error, "fixture stopped")
            prefix = "/" + self.gitea + _SERVICE
            if path.startswith(prefix) and verb == "POST":
                return self.rpc(path[len(prefix) :], body, headers)
            _require(not self.native, "native mode accepts only RunnerService RPCs")
            _require(path.startswith("/" + self.fcctl + "/"), "unexpected service path")
            _require(
                headers.get("Authorization") == "Bearer " + self.auth,
                "wrong fcctl token",
            )
            _require(self.i >= 0, "VM request before fetch")
            index = self.i
            job = self.jobs[index]
            route = path[len(self.fcctl) + 1 :]
            if (verb, route) == ("POST", "/api/vms"):
                _require(
                    not job.vm and body["vm_type"] == "kg-canary",
                    "unexpected VM allocation",
                )
                job.vm = f"kg-{index + 1}"
                return {"id": job.vm, "status": "starting"}
            _require(job.vm and not job.deleted, "no active VM lease")
            if route == "/api/vms/" + job.vm:
                if verb == "GET":
                    job.ready = True
                    return {"id": job.vm, "status": "running"}
                _require(verb == "DELETE" and not job.busy, "invalid VM release")
                job.deleted = True
                return {}
            _require(
                (verb, route) == ("POST", "/api/llm/execute"),
                "unexpected fcctl request",
            )
            _require(
                job.ready
                and not (job.busy or job.failed or job.result)
                and job.calls < len(job.commands),
                "unexpected execute call",
            )
            code = job.commands[job.calls]
            _require(
                body["vm_id"] == job.vm
                and body["code"] in (code, f"sh -e -c '{code}'")
                and body["language"] == "bash",
                f"wrong VM or command at step {job.calls + 1}",
            )
            job.busy = True
        # Allow heartbeats while the caller is running the offline guest.
        try:
            rc, output = self.execute(index, code)
        except Exception as exc:
            raise _ProtocolError(self.redact(str(exc))[-1200:]) from exc
        _require(
            type(rc) is int and isinstance(output, str),
            "invalid execute callback result",
        )
        with self.lock:
            job.calls += 1
            job.failed = rc != 0
            job.busy = False
        return {
            "vm_id": job.vm,
            "exit_code": rc,
            "stdout": self.redact(output),
            "stderr": "",
        }


def _handler(fixture):
    class Handler(BaseHTTPRequestHandler):
        def log_message(self, *args):
            pass  # BaseHTTPRequestHandler normally logs the secret URL.

        def handle_request(self):
            try:
                self.connection.settimeout(10)
                length = int(self.headers.get("Content-Length", 0))
                _require(0 <= length <= 16 << 20, "invalid request size")
                body = json.loads(self.rfile.read(length)) if length else {}
                reply = fixture.dispatch(self.command, self.path, body, self.headers)
                status = 200
            except Exception as exc:
                with fixture.lock:
                    detail = (
                        str(exc) if type(exc) is _ProtocolError else type(exc).__name__
                    )
                    fixture.error = fixture.error or f"task {fixture.i + 1}: {detail}"
                status, reply = 400, {"error": "fixture rejected request"}
            data = json.dumps(reply).encode()
            self.send_response(status)
            self.send_header("Content-Type", "application/json")
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        do_POST = do_GET = do_DELETE = handle_request

    return Handler


def stop_group(proc):
    """Only for private start_new_session children; include any surviving VMM."""
    try:
        if proc.poll() is None:
            os.killpg(proc.pid, signal.SIGTERM)
            try:
                proc.wait(timeout=3)
            except subprocess.TimeoutExpired:
                pass
        os.killpg(proc.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    proc.wait(timeout=5)


def run_tasks(
    tmp: Path,
    tasks: list[list[str]],
    execute=None,
    *,
    native: NativeRunner | None = None,
) -> list[dict]:
    """Serve Gitea locally. Use either the bounded callback or one native lease."""
    if native:
        _require(
            execute is None and tasks == [list(_COMMANDS)], "invalid native workflow"
        )
    elif not callable(execute):
        raise ValueError("missing guest callback")
    fixture = _Fixture(tasks, execute, native)
    if any(
        not j.commands or any(c not in _COMMANDS for c in j.commands)
        for j in fixture.jobs
    ):
        raise ValueError(
            "each task needs one or more exact kg-step build/test commands"
        )
    if not fixture.jobs:
        return []
    binary = (
        native.binary if native else Path.home() / ".local/bin/terraphim-gitea-runner"
    )
    if not binary.is_file() or not os.access(binary, os.X_OK):
        raise FileNotFoundError(f"installed runner missing or not executable: {binary}")
    with (
        tempfile.TemporaryDirectory(prefix="kg-runner-", dir=tmp) as private,
        ThreadingHTTPServer(("127.0.0.1", 0), _handler(fixture)) as server,
    ):
        server.daemon_threads = (
            False  # Join active guest callbacks before scratch cleanup.
        )
        root = Path(private).resolve()
        for name in ("home", "tools", "checkouts"):
            (root / name).mkdir(mode=0o700)
        base = f"http://127.0.0.1:{server.server_port}/"
        env = {
            "HOME": str(root / "home"),
            "PATH": "/usr/bin",
            "GITEA_URL": base + fixture.gitea,
            "FCCTL_URL": base + fixture.fcctl,
            "RUNNER_TOKEN": fixture.token,
            "FIRECRACKER_AUTH_TOKEN": fixture.auth,
            "RUNNER_ACTIVE_REPOS": _REPO,
            "RUNNER_LABELS": _LABEL,
            "RUNNER_VM_MODE": "firecracker",
            "FCCTL_VM_TYPE": "kg-canary",
            "RUNNER_TOOL_CACHE": str(root / "tools"),
            "RUNNER_CHECKOUT_DIR": str(root / "checkouts"),
        }
        if native:
            env.update(
                FCCTL_URL=native.endpoint,
                FCCTL_KG_LEASE=native.lease,
                FIRECRACKER_AUTH_TOKEN=native.token,
                RUNNER_KG_CHECKPOINTS="1",
            )
        proc = subprocess.Popen(
            [binary],
            cwd=root,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
            umask=0o077,
        )
        thread = threading.Thread(target=server.serve_forever, daemon=True)
        thread.start()
        started = time.monotonic()
        try:
            while True:
                with fixture.lock:
                    if fixture.error:
                        raise RuntimeError(fixture.error)
                    if native:
                        # A terminal UpdateTask may precede release. Keep the runner
                        # alive until fcctl-kg acknowledges it and exits successfully.
                        status = native.server.poll()
                        _require(status in (None, 0), "native server failed")
                        fixture.jobs[0].deleted = status == 0
                        if time.monotonic() - started >= 420:
                            raise TimeoutError("native trial exceeded server TTL")
                    if fixture.jobs[-1].complete():
                        return [
                            dict(
                                result=j.result,
                                seconds=j.seconds,
                                start=j.start,
                                logs=list(j.logs),
                            )
                            for j in fixture.jobs
                        ]
                    job = fixture.jobs[fixture.i] if fixture.i >= 0 else None
                    if time.monotonic() > (job.start + 900 if job else started + 60):
                        stage = (
                            f"calls={job.calls}, terminal={job.result}, released={job.deleted}, "
                            f"log closed={job.sealed}"
                            if job
                            else "waiting for first fetch"
                        )
                        raise TimeoutError(
                            f"runner timeout at task {fixture.i + 1}: {stage}"
                        )
                if proc.poll() is not None:
                    raise RuntimeError(
                        f"runner exited {proc.returncode} at task {fixture.i + 1}"
                    )
                time.sleep(0.05)
        finally:
            try:
                stop_group(proc)
            finally:
                server.shutdown()
                thread.join()
