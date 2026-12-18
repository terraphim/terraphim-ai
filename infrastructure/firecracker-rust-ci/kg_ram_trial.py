"""Ephemeral Firecracker memory comparison for two public, secret-free KG pins.

No snapshot import, provider jobs, network or job-time provisioning. Restores
share guest kernel state; never use this for general-purpose CI.
"""

import argparse
import json
import os
from pathlib import Path
import re
import secrets
import socket
import tempfile
from time import monotonic

import kg_workspace as w
from kg_baked import baked_proof, debug
from kg_base import require, check_disk, disk_identity, sha
from kg_full import PINS
from kg_full_verify import ROOT_KEY, DEPS_KEY
from kg_ram_vm import VM
import kg_test_reads

FC = Path("/usr/local/bin/firecracker")
FC_SHA = "835bb33a7f4b75e924bc0635385951a55fbd4293964a956a6b4ad35345ce5419"
# SHA-256 over the sorted target-qualified native case lists (57561, 57583).
CASES = {
    "a": "95fff3694bffeec72674385ed8a19a9c6a898110605279eb2c95f051b20877ce",
    "b": "61325675822921562d6548386de225618993a70a60c39ffd93ea07341d50396f",
}
RAM = 2048
SIZES = {"work.ext4": w.WORK_MB, "source.ext4": 32}


def ms(start):
    return round(1000 * (monotonic() - start), 3)


def inputs(project):
    manifests = {
        str(p.relative_to(project)): sha(p) for p in project.rglob("Cargo.toml")
    }
    key = w.receipt_inputs(project, manifests, True)
    receipt = w.load_receipt(w.CACHE / f"verified-{key}.json", key)
    require(
        receipt["kernel"] == w.kernel_identity()
        and receipt["root"]["key"] == ROOT_KEY
        and receipt["deps"]["key"]
        == DEPS_KEY
        == w.dependency_key(receipt["root"]["sha256"], manifests),
        "unverified layers",
    )
    return baked_proof(w.CACHE, receipt)


def template(folder, binary=False):
    root = folder / "root.ext4"
    w.clone(w.CACHE / f"root-{ROOT_KEY}/disk.ext4", root)
    debug(folder, root, "dump /kg-workspace original")
    script = (folder / "original").read_text()
    require(script == (w.HERE / "kg-full.sh").read_text(), "workspace script drift")
    if binary:
        from kg_binary_trial import pretest_script

        script = pretest_script(script)
    script = kg_test_reads.install(folder, root, script, debug)
    debug(folder, root, "rm /kg-workspace", True)
    for name, body in [
        ("kg-workspace", script),
        ("kg-ram", (w.HERE / "kg-ram-init.sh").read_text()),
    ]:
        (folder / name).write_text(body)
        debug(folder, root, f"write {name} /{name}", True)
        debug(folder, root, f"set_inode_field /{name} mode 0100755", True)
        debug(folder, root, f"dump /{name} {name}.check")
        require(
            (folder / (name + ".check")).read_text() == body, "root readback mismatch"
        )
    check_disk(root)
    root.chmod(0o400)
    return root


def configure(folder, root):
    # Relative drive paths resolve in the new VMM's private working directory.
    cfg = w.guest_config(folder, root, *SIZES, "/kg-ram")
    data = json.loads(cfg.read_text())
    require(not data.get("network-interfaces"), "unexpected network")
    data["machine-config"] = dict(vcpu_count=4, mem_size_mib=RAM)
    data["drives"][1].update(cache_type="Writeback", io_engine="Sync")
    cfg.write_text(json.dumps(data))


def blank(folder):
    for name, size in SIZES.items():
        with (folder / name).open("xb") as file:
            file.truncate(size << 20)


def bindings(vm, folder, root):
    opened = {os.readlink(fd) for fd in Path(f"/proc/{vm.proc.pid}/fd").iterdir()}
    require(str(root) in opened, "unbound root")
    for name, size in SIZES.items():
        path = folder / name
        require(
            path.stat().st_size == size << 20 and str(path) in opened,
            "drive binding mismatch",
        )


def state(vm, expected):
    require(vm.api("GET", "/")["state"] == expected, "unexpected VMM state")


def resume(vm):
    vm.api("PATCH", "/vm", {"state": "Resumed"})
    state(vm, "Running")


def handshake(vm, seen):
    nonce = secrets.token_hex(16)
    require(nonce not in seen, "repeated challenge")
    vm.send(nonce)
    vm.until("KG_ACK " + nonce)
    seen.add(nonce)
    return nonce


def stop(vm):
    vm.send("stop")
    log = vm.until("KG_STOPPED")
    vm.finish()
    return log


def snapshot(folder, root, guard, seen):
    start = monotonic()
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        seed = Path(tmp)
        blank(seed)
        configure(seed, root)
        with VM(seed, guard) as vm:
            vm.until("KG_TEMPLATE_INIT")
            bindings(vm, seed, root)
            vm.send("warm")
            vm.until("KG_TEMPLATE_READY")
            ready = ms(start)
            guard()
            begin = monotonic()
            vm.api("PATCH", "/vm", {"state": "Paused"})
            state(vm, "Paused")
            vm.api(
                "PUT",
                "/snapshot/create",
                dict(
                    snapshot_type="Full",
                    snapshot_path=str(folder / "state"),
                    mem_file_path=str(folder / "ram"),
                ),
            )
            state(vm, "Paused")
            elapsed = ms(begin)
            resume(vm)
            handshake(vm, seen)
            stop(vm)
        require(
            all((seed / name).stat().st_blocks == 0 for name in SIZES),
            "placeholder write",
        )
    ram, state_file = folder / "ram", folder / "state"
    require(
        ram.stat().st_size == RAM << 20 and 0 < state_file.stat().st_size < 32 << 20,
        "snapshot size",
    )
    for file in (ram, state_file):
        file.chmod(0o400)
    guard()
    return dict(
        prewarm_ready_ms=ready,
        create_ms=elapsed,
        seed_ms=ms(start),
        allocated_bytes=sum(p.stat().st_blocks * 512 for p in (ram, state_file)),
        state_bytes=state_file.stat().st_size,
    )


def binary_budget(root_bytes, exclusive):
    # Charge the full writable disk even if every block diverges. Only the
    # blocks not shared with the immutable base are additional at capture.
    peak = ((RAM + sum(SIZES.values()) + 256) << 20) + root_bytes + exclusive
    require(
        0 < root_bytes <= w.ROOT_MB << 20 and 0 < exclusive and peak <= w.LIMIT,
        "binary checkpoint over budget",
    )
    return peak


def capture(vm, cwd, saved, result):
    start = monotonic()
    vm.api("PATCH", "/vm", {"state": "Paused"})
    state(vm, "Paused")
    live = cwd / "work.ext4"
    with live.open("rb") as file:
        os.fsync(file.fileno())
    # No sibling clone yet: shared extents belong to the baked base.
    header, row = w.command(
        "btrfs", "filesystem", "du", "-s", "--raw", live
    ).splitlines()
    total, exclusive, shared, path = row.split()
    require(
        header.split() == ["Total", "Exclusive", "Set", "shared", "Filename"]
        and path == str(live)
        and 0 <= int(shared) <= int(total)
        and 0 < int(exclusive) <= int(total) <= w.WORK_MB << 20,
        "invalid extent counters",
    )
    result["estimated_peak_bytes"] = binary_budget(
        (cwd.parent / "root.ext4").stat().st_blocks * 512, int(exclusive)
    )
    w.clone(live, saved)
    saved.chmod(0o400)
    with saved.open("rb") as file:
        os.fsync(file.fileno())
    resume(vm)
    # PID 1 is still waiting, with the work disk unmounted.
    check_disk(saved)
    result["capture_ms"] = ms(start)


def workload(vm, result, cwd, seed=None, replay=False):
    vm.send("job")
    vm.until("KG_READY")
    confirmations = []
    for phase in ("build", "quiesce", "resume", "test"):
        nonce = secrets.token_hex(16)
        start = monotonic()
        vm.send(f"{phase} {nonce}")
        vm.until(f"__FCCTL_DONE_{nonce}:0", timeout=90)
        result[phase + "_ms"] = ms(start)
        confirmations.append(f"KG_DONE {phase} 0")
        if phase == "quiesce" and seed is not None:
            capture(vm, cwd, seed, result)
    raw = stop(vm)
    confirmations.append("KG_DONE stop 0")
    log = "\n".join(
        [*("KG_SERIAL " + line for line in raw.splitlines()), *confirmations]
    )
    result.update(w.evidence(log, False, full=True, precompiled=replay))
    require(
        set(re.findall(r"\bChecking ([\w-]+)", log)) <= set(w.MEMBERS),
        "dependency check drift",
    )
    phases = re.findall(
        r"^KG_STATE phase=(\w+) boot=([a-f0-9-]{36}) previous=(\w+)$", raw, re.M
    )
    require(
        len({boot for _, boot, _ in phases}) == 1
        and [(phase, prev) for phase, _, prev in phases]
        == [
            ("build", "none"),
            ("quiesce", "build"),
            ("resume", "quiesce"),
            ("test", "resume"),
        ],
        "unexpected guest transitions",
    )
    exes = re.findall(r"^KG_SERIAL +Running .*?/([\w-]+-[0-9a-f]+)\)$", log, re.M)
    if replay or seed is not None:
        built = re.findall(r"Executable .*?\((?:[^()]+/)?([\w-]+-[a-f0-9]+)\)", log)
        require(sorted(built) == sorted(exes), "pre-test harness mismatch")
        result["harnesses"] = sorted(exes)
    result["reads"] = kg_test_reads.read_windows(log, exes)


def run(
    folder, root, guard, seen, project=None, restore=True, *, seed=None, binary=None
):
    start = monotonic()
    with tempfile.TemporaryDirectory(dir=folder) as tmp:
        cwd = Path(tmp)
        if project is None:
            blank(cwd)
        else:
            w.clone(binary or w.CACHE / f"deps-{DEPS_KEY}/disk.ext4", cwd / "work.ext4")
            w.image(project, cwd / "source.ext4", 32)
        if not restore:
            configure(cwd, root)
        result = dict(restore=restore, prepare_ms=ms(start))
        launch = monotonic()
        with VM(cwd, guard, boot=not restore) as vm:
            if restore:
                begin = monotonic()
                vm.api(
                    "PUT",
                    "/snapshot/load",
                    dict(
                        snapshot_path=str(folder / "state"),
                        mem_backend=dict(
                            backend_type="File", backend_path=str(folder / "ram")
                        ),
                        enable_diff_snapshots=False,
                        resume_vm=False,
                    ),
                )
                state(vm, "Paused")
                result["load_ms"] = ms(begin)
                bindings(vm, cwd, root)
                resume(vm)
            else:
                vm.until("KG_TEMPLATE_INIT")
                bindings(vm, cwd, root)
                vm.send("cold")
                vm.until("KG_TEMPLATE_READY")
            result["challenge"] = handshake(vm, seen)
            result["ready_ms"] = ms(launch)
            if project is None:
                stop(vm)
            else:
                workload(vm, result, cwd, seed, binary is not None)
        result["vm_ms"] = ms(launch)
        if project is not None:
            check_disk(cwd / "work.ext4")
    result["elapsed_ms"] = ms(start)
    guard()
    return result


def trial(jobs, reverse, binary=False):
    from kg_compare import usage

    baseline = usage()

    def guard():
        w.admit(usage(), w.LIMIT, baseline)

    guard()
    require(
        (RAM + w.ROOT_MB + sum(SIZES.values()) + 256) << 20 <= w.LIMIT,
        "peak above admission",
    )
    require(
        w.CACHE.resolve() == w.CACHE
        and w.CACHE.stat().st_uid == os.getuid()
        and w.CACHE.stat().st_mode == 0o40700,
        "unsafe cache",
    )
    require(sha(FC) == FC_SHA, "Firecracker changed")
    with tempfile.TemporaryDirectory(dir=w.CACHE) as tmp:
        folder = Path(tmp)
        projects = {}
        for pin, (_, revision) in PINS.items():
            projects[pin] = folder / pin
            w.checkout(revision, projects[pin])
        proof = inputs(projects["a"])
        require(proof == inputs(projects["b"]), "pin mismatch")
        start = monotonic()
        root = template(folder, binary)
        result = dict(
            baked=proof, root_ms=ms(start), ram_mib=RAM, fc=FC_SHA, smoke=[], legs=[]
        )
        seen = set()
        result.update(snapshot(folder, root, guard, seen))

        def identity():
            return [
                disk_identity(file) for file in (root, folder / "state", folder / "ram")
            ]

        saved = identity()

        def verify(pin):
            guard()
            require(
                identity() == saved and inputs(projects[pin]) == proof,
                "template or base drift",
            )

        for _ in range(2):
            verify("a")
            result["smoke"].append(run(folder, root, guard, seen))
        if binary:
            verify("a")
            disk = folder / "pretest.ext4"
            project = projects["a"]
            seed = run(folder, root, guard, seen, project, False, seed=disk)
            require(w.fingerprint(seed["cases"]) == CASES["a"], "unexpected seed cases")
            result["binary_seed"] = seed
            proof_disk = disk_identity(disk)
            for restore in (reverse, not reverse, not reverse, reverse):
                verify("a")
                require(disk_identity(disk) == proof_disk, "binary identity drift")
                leg = run(folder, root, guard, seen, project, restore, binary=disk)
                require(
                    leg["cases"] == seed["cases"]
                    and leg["harnesses"] == seed["harnesses"]
                    and disk_identity(disk) == proof_disk,
                    "binary replay drift",
                )
                result["legs"].append(dict(pin="a", sha=PINS["a"][1], **leg))
        elif jobs:
            for pin, project in projects.items():
                first = (pin == "b") != reverse
                for restore in (first, not first):
                    verify(pin)
                    leg = run(folder, root, guard, seen, project, restore)
                    require(
                        w.fingerprint(leg["cases"]) == CASES[pin],
                        "native test inventory drift",
                    )
                    result["legs"].append(dict(pin=pin, sha=PINS[pin][1], **leg))
        verify("b")
    guard()
    require(not folder.exists(), "scratch left")
    return dict(cleanup=True, **result)


def main():
    args = argparse.ArgumentParser(description=__doc__)
    modes = args.add_mutually_exclusive_group()
    modes.add_argument("--jobs", action="store_true")
    modes.add_argument("--binary", action="store_true")
    args.add_argument("--reverse", action="store_true")
    flags = args.parse_args()
    # Require a transient systemd service so the VMM dies with the controller.
    require(
        re.fullmatch(
            r"0::/user.slice/[^\n]+/run-p[0-9]+-i[0-9]+\.service",
            Path("/proc/self/cgroup").read_text().strip(),
        ),
        "use systemd-run --user",
    )
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(HOME=str(w.HOME), PATH="/usr/bin", LC_ALL="C")
    w.check_mount(
        socket.gethostname(),
        os.getuid(),
        w.command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", w.HOME),
    )
    lock = w.HOME / ".terraphim-checkpoint-probe.json"
    require(lock.is_file(), "missing lock")
    with w.status_lock(lock):
        print(json.dumps(trial(flags.jobs, flags.reverse, flags.binary)))


if __name__ == "__main__":
    main()
