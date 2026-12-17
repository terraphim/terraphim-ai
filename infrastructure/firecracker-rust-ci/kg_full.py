"""One-shot full KG validation. All source, commands and faults are operator-pinned."""

import json
import os
import re
import sys
import time
import socket
from functools import partial

from checkpoint_preflight import admit, status_lock, command, check_mount
from kg_base import HOME, LIMIT, require
from kg_compare import (
    IDENTITY,
    NAME,
    LABEL as NATIVE,
    deliver,
    native,
    rpc,
    usage,
    validate_plan,
)
from kg_shadow import REPO, expect
from kg_suite import suite
from kg_workspace import GuestFailure, LOCK, MEMBERS, execute

SHA = "704564dcc55a27fc0bd717aae8c4d35fcd69173e"
REF = "refs/heads/task/kg-full-ci"
PINS = {"a": (REF, SHA), "b": (REF, "0226cb7a94190c8071d2e4ad207545111f13d98b")}
LABEL = "terraphim-kg-suite"
COMMANDS = [
    "cargo fmt --all -- --check",
    "cargo clippy --workspace --all-targets -- -D warnings",
    "cargo build --workspace",
    "cargo test --workspace --no-fail-fast",
]
COMPILE = "KG disposable compile control"
ASSERT = "parses_and_lints_minimal_schema"


def prepare(control, project):
    if control == "clean":
        return
    if control == "compile":
        with (project / "crates/terraphim_codebase_eval/src/manifest.rs").open(
            "a"
        ) as f:
            f.write(f'\n#[cfg(not(clippy))]\ncompile_error!("{COMPILE}");\n')
    else:
        require(control == "assertion", "invalid control")
        path = project / "crates/terraphim_kg_linter/tests/basic.rs"
        text = path.read_text()
        needle = "assert!(report.scanned_files >= 1);"
        require(text.count(needle) == 1, "unexpected linter source")
        path.write_text(text.replace(needle, "assert_eq!(report.scanned_files, 999);"))


def failure(control, code, log):
    require(code == 101 and "KG_RESTORE" not in log, "unexpected failure")
    if control == "compile":
        require(
            "error: " + COMPILE in log
            and "test result:" not in log
            and "crates/terraphim_codebase_eval/src/manifest.rs:" in log,
            "wrong compiler error",
        )
        return "compile_error: " + COMPILE
    require(
        control == "assertion"
        and re.findall(r"^\s*(?:KG_SERIAL )?test (.+) \.\.\. FAILED$", log, re.M)
        == [ASSERT]
        and "crates/terraphim_kg_linter/tests/basic.rs:" in log
        and "right: 999" in log
        and log.count("test result: FAILED.") == 1
        and "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out;"
        in log
        and "error: 1 target failed:" in log,
        "wrong test failure",
    )
    return "assertion: " + ASSERT


def admit_dispatch(task, run, backend, control, *, pin="a"):
    ref, revision = PINS[pin]
    ctx = task["context"]
    expect(
        ctx,
        repository=REPO,
        ref=ref,
        sha=revision,
        event_name="workflow_dispatch",
        workflow="kg-full-suite.yml",
        job="validate",
        run_id=run,
        run_attempt="1",
    )
    expect(ctx["event"], inputs=dict(backend=backend, control=control))
    validate_plan(task["workflowPayload"], "validate", LABEL, COMMANDS, timeout=15)
    return revision


def admit_push(task, run):
    require(run == "57583", "wrong push")
    expect(
        task["context"],
        repository=REPO,
        ref=REF,
        sha=PINS["b"][1],
        event_name="push",
        workflow="native-ci.yml",
        job="build",
        run_id=run,
        run_attempt="1",
    )
    validate_plan(task["workflowPayload"], "build", NATIVE, COMMANDS)
    return PINS["b"][1]


def guest_steps(rows, steps, completed):
    # The serial driver attests phase results, not individual timestamps.
    for i, cmd in enumerate(COMMANDS):
        ok = i < completed
        steps.append(dict(id=i, result=1 if ok else 2, logIndex=len(rows), logLength=1))
        rows.append(
            f"[Success] {cmd} (exit Some(0))" if ok else f"[Failure] {cmd} (exit 101)"
        )
        if not ok:
            break


def workload(backend, control, run, rows, steps, *, pin="a"):
    revision = PINS[pin][1]
    started = time.monotonic_ns()
    rows.append(f"KG full {run} {backend} {control} sha={revision} lock={LOCK}")
    change = partial(prepare, control)
    report = {}
    if backend == "native":

        def inspect(cmd, result):
            if result.returncode:
                require(
                    cmd == COMMANDS[2 if control == "compile" else 3],
                    "wrong failing command",
                )
                report["failure"] = failure(control, result.returncode, result.stdout)
            elif cmd == COMMANDS[-1]:
                report.update(suite(result.stdout))

        ok = native(
            revision, rows, steps, COMMANDS, prepare=change, inspect_result=inspect
        )
        if not ok:
            rows.append(
                "Verified negative control: " + report["failure"] + "; exit=101"
            )
            return False
    else:
        require(backend == "firecracker", "invalid backend")
        try:
            execute(revision, False, report, full=True, prepare=change)
        except GuestFailure as err:
            if control == "clean":
                raise
            reason = failure(control, err.code, err.log)
            completed = 2 if control == "compile" else 3
            require(
                report["cleanup"]
                and re.findall(r"^KG_SERIAL KG_CHECK_OK (\d+)$", err.log, re.M)
                == [str(i) for i in range(completed)],
                "unexpected command results",
            )
            phase = "test" if control == "assertion" else "build"
            require(
                f"KG_DONE {phase} 101\nKG_DONE stop 0" in err.log, "guest did not stop"
            )
            guest_steps(rows, steps, completed)
            rows.append("Verified negative control: " + reason + "; exit=101")
            return False
        require(
            report["cleanup"]
            and report["deps_hit"]
            and report["root_hit"]
            and report["restores"] == 0,
            "guest verification",
        )
        guest_steps(rows, steps, 4)
        rows.append(
            f"Guest root={report['root_key']} deps={report['dependency_key']} rustdoc verified; restores=0"
        )
    require(control == "clean", "fault did not trigger")
    rows.append("Compiled: " + ", ".join(sorted(MEMBERS)))
    rows.extend("PASS " + name for name in report["cases"])
    elapsed_ms = (time.monotonic_ns() - started) // 1_000_000
    rows.append(f"Workload elapsed_ms={elapsed_ms}")
    rows.append(f"Full suite: {report['tests']} passed; cleanup=true")
    return True


def main():
    os.umask(0o077)
    mode, run, backend, control, *pins = sys.argv[1:]
    (pin,) = pins or ["a"]
    require(
        pin in PINS
        and (
            pin == "a" or (mode in ("test", "dispatch", "push") and control == "clean")
        ),
        "invalid pin",
    )
    require(
        re.fullmatch("[1-9][0-9]{0,15}", run)
        and backend in ("native", "firecracker")
        and control in ("clean", "assertion", "compile"),
        "invalid plan",
    )
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HOME),
    )
    perform = partial(workload, backend, control, pin=pin)
    with status_lock(HOME / ".terraphim-checkpoint-probe.json"):
        admit(usage(), LIMIT)
        if mode == "test":
            rows = []
            ok = perform(run, rows, [])
            print(*rows, sep="\n")
            require(ok == (control == "clean"), "unexpected dry run")
            return
        require(
            mode in ("dispatch", "push") and IDENTITY.lstat().st_mode == 0o100600,
            "identity",
        )
        runner = json.loads(IDENTITY.read_text())
        expect(runner, name=NAME, labels=[NATIVE])
        require(int(runner["id"]) == 50, "wrong runner")
        receipts = IDENTITY.parent
        require(not (receipts / run).exists(), "already claimed")
        if mode == "push":
            require(
                (pin, run, backend, control) == ("b", "57583", "native", "clean"),
                "wrong push",
            )
            authorize = admit_push
            label = NATIVE
        else:
            authorize = partial(
                admit_dispatch, backend=backend, control=control, pin=pin
            )
            label = LABEL

        def send(method, body):
            return rpc(method, body, runner)

        info = send("Declare", dict(version="kg-full-1", labels=[label]))["runner"]
        expect(info, id=runner["id"], uuid=runner["uuid"], name=NAME, labels=[label])
        try:
            task = send("FetchTask", dict(tasksVersion=0)).get("task")
            require(task, "no assignment")
            if not deliver(task, {run}, send, receipts, authorize, perform):
                sys.exit(1)
        finally:
            if mode == "push":
                restored = send("Declare", dict(version="kg-full-1", labels=[LABEL]))[
                    "runner"
                ]
                expect(
                    restored,
                    id=runner["id"],
                    uuid=runner["uuid"],
                    name=NAME,
                    labels=[LABEL],
                )


if __name__ == "__main__":
    main()
