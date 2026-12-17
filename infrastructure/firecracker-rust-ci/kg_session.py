"""Same installed runner and API fixture; compare one VM per step vs one per job."""

import os
from pathlib import Path
import re
import select
import signal
import statistics
import subprocess
import time

from kg_base import HERE, check_disk, guest_config, main, require, sha
from kg_recovery import BUILD, TEST, check_output, clone, prepare_root
from kg_runner import run_tasks


def plan():
    return [
        dict(mode=mode, pair=i + 1)
        for i in range(3)
        for mode in (("fresh", "persistent") if i % 2 == 0 else ("persistent", "fresh"))
    ] + [dict(mode="failure")]


def summary(trials):
    keys = ("build_s", "test_s", "task_s")
    stats = {
        mode: {
            key: round(
                statistics.median(t[key] for t in trials if t["mode"] == mode), 5
            )
            for key in keys
        }
        for mode in ("fresh", "persistent")
    }
    stats["savings_percent"] = {
        k: round(100 * (1 - stats["persistent"][k] / stats["fresh"][k]), 1)
        for k in keys
    }
    return stats


def check_state(log, phase, previous_boot, previous=None):
    lines = [line for line in log.splitlines() if "KG_STATE" in line]
    require(len(lines) == 1, "missing or duplicate shell state")
    expected = previous or ("build" if previous_boot else "none")
    uuid = r"([a-f0-9]{8}(?:-[a-f0-9]{4}){3}-[a-f0-9]{12})"
    match = re.fullmatch(
        f"KG_STATE phase={phase} boot={uuid} previous={expected}", lines[0]
    )
    require(
        match and (not previous_boot or match[1] == previous_boot),
        "wrong guest identity or shell state",
    )
    return match[1]


def build_driver(tmp):
    # Compile only the std modules used by the example; no Cargo resolution or installs.
    rustc = subprocess.check_output(
        ["rustup", "which", "rustc"], text=True, timeout=10
    ).strip()

    def compile_rs(*args):
        subprocess.run(
            [rustc, "--edition=2021", *args], cwd=tmp, check=True, timeout=45
        )

    lib = tmp / "fcctl_repl.rs"
    lib.write_text(
        f'#[path="{HERE}/serial_frame.rs"] mod serial_frame;\n'
        "mod serial_executor { pub(crate) use crate::serial_frame; }\n"
        f'#[path="{HERE}/headless.rs"] pub mod headless;\n'
        f'#[path="{HERE}/kg_api.rs"] pub mod kg_api;\n'
    )
    compile_rs("--crate-type=rlib", "-Adead_code", lib)
    compile_rs(
        "--extern",
        "fcctl_repl=libfcctl_repl.rlib",
        HERE / "kg_session.rs",
        "-o",
        "console",
    )
    return tmp / "console"


class Console:
    def __init__(self, driver, tmp, *, quiesce=False):
        self.proc = subprocess.Popen(
            [driver, "--quiesce"] if quiesce else [driver],
            cwd=tmp,
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            bufsize=0,
            env={"PATH": "/usr/bin"},
            start_new_session=True,
        )

    def step(self, phase):
        self.proc.stdin.write((phase + "\n").encode())
        deadline = time.monotonic() + 140
        data = bytearray()
        while True:
            if (
                not select.select(
                    [self.proc.stdout], [], [], max(0, deadline - time.monotonic())
                )[0]
                or time.monotonic() >= deadline
            ):
                raise TimeoutError("session deadline")
            block = os.read(self.proc.stdout.fileno(), 65536)
            require(block, "console closed before result")
            data.extend(block)
            end = data.find(b"\n")
            if end < 0:
                require(len(data) < 32, "oversize console header")
                continue
            require(
                re.fullmatch(rb"[0-9]{1,3} [0-9]{1,7}", data[:end]),
                "invalid console header",
            )
            status, length = map(int, data[:end].split())
            require(len(data) - end - 1 <= length <= 2**20, "bad console length")
            if len(data) == end + 1 + length:
                return status, data[end + 1 :].decode()

    def stop(self):
        out, _ = self.proc.communicate(b"stop\n", timeout=15)
        require(not out and self.proc.returncode == 0, "unclean guest shutdown")

    def abort(self):
        try:
            os.killpg(self.proc.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        self.proc.wait(timeout=5)
        self.proc.stdin.close()
        self.proc.stdout.close()


def benchmark(report, tmp, root, seed, source, guard):
    driver = build_driver(tmp)
    root = prepare_root(tmp, root, HERE / "kg-session.sh")
    live = tmp / "live.ext4"
    trials = plan()
    seen = set()
    console = None
    report.update(
        scope="isolated loopback fcctl-compatible adapter; headless serial; no checkpoints",
        runner_sha256=sha(Path.home() / ".local/bin/terraphim-gitea-runner"),
        session_files={
            f: sha(HERE / f)
            for f in (
                "headless.rs",
                "kg_api.rs",
                "serial_frame.rs",
                "kg_session.rs",
                "kg-session.sh",
            )
        },
    )

    def execute(index, code):
        nonlocal console
        guard()
        t = trials[index]
        first = code == BUILD
        phase = "build" if first else "inject" if t["mode"] == "failure" else "test"
        new_vm = first or t["mode"] == "fresh"
        require(new_vm == (console is None), "unexpected active lease")
        start = time.monotonic()
        if first:
            clone(seed, live)
            t["boots"] = []
            t["statuses"] = []
        if new_vm:
            guest_config(tmp, root, live, source, "/kg-step")
            console = Console(driver, tmp)
        rc, log = console.step(phase)
        boot = check_state(log, phase, None if new_vm else t["boots"][0])
        if new_vm:
            require(boot not in seen, "repeated boot identity")
            seen.add(boot)
        t["boots"].append(boot)
        t["statuses"].append(rc)
        result = check_output(phase, rc, log)
        if not first or t["mode"] == "fresh":
            console.stop()
            console = None
            check_disk(live)
        if not first:
            live.unlink()
        t["build_s" if first else "test_s"] = round(time.monotonic() - start, 6)
        return result

    try:
        results = run_tasks(tmp, [[BUILD, TEST] for _ in trials], execute)
        require(console is None and len(seen) == 10, "incomplete guest lifecycle")
    finally:
        if console is not None:
            console.abort()
    for t, r in zip(trials, results, strict=True):
        fail = t["mode"] == "failure"
        logs = "\n".join(r["logs"])
        require(
            t["statuses"] == [0, 101 if fail else 0]
            and r["result"] == (2 if fail else 1),
            "unexpected runner outcome",
        )
        require(
            logs.count("exit 101" if fail else "11 passed") == 1,
            "unexpected runner logs",
        )
        t.update(task_s=round(r["seconds"], 6), result=r["result"])
    report.update(
        trials=trials,
        medians=summary(trials),
        boot_count=len(seen),
        failure_logs=results[-1]["logs"],
    )


if __name__ == "__main__":
    main(benchmark, cache_only=True)
