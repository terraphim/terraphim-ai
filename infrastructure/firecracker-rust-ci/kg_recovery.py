"""Paired disk-checkpoint canary. No external Gitea instance or shared VM pool."""

import argparse
import re
import subprocess
import statistics
import time
from pathlib import Path

from kg_base import (
    CRATE,
    HERE,
    MEMBER,
    check_disk,
    command,
    disk_identity,
    main,
    require,
    run_guest,
    sha,
)
from kg_runner import run_tasks

BUILD = "bash kg-step build"
TEST = "bash kg-step test"


def clone(src, dest):
    require(not dest.exists(), "stale destination")
    command("cp", "--reflink=always", src, dest)
    dest.chmod(0o600)


def prepare_root(tmp, root, init=HERE / "kg-step.sh"):
    # Add the step entry point to a temporary clone. Never rebuild/patch either base.
    disk = tmp / "canary.ext4"
    clone(root, disk)
    command("debugfs", "-w", "-R", f"write {init} /kg-step", disk)
    command("debugfs", "-w", "-R", "set_inode_field /kg-step mode 0100755", disk)
    command("debugfs", "-R", f"dump /kg-step {tmp}/init", disk)
    require(sha(tmp / "init") == sha(init), "canary init mismatch")
    check_disk(disk)
    disk.chmod(0o400)
    return disk


def check_step(phase, log):
    rc = 101 if phase == "inject" else 0
    require(
        re.findall(r"KG_CLEAN phase=(\w+) rc=(\d+)", log) == [(phase, str(rc))],
        f"guest did not cleanly finish {phase}: {log[-900:]}",
    )
    return check_output(phase, rc, log)


def check_output(phase, rc, log):
    require(rc == (101 if phase == "inject" else 0), f"unexpected {phase} status: {rc}")
    compiled = re.findall(r"Compiling (\S+)", log)
    if phase == "build":
        require(
            compiled == [CRATE] and "Finished `test`" in log, "not a warm member build"
        )
        return rc, "build: only terraphim_codebase_eval compiled"
    require(not compiled, "test recompiled instead of reusing build")
    if phase == "inject":
        require(
            "test result: FAILED. 10 passed; 1 failed" in log
            and "manifest::tests::load_fixture_toml" in log,
            "wrong failure",
        )
        return rc, "load_fixture_toml: 10 passed; 1 failed (injected); exit 101"
    require(
        phase == "test" and "test result: ok. 11 passed; 0 failed" in log,
        "test failure",
    )
    return rc, "11 passed; 0 failed; no compilation"


def summary(trials):
    by_mode = {}
    for mode in ("replay", "restore"):
        rows = [t for t in trials if t["mode"] == mode]
        by_mode[mode] = {
            k: round(statistics.median(r[k] for r in rows), 4)
            for k in (
                "initial_s",
                "retry_s",
                "active_s",
                "elapsed_s",
                "capture_s",
                "reset_s",
            )
        }
    by_mode["savings_percent"] = {
        k: round(100 * (1 - by_mode["restore"][k] / by_mode["replay"][k]), 1)
        for k in ("initial_s", "retry_s", "active_s", "elapsed_s")
    }
    return by_mode


def validate_restore(steps, original, changed):
    require(
        [(s["phase"], s["exit"]) for s in steps] == [("build", 0), ("inject", 101)]
        and changed
        and changed != original,
        "not the first verified fixture failure",
    )


def native_driver(tmp, report):
    # Compile the very same module exported by fcctl-core, without a Cargo build.
    driver = tmp / "kg-disk"
    compiler = subprocess.check_output(
        ["rustup", "which", "rustc"], text=True, timeout=10
    ).strip()
    subprocess.run(
        [
            compiler,
            "--edition=2021",
            "-Dwarnings",
            HERE / "examples/kg_disk.rs",
            "-o",
            driver,
        ],
        check=True,
        timeout=45,
    )
    report.update(
        disk_module_sha256=sha(HERE / "src/snapshot/disk.rs"),
        driver_sha256=sha(HERE / "examples/kg_disk.rs"),
    )
    return driver


def benchmark(report, tmp, root, seed, source, guard, *, native=False):
    driver = native_driver(tmp, report) if native else None
    report["disk_backend"] = "fcctl-core" if native else "python"

    root = prepare_root(tmp, root)
    report.update(
        scope="loopback runner protocol; real disk-only Firecracker steps",
        runner_sha256=sha(Path.home() / ".local/bin/terraphim-gitea-runner"),
        init_sha256=sha(HERE / "kg-step.sh"),
    )
    trials = []
    tasks = []
    for pair in range(3):
        for mode in ("replay", "restore") if pair % 2 == 0 else ("restore", "replay"):
            trials.append(dict(pair=pair + 1, mode=mode, capture_s=0, steps=[]))
            tasks.extend(
                [[BUILD, TEST], [TEST] if mode == "restore" else [BUILD, TEST]]
            )
    live = tmp / "live.ext4"
    saved = tmp / "checkpoint.ext4"
    fixture = f"/project/{MEMBER}/fixtures/manifest-minimal.toml"

    def fixture_hash():
        out = tmp / "readback"
        out.unlink(missing_ok=True)
        command("debugfs", "-R", f"dump {fixture} {out}", live)
        return sha(out)

    def execute(index, code):
        guard()
        trial = trials[index // 2]
        retry = index % 2 == 1
        restore = trial["mode"] == "restore"
        phase = "build" if code == BUILD else "test" if retry else "inject"
        if not trial["steps"]:
            require(not retry and code == BUILD, "unexpected first step")
            clone(seed, live)
        elif trial["steps"][-1]["phase"] == "inject":
            require(retry and code == (TEST if restore else BUILD), "incorrect retry")
            start = time.monotonic()
            if restore:
                validate_restore(
                    trial["steps"],
                    report["fixture_sha256"],
                    trial.get("failed_fixture_sha256"),
                )
                require(
                    list(disk_identity(saved)) == trial["checkpoint_id"],
                    "checkpoint changed",
                )
            if restore and driver:
                command(driver, "restore", tmp)
            else:
                live.unlink()
                clone(saved if restore else seed, live)
            trial["reset_s"] = round(time.monotonic() - start, 6)
            require(fixture_hash() == report["fixture_sha256"], "fixture not restored")
        start = time.monotonic()
        log = run_guest(tmp, root, live, source, f"/kg-step kg_phase={phase}")
        rc, message = check_step(phase, log)
        check_disk(live)
        trial["steps"].append(
            dict(phase=phase, exit=rc, seconds=round(time.monotonic() - start, 4))
        )
        if phase == "build" and restore:
            start = time.monotonic()
            if driver:
                command(driver, "capture", tmp)
            else:
                clone(live, saved)
                saved.chmod(0o400)
            trial["checkpoint_id"] = list(disk_identity(saved))
            trial["capture_s"] = round(time.monotonic() - start, 6)
        elif phase == "inject":
            trial["failed_fixture_sha256"] = fixture_hash()
            require(
                trial["failed_fixture_sha256"] != report["fixture_sha256"],
                "failure did not mutate fixture",
            )
        elif phase == "test":
            require(fixture_hash() == report["fixture_sha256"], "wrong final fixture")
            live.unlink()
            if restore:
                saved.unlink()
        return rc, message

    results = run_tasks(tmp, tasks, execute)
    require(len(results) == len(tasks), "incomplete run")
    for i, t in enumerate(trials):
        first, retry = results[2 * i : 2 * i + 2]
        require([first["result"], retry["result"]] == [2, 1], "incorrect runner result")
        require(
            "exit 101" in "\n".join(first["logs"])
            and "11 passed" in "\n".join(retry["logs"]),
            "missing runner log evidence",
        )
        t.update(
            elapsed_s=round(retry["start"] + retry["seconds"] - first["start"], 4),
            initial_s=first["seconds"],
            retry_s=retry["seconds"],
            active_s=round(first["seconds"] + retry["seconds"], 4),
            results=[2, 1],
        )
    report.update(
        trials=trials,
        medians=summary(trials),
        example_logs=[r["logs"] for r in results[2:4]],
    )


if __name__ == "__main__":
    from functools import partial

    parser = argparse.ArgumentParser(allow_abbrev=False)
    parser.add_argument("--native", action="store_true")
    native = parser.parse_args().native
    main(partial(benchmark, native=native), cache_only=native)
