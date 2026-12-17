"""Isolated build -> unmount/pause -> checkpoint -> failure -> stopped restore."""

import json
import os
import statistics
import time
from pathlib import Path

from kg_base import (
    HERE,
    MEMBER,
    check_disk,
    command,
    disk_identity,
    guest_config,
    main,
    require,
    sha,
)
from kg_recovery import (
    BUILD,
    TEST,
    check_output,
    clone,
    native_driver,
    prepare_root,
    validate_restore,
)
from kg_runner import run_tasks
from kg_session import Console, build_driver, check_state


def readback(disk, name):
    dest = disk.parent / "readback"
    dest.unlink(missing_ok=True)
    command("debugfs", "-R", f"dump {name} {dest}", disk)
    require(dest.is_file(), "missing guest file")
    return dest


def fixture(disk):
    return sha(readback(disk, f"/project/{MEMBER}/fixtures/manifest-minimal.toml"))


def capture_paused(live, saved, expected_fixture):
    # Private scratch only. N2 capture is deliberately stopped-only. At this point
    # PID 1 has unmounted vdb and the private API has confirmed Paused.
    with live.open("r+b") as f:
        before = os.fstat(f.fileno())
        require(
            before.st_nlink == 1
            and before.st_mode & 0o777 == 0o600
            and not live.is_symlink(),
            "unsafe live disk",
        )
        os.fsync(f.fileno())
        clone(live, saved)
        saved.chmod(0o400)
        after = live.stat()
        require(
            os.path.samestat(before, after)
            and before.st_size == after.st_size == saved.stat().st_size
            and before.st_mtime_ns == after.st_mtime_ns,
            "backing disk changed",
        )
    identity = disk_identity(saved)
    check_disk(saved)
    require(
        readback(saved, "/marker").read_bytes() == b"compiled\n"
        and fixture(saved) == expected_fixture,
        "checkpoint content mismatch",
    )
    return identity


def benchmark(report, tmp, root, seed, source, guard):
    console_bin = build_driver(tmp)
    disk_bin = native_driver(tmp, report)
    root = prepare_root(tmp, root, HERE / "kg-session.sh")
    live = tmp / "live.ext4"
    saved = tmp / "checkpoint.ext4"
    cfg = guest_config(tmp, root, live, source, "/kg-step")
    config = json.loads(cfg.read_text())
    # Expose virtio FLUSH and use synchronous host IO, in addition to host fsync.
    config["drives"][1].update(cache_type="Writeback", io_engine="Sync")
    cfg.write_text(json.dumps(config))
    report.update(
        scope="isolated runner, unmounted disk + paused VMM, fresh retry task",
        runner_sha256=sha(Path.home() / ".local/bin/terraphim-gitea-runner"),
        session_sha256=sha(HERE / "kg_session.rs"),
        init_sha256=sha(HERE / "kg-session.sh"),
    )
    original = report["fixture_sha256"]
    trials = [dict(steps=[]) for _ in range(3)]
    console = None
    identity = None
    seen = set()

    def new_boot(log, phase):
        boot = check_state(log, phase, None)
        require(boot not in seen, "reused guest identity")
        seen.add(boot)
        return boot

    def execute(index, code):
        nonlocal console, identity
        guard()
        t = trials[index // 2]
        steps = t["steps"]
        if code == BUILD:
            require(
                index % 2 == 0 and not steps and console is None, "unexpected build"
            )
            clone(seed, live)
            console = Console(console_bin, tmp, quiesce=True)
            rc, log = console.step("build")
            result = check_output("build", rc, log)
            boot = t["boot"] = new_boot(log, "build")
            steps.append(dict(phase="build", exit=rc))
            start = time.monotonic()
            rc, log = console.step("quiesce")
            require(rc == 0, "unmount failed")
            check_state(log, "quiesce", boot, "build")
            paused = time.monotonic()
            identity = capture_paused(live, saved, original)
            t["clone_and_verify_s"] = round(time.monotonic() - paused, 6)
            rc, log = console.step("resume")
            require(rc == 0, "remount failed")
            check_state(log, "resume", boot, "quiesce")
            t["barrier_s"] = round(time.monotonic() - start, 6)
            return result
        require(code == TEST, "unexpected command")
        retry = index % 2 == 1
        if retry:
            require(
                console is None and identity == disk_identity(saved), "wrong checkpoint"
            )
            validate_restore(steps, original, t["failed_fixture_sha256"])
            command(disk_bin, "restore", tmp)
            require(fixture(live) == original, "fixture not restored")
            console = Console(console_bin, tmp)
        else:
            require(console is not None and len(steps) == 1, "missing active VM")
        phase = "test" if retry else "inject"
        rc, log = console.step(phase)
        result = check_output(phase, rc, log)
        if retry:
            t["retry_boot"] = new_boot(log, phase)
        else:
            check_state(log, phase, t["boot"], "resume")
        console.stop()
        console = None
        check_disk(live)
        steps.append(dict(phase=phase, exit=rc))
        require(identity == disk_identity(saved), "checkpoint mutated")
        if retry:
            require(fixture(live) == original, "wrong final fixture")
            live.unlink()
            saved.unlink()
        else:
            t["failed_fixture_sha256"] = fixture(live)
            validate_restore(steps, original, t["failed_fixture_sha256"])
        return result

    try:
        results = run_tasks(tmp, [[BUILD, TEST], [TEST]] * len(trials), execute)
        require(
            console is None and len(results) == 6 and len(seen) == 6, "incomplete drill"
        )
    finally:
        if console is not None:
            console.abort()
    for i, t in enumerate(trials):
        failed, retry = results[2 * i : 2 * i + 2]
        require(
            [failed["result"], retry["result"]] == [2, 1]
            and "exit 101" in "\n".join(failed["logs"])
            and "11 passed" in "\n".join(retry["logs"]),
            "wrong runner result",
        )
        t.update(
            initial_s=failed["seconds"],
            retry_s=retry["seconds"],
            active_s=failed["seconds"] + retry["seconds"],
        )
    report.update(
        trials=trials,
        medians={
            k: round(statistics.median(t[k] for t in trials), 6)
            for k in (
                "initial_s",
                "retry_s",
                "active_s",
                "barrier_s",
                "clone_and_verify_s",
            )
        },
        example_logs=[r["logs"] for r in results[:2]],
    )


if __name__ == "__main__":
    main(benchmark, cache_only=True)
