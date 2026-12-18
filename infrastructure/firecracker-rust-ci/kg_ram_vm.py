"""Single-owner Firecracker API/serial session for the private RAM trial."""

import json
import math
import os
from pathlib import Path
import re
import select
import signal
import socket
import stat
import subprocess
import threading
import time


_BINARY = "/usr/local/bin/firecracker"
_LIMIT = 1 << 20


def _remaining(end):
    left = end - time.monotonic()
    if left <= 0:
        raise TimeoutError("VM operation deadline")
    return left


class VM:
    """Use with `with VM(folder, guard) as vm:`; guard() must itself be bounded."""

    def __init__(self, folder, guard, boot=True):
        self.folder = Path(folder).absolute()
        self.guard = guard
        self.boot = boot
        self._proc = None
        self._thread = None
        self._stop = threading.Event()
        self._cv = threading.Condition()
        self._serial = bytearray()
        self._stderr = bytearray()
        self._cursor = 0
        self._eof = False
        self._error = None

    @property
    def proc(self):
        """Owned subprocess (e.g. proc.pid for host fd validation)."""
        self._check()
        return self._proc

    def _exit_error(self, message):
        with self._cv:
            tail = bytes(self._stderr[-512:])
        return ChildProcessError(
            f"{message}; exit={self._proc.poll()}, stderr_tail={tail!r}"
        )

    def __enter__(self):
        info = self.folder.lstat()
        if (
            not stat.S_ISDIR(info.st_mode)
            or stat.S_IMODE(info.st_mode) != 0o700
            or info.st_uid != os.geteuid()
            or self.folder.resolve() != self.folder
        ):
            raise ValueError("expected owned private VM directory")
        if self._proc is not None or os.path.lexists(self.folder / "fc.sock"):
            raise ValueError("stale VM session or socket")
        args = [_BINARY, "--api-sock", "./fc.sock"]
        if self.boot:
            if not stat.S_ISREG((self.folder / "vm.json").lstat().st_mode):
                raise ValueError("expected regular vm.json")
            args += ["--config-file", "vm.json"]
        self.guard()
        self._proc = subprocess.Popen(
            args,
            cwd=self.folder,
            env={"PATH": "/usr/bin"},
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            bufsize=0,
            start_new_session=True,
        )
        try:
            os.set_blocking(self._proc.stdin.fileno(), False)
            self._thread = threading.Thread(target=self._monitor, daemon=True)
            self._thread.start()
            end = time.monotonic() + 15
            while True:
                self._check()
                if self._proc.poll() is not None:
                    raise self._exit_error("Firecracker exited during startup")
                try:
                    sock = (self.folder / "fc.sock").lstat()
                except FileNotFoundError:
                    time.sleep(min(0.02, _remaining(end)))
                    continue
                if not stat.S_ISSOCK(sock.st_mode) or sock.st_uid != os.geteuid():
                    raise ValueError("unexpected API socket")
                return self
        except BaseException:
            self.__exit__(None, None, None)
            raise

    def _kill(self):
        try:
            os.killpg(self._proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass

    def _monitor(self):
        # Drain pipes even while the caller is in the API or preparing its next
        # operation. Keep VMM stderr out of the guest acknowledgement stream.
        proc = self._proc
        pipes = {proc.stdout.fileno(), proc.stderr.fileno()}
        size = 0
        next_guard = time.monotonic() + 1
        try:
            while pipes and not self._stop.is_set():
                if time.monotonic() >= next_guard:
                    self.guard()
                    next_guard = time.monotonic() + 1
                for fd in select.select(list(pipes), [], [], 0.1)[0]:
                    data = os.read(fd, 65536)
                    size += len(data)
                    if size > _LIMIT:
                        raise ValueError("VM output limit")
                    if not data:
                        pipes.remove(fd)
                    if fd == proc.stdout.fileno():
                        with self._cv:
                            self._serial.extend(data)
                            self._eof = not data
                            self._cv.notify_all()
                    elif data:
                        with self._cv:
                            self._stderr.extend(data)
                            del self._stderr[:-2048]
            # A live VMM could close its output before exiting.
            while proc.poll() is None and not self._stop.wait(1):
                self.guard()
        except BaseException as exc:
            with self._cv:
                self._error = exc
                self._cv.notify_all()
            self._kill()

    def _check(self):
        if self._error is not None:
            raise RuntimeError("VM monitor failed") from self._error
        if self._proc is None or self._stop.is_set():
            raise RuntimeError("VM context not active")

    def send(self, line):
        self._check()
        if (
            not isinstance(line, str)
            or "\n" in line
            or "\r" in line
            or len(line) > 4096
        ):
            raise ValueError("expected one bounded serial line")
        data = memoryview((line + "\n").encode())
        fd = self._proc.stdin.fileno()
        end = time.monotonic() + 5
        while data:
            self._check()
            if select.select([], [fd], [], _remaining(end))[1]:
                try:
                    data = data[os.write(fd, data) :]
                except BlockingIOError:
                    continue

    def until(self, exact_line, timeout=15):
        if (
            not math.isfinite(timeout)
            or timeout <= 0
            or "\n" in exact_line
            or "\r" in exact_line
        ):
            raise ValueError("invalid serial wait")
        wanted = exact_line.encode()
        end = time.monotonic() + timeout
        with self._cv:
            while True:
                self._check()
                while (i := self._serial.find(b"\n", self._cursor)) >= 0:
                    line = self._serial[self._cursor : i]
                    self._cursor = i + 1
                    line = line.removesuffix(b"\r")
                    if (
                        wanted.startswith(b"__FCCTL_DONE_")
                        and line.startswith(wanted.partition(b":")[0] + b":")
                        and line != wanted
                    ):
                        raise RuntimeError(f"guest phase failed: {bytes(line[:80])!r}")
                    if line == wanted:
                        return (
                            bytes(self._serial[: i + 1])
                            .replace(b"\r\n", b"\n")
                            .decode(errors="replace")
                        )
                if self._eof:
                    raise self._exit_error("serial EOF before expected complete line")
                if time.monotonic() >= end:
                    raise TimeoutError(
                        f"missing {exact_line!r}; serial tail={bytes(self._serial[-512:])!r}"
                    )
                self._cv.wait(_remaining(end))

    def api(self, method, path, body=None):
        self._check()
        if not re.fullmatch(r"[A-Z]+", method) or not re.fullmatch(
            r"/[A-Za-z0-9_./-]*", path
        ):
            raise ValueError("invalid API method or path")
        payload = b"" if body is None else json.dumps(body, allow_nan=False).encode()
        if len(payload) > _LIMIT:
            raise ValueError("API payload limit")
        req = (
            f"{method} {path} HTTP/1.1\r\nHost: localhost\r\nContent-Type: application/json\r\nContent-Length: {len(payload)}\r\n\r\n"
        ).encode() + payload
        end = time.monotonic() + 15
        # Retry only connection establishment, never a submitted action.
        while True:
            self._check()
            if self._proc.poll() is not None:
                raise self._exit_error("VMM exited before API connection")
            conn = socket.socket(socket.AF_UNIX)
            try:
                conn.settimeout(_remaining(end))
                address = str(self.folder / "fc.sock")
                if len(os.fsencode(address)) >= 104 and Path("/proc/self/fd").is_dir():
                    # Firecracker binds a relative socket; avoid sockaddr_un's
                    # short path limit without changing the caller's process cwd.
                    fd = os.open(self.folder, os.O_RDONLY | os.O_DIRECTORY)
                    try:
                        conn.connect(f"/proc/self/fd/{fd}/fc.sock")
                    finally:
                        os.close(fd)
                else:
                    conn.connect(address)
                break
            except (FileNotFoundError, ConnectionRefusedError):
                conn.close()
                time.sleep(min(0.02, _remaining(end)))
            except BaseException:
                conn.close()
                raise
        with conn:
            conn.settimeout(_remaining(end))
            conn.sendall(req)

            def recv():
                self._check()
                conn.settimeout(_remaining(end))
                data = conn.recv(8192)
                if not data:
                    raise EOFError("incomplete Firecracker API response")
                return data

            buf = bytearray()
            while b"\r\n\r\n" not in buf:
                buf.extend(recv())
                if len(buf.partition(b"\r\n\r\n")[0]) > 8192:
                    raise ValueError("API header limit")
            head, _, data = buf.partition(b"\r\n\r\n")
            status, *headers = bytes(head).split(b"\r\n")
            m = re.fullmatch(rb"HTTP/1\.1 (200|204)(?: [^\r\n]*)?", status)
            if not m:
                raise RuntimeError(
                    f"unexpected API status: {method} {path}: {status[:100]!r}; body prefix={bytes(data[:256])!r}"
                )
            length = None
            for row in headers:
                key, val = row.split(b":", 1)
                if key.lower() == b"transfer-encoding":
                    raise ValueError("unsupported API framing")
                if key.lower() == b"content-length":
                    if length is not None or not re.fullmatch(
                        rb"[0-9]{1,10}", val.strip()
                    ):
                        raise ValueError("invalid API length")
                    length = int(val)
            if m[1] == b"204" and length in (None, 0) and not data:
                return None
            if m[1] != b"200" or length is None or not 0 < length <= _LIMIT:
                raise ValueError("invalid API body size")
            while len(data) < length:
                data.extend(recv())
            if len(data) != length:
                raise ValueError("API framing mismatch")
            return json.loads(data)

    def finish(self):
        self._check()
        end = time.monotonic() + 15
        code = self._proc.wait(timeout=_remaining(end))
        self._thread.join(timeout=_remaining(end))
        if self._thread.is_alive():
            raise TimeoutError("VM output did not drain after exit")
        self._check()
        if code:
            raise self._exit_error("Firecracker did not stop cleanly")
        self._check()

    def __exit__(self, typ, value, tb):
        proc = self._proc
        try:
            if proc.poll() is None:
                self._kill()
            proc.wait(timeout=5)
        finally:
            self._stop.set()
            if self._thread is not None and self._thread.ident is not None:
                self._thread.join(timeout=15)
            for stream in (proc.stdin, proc.stdout, proc.stderr):
                stream.close()
        if typ is None and self._error is not None:
            raise RuntimeError("VM monitor failed") from self._error
