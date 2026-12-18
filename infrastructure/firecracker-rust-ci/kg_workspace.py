"""Operator-seeded, offline KG workspace. Only an approved local Git object may run."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tempfile
import time

from checkpoint_preflight import (
    admit,
    check_mount,
    command,
    parse_usage,
    status_lock,
    write_status,
)
from kg_base import (
    HERE,
    HOME,
    KERNEL,
    KERNEL_SHA,
    LIMIT,
    base_files,
    build_root,
    cached_disk,
    disk_identity,
    guest_config,
    image,
    require,
    sha,
)
from kg_recovery import clone
from kg_runner import stop_group
from kg_vendor import vendor

CACHE = HOME / ".terraphim-kg-workspace"
LOCK = "7600e84d9de9df21b5b377f961bb2ee0d7a157ff64c29aaebbc1892d0d00b7b7"
MEMBERS = ("terraphim_kg_agents", "terraphim_kg_linter", "terraphim_codebase_eval")
ROOT_MB, WORK_MB = 1536, 4096


def fingerprint(obj):
    return hashlib.sha256(json.dumps(obj, sort_keys=True).encode()).hexdigest()


def checkout(revision, dest):
    require(re.fullmatch("[0-9a-f]{40}", revision), "expected full SHA")
    repo = HERE / "revision"

    def git(*args):
        return subprocess.check_output(
            ["/usr/bin/git", "--no-replace-objects", "-C", repo, *args],
            env={
                "PATH": "/usr/bin",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_ALLOW_PROTOCOL": "",
                "GIT_NO_LAZY_FETCH": "1",
            },
            timeout=15,
        )

    require(git("cat-file", "-t", revision).strip() == b"commit", "missing commit")
    total = 0
    for entry in git("ls-tree", "-rz", revision).split(b"\0")[:-1]:
        header, raw = entry.split(b"\t", 1)
        mode, kind, oid = header.split()
        path = raw.decode("utf8")
        require(
            mode == b"100644"
            and kind == b"blob"
            and all(part not in ("", ".", "..", ".git") for part in path.split("/")),
            "unexpected source entry",
        )
        blob = git("cat-file", "blob", oid.decode())
        total += len(blob)
        require(total < 8 << 20, "source too large")
        out = dest / path
        out.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        with out.open("xb") as f:
            f.write(blob)
    require(
        sha(HERE / "Cargo.lock") == LOCK and not (dest / "Cargo.lock").exists(),
        "lock drift",
    )
    shutil.copyfile(HERE / "Cargo.lock", dest / "Cargo.lock")
    require(sha(dest / "Cargo.lock") == LOCK, "lock changed")


def root_files(full=False):
    tool = Path(
        subprocess.check_output(["rustup", "which", "rustc"], text=True).strip()
    ).parent.parent
    files = base_files(tool)
    files["/kg-init"] = HERE / "kg-session.sh"
    files["/kg-workspace"] = HERE / "kg-workspace.sh"
    if full:
        files["/kg-workspace"] = HERE / "kg-full.sh"
        files["/rust/bin/rustdoc"] = tool / "bin/rustdoc"
    gcc = Path(command("gcc", "-print-file-name=cc1"))
    for name in ("cargo-fmt", "cargo-clippy", "clippy-driver"):
        files["/rust/bin/" + name] = tool / "bin" / name
    tools = ["as", "ar", "ranlib", "rm"]
    if full:
        tools.append("rg")  # terraphim_automata::LogseqService spawns ripgrep
    for path in [gcc, *(Path("/usr/bin") / x for x in tools)]:
        files[str(path)] = path
        for lib in re.findall(r"(/usr/lib/[^\s]+)\s+\(", command("ldd", path)):
            files[lib] = Path(lib)
    headers = command("pacman", "-Qlq", "linux-api-headers", "glibc").splitlines()
    for path in [
        *(Path(x) for x in headers if x.startswith("/usr/include/")),
        *(gcc.parent / "include").rglob("*"),
    ]:
        if path.is_file():
            files[str(path)] = path
    return files


def seed(project, tree):
    vendor(project, tree)
    (tree / "cargo").mkdir()
    (tree / "config.toml").rename(tree / "cargo/config.toml")
    target = tree / "project"
    target.mkdir()
    for file in ("Cargo.toml", "Cargo.lock", "README.md"):
        shutil.copyfile(project / file, target / file)
    for name in MEMBERS:
        rel = Path("crates") / name
        (target / rel / "src").mkdir(parents=True)
        shutil.copyfile(project / rel / "Cargo.toml", target / rel / "Cargo.toml")
        (target / rel / "src/lib.rs").write_text("// dependency seed only\n")
        if (project / rel / "src/main.rs").exists():
            (target / rel / "src/main.rs").write_text("fn main() {}\n")


def drive(cwd, root, source, warm, guard):
    return evidence(serial_run(cwd, root, source, warm, guard, CACHE), warm)


class GuestFailure(RuntimeError):
    def __init__(self, code, log):
        super().__init__(f"guest failed: {code}")
        self.code, self.log = code, log


def machine_config(vcpus=4):
    require(type(vcpus) is int and vcpus in (2, 4), "unsupported vCPU count")
    return dict(vcpu_count=vcpus, mem_size_mib=4096)


def serial_run(
    cwd,
    root,
    source,
    warm,
    guard,
    diagnostics,
    *,
    timeout=760,
    vcpus=4,
    profile_sha=None,
    metrics=False,
    cache_source=None,
):
    cfg = guest_config(cwd, root, cwd / "live.ext4", source, "/kg-init")
    data = json.loads(cfg.read_text())
    require(not data.get("network-interfaces"), "guest must be offline")
    data["machine-config"].update(machine_config(vcpus))
    data["drives"][1].update(cache_type="Writeback", io_engine="Sync")
    if metrics:
        require(profile_sha is not None and not warm, "metrics require pinned driver")
        path = cwd / "metrics.jsonl"
        path.touch(mode=0o600, exist_ok=False)
        data["metrics"] = {"metrics_path": str(path)}
    if cache_source is not None:
        require(
            metrics and cache_source == cwd.parent / "checkpoint.ext4",
            "unexpected cache source",
        )
        disk_identity(cache_source)
        data["drives"].append(
            dict(
                drive_id="d3",
                path_on_host=str(cache_source),
                is_root_device=False,
                is_read_only=True,
            )
        )
    cfg.write_text(json.dumps(data))
    args = [HERE / "kg_workspace", *(["warm"] if warm else [])]
    if profile_sha is not None:
        # A diagnostic executable is a separate operator pin, not the driver
        # attested by the immutable base receipt. Never provision from it.
        binary = HERE / "kg_workspace_profile"
        info = binary.lstat()
        require(
            not warm
            and info.st_uid == os.getuid()
            and info.st_mode == 0o100700
            and info.st_nlink == 1
            and sha(binary) == profile_sha,
            "unverified diagnostic driver",
        )
        args = [binary, "metrics" if metrics else "profile"]
    deadline = time.monotonic() + (1050 if warm else timeout)
    with (cwd / "serial.log").open("xb") as log:
        proc = subprocess.Popen(
            args,
            cwd=cwd,
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=subprocess.STDOUT,
            env={"PATH": "/usr/bin"},
            start_new_session=True,
        )
        try:
            while proc.poll() is None:
                guard()
                require(time.monotonic() < deadline, "driver deadline")
                try:
                    proc.wait(timeout=8)
                except subprocess.TimeoutExpired:
                    continue
        finally:
            stop_group(proc)
    require((cwd / "serial.log").stat().st_size <= 16 << 20, "excessive serial output")
    log = (cwd / "serial.log").read_text(errors="replace")
    if proc.returncode:
        # Bounded operator-only diagnostics. Never include the raw log in Gitea or the status JSON.
        (diagnostics / "last-failure.log").write_text(log[-65536:])
        raise GuestFailure(proc.returncode, log)
    return log


def phase_times(log):
    """Only the driver can emit unprefixed timing records after a clean stop."""
    phases = "boot build quiesce pause live_fsync clone saved_fsync unpause saved_check resume test shutdown live_check".split()
    lines = log.splitlines()
    # e2fsck writes a version banner to stderr after the stop marker.
    stop = lines.index("KG_DONE stop 0")
    rows = [line for line in lines if line.startswith("KG_TIMING")]
    require(
        len(rows) == len(phases) and lines.index(rows[0]) > stop,
        "incomplete phase timings",
    )
    result = {}
    for name, row in zip(phases, rows, strict=True):
        m = re.fullmatch(rf"KG_TIMING {name} ([0-9]{{1,10}})", row)
        require(m, "invalid phase timing")
        result[name] = int(m[1])
    return result


def profile_records(log):
    phases = phase_times(log)
    result = {"phase_us": phases}
    lines = log.splitlines()
    rows = [line for line in lines if line.startswith("KG_READ_BYTES")]
    if not rows:  # Timing-only R6 driver.
        return result
    names = ("saved_check", "vmm_reap", "live_check", "driver_residual")
    require(
        len(rows) == len(names)
        and lines.index(rows[0])
        > max(i for i, line in enumerate(lines) if line.startswith("KG_TIMING"))
        and not any(line.startswith("KG_RESTORE") for line in lines),
        "invalid read attribution",
    )
    reads = {}
    for name, row in zip(names, rows, strict=True):
        match = re.fullmatch(rf"KG_READ_BYTES {name} ([0-9]{{1,20}})", row)
        require(match and int(match[1]) < 2**64, "invalid read counter")
        reads[name] = int(match[1])
    result["driver_read_bytes"] = reads
    return result


def evidence(log, warm, *, full=False, precompiled=False):
    # The driver prefixes guest output with KG_SERIAL. Only unprefixed driver
    # records can attest a successful transition or a stopped-disk restore.
    phases = re.findall(r"^KG_DONE (\w+) (\d+)$", log, re.M)
    expected = (
        ["warm", "stop"] if warm else ["build", "quiesce", "resume", "test", "stop"]
    )
    require(phases == [(x, "0") for x in expected], "invalid phase confirmations")
    compiled = set(re.findall(r"Compiling ([\w-]+)", log))
    if warm:
        require(len(compiled) > 3, "empty dependency layer")
        return {"compiled": len(compiled)}
    if precompiled:
        require(
            full and not re.search(r"\b(?:Compiling|Checking) ", log),
            "unexpected recompilation",
        )
    else:
        require(compiled == set(MEMBERS), "missing member or dependency recompiled")
    restores = re.findall(r"^KG_RESTORE .*", log, re.M)
    require(restores in ([], ["KG_RESTORE test transport_loss"]), "invalid restore")
    if full:
        from kg_suite import suite

        require(re.search(r"^KG_SERIAL rustdoc \d+\.", log, re.M), "missing rustdoc")
        require(re.search(r"^KG_SERIAL ripgrep \d+\.", log, re.M), "missing ripgrep")
        require(
            re.findall(r"^KG_SERIAL KG_CHECK_OK (\d+)$", log, re.M)
            == ["0", "1", "2", "3"],
            "missing command confirmations",
        )
        return dict(
            **suite(log),
            restores=len(restores),
            phases=expected,
            compiled=sorted(compiled),
        )
    counts = re.findall(r"test result: ok\. (\d+) passed; 0 failed;", log)
    require(len(counts) == 3 and sum(map(int, counts)) > 0, "missing workspace results")
    return dict(
        tests=sum(map(int, counts)),
        restores=len(restores),
        phases=expected,
        compiled=sorted(compiled),
    )


def private_json(path):
    info = path.lstat()
    require(
        stat.S_ISREG(info.st_mode)
        and stat.S_IMODE(info.st_mode) == 0o600
        and info.st_nlink == 1
        and info.st_uid == os.getuid()
        and 0 < info.st_size <= 8192,
        "unsafe cache record",
    )
    raw = path.read_bytes()
    doc = json.loads(raw)
    require(isinstance(doc, dict), "invalid cache record")
    return doc, hashlib.sha256(raw).hexdigest()


def layer_proof(cache, name, key, mb):
    require(
        name in ("root", "deps")
        and isinstance(key, str)
        and re.fullmatch("[0-9a-f]{64}", key),
        "invalid layer key",
    )
    folder = cache / f"{name}-{key}"
    info = folder.lstat()
    require(
        stat.S_ISDIR(info.st_mode)
        and stat.S_IMODE(info.st_mode) == 0o700
        and info.st_uid == os.getuid(),
        "unsafe layer directory",
    )
    meta, digest = private_json(folder / "manifest.json")
    identity = disk_identity(folder / "disk.ext4")
    require(
        meta.get("key") == key
        and meta.get("size_mib") == mb
        and identity[2] == mb << 20
        and isinstance(meta.get("sha256"), str)
        and re.fullmatch("[0-9a-f]{64}", meta["sha256"]),
        "invalid cache manifest",
    )
    return dict(
        key=key, sha256=meta["sha256"], manifest=digest, identity=list(identity)
    )


def load_receipt(path, inputs):
    receipt, _ = private_json(path)
    require(
        receipt.get("schema") == "kg-cache-v1"
        and receipt.get("inputs") == inputs
        and isinstance(receipt.get("kernel"), list)
        and len(receipt["kernel"]) == 4,
        "invalid workspace receipt",
    )
    for name, mb in (("root", ROOT_MB), ("deps", WORK_MB)):
        layer = receipt.get(name)
        require(
            isinstance(layer, dict)
            and layer == layer_proof(path.parent, name, layer.get("key"), mb),
            "cache changed; operator verification required",
        )
    return receipt


def kernel_identity():
    info = KERNEL.lstat()
    require(
        stat.S_ISREG(info.st_mode)
        and info.st_uid == os.getuid()
        and not info.st_mode & 0o022,
        "unsafe kernel",
    )
    return [info.st_dev, info.st_ino, info.st_size, info.st_ctime_ns]


def dependency_key(root_sha, manifests):
    return fingerprint(
        [KERNEL_SHA, root_sha, LOCK, manifests, sha(HERE / "kg_vendor.py"), 1]
    )


def provision_layer(name, key, mb, build):
    # Check the original manifest and disk identity across the expensive digest.
    directory = f"{name}-{key}"
    previous = (
        layer_proof(CACHE, name, key, mb) if (CACHE / directory).exists() else None
    )
    disk, meta, hit = cached_disk(directory, key, mb, build, cache=CACHE)
    proof = layer_proof(CACHE, name, key, mb)
    require(
        (not hit or previous == proof) and proof["sha256"] == meta["sha256"],
        "layer changed during verification",
    )
    return disk, proof, hit


def receipt_inputs(project, manifests, full):
    return fingerprint(
        [
            dependency_key("", manifests),
            [
                (project / "crates" / member / "src/main.rs").is_file()
                for member in MEMBERS
            ],
            sha(HERE / "kg-session.sh"),
            sha(HERE / ("kg-full.sh" if full else "kg-workspace.sh")),
            sha(HERE / "kg_workspace"),
        ]
    )


def execute(
    revision,
    warm,
    report,
    *,
    full=False,
    prepare=None,
    vcpus=4,
    profile_sha=None,
    binary_trial=False,
    trial_mode="binary",
    audit=False,
):
    if audit:
        require(
            full
            and not warm
            and prepare is None
            and profile_sha is None
            and not binary_trial,
            "invalid audit mode",
        )
    if binary_trial:
        require(profile_sha is not None, "binary trial requires a pinned profile")
    if profile_sha is not None:
        require(
            full
            and not warm
            and prepare is None
            and vcpus == 4
            and re.fullmatch(r"[0-9a-f]{64}", profile_sha),
            "invalid diagnostic plan",
        )
    require(
        vcpus == 4 or (full and not warm), "vCPU trial requires offline full replay"
    )

    def usage():
        return parse_usage(command("btrfs", "filesystem", "usage", "-b", "/home"))

    baseline = usage()

    def guard():
        admit(usage(), LIMIT, baseline)

    guard()
    CACHE.mkdir(mode=0o700, exist_ok=True)
    require(
        CACHE.resolve() == CACHE
        and CACHE.stat().st_uid == os.getuid()
        and CACHE.stat().st_mode & 0o077 == 0,
        "unsafe cache",
    )
    kernel = kernel_identity()
    failed = None
    with tempfile.TemporaryDirectory(dir=CACHE) as folder:
        cwd = Path(folder)
        project = cwd / "src"
        checkout(revision, project)
        if prepare is not None:
            prepare(project)
        manifests = {
            str(p.relative_to(project)): sha(p) for p in project.rglob("Cargo.toml")
        }
        started = time.monotonic()
        inputs = receipt_inputs(project, manifests, full)
        path = CACHE / f"verified-{inputs}.json"
        if warm:
            # Host compiler/headers are provisioning inputs, not runtime dependencies.
            require(
                sha(KERNEL) == KERNEL_SHA and kernel_identity() == kernel,
                "kernel mismatch",
            )
            files = root_files(full)
            root_key = fingerprint({k: sha(v) for k, v in files.items()})
            root, root_proof, report["root_hit"] = provision_layer(
                "root",
                root_key,
                ROOT_MB,
                lambda tmp, disk: build_root(files, tmp / "root", disk, ROOT_MB),
            )
        else:
            receipt = load_receipt(path, inputs)
            require(
                receipt["kernel"] == kernel,
                "kernel changed; operator verification required",
            )
            root_proof = receipt["root"]
            root_key = root_proof["key"]
            root = CACHE / f"root-{root_key}/disk.ext4"
            report.update(root_hit=True, deps_hit=True)
        key = dependency_key(root_proof["sha256"], manifests)
        if not warm:
            require(receipt["deps"]["key"] == key, "dependency key changed")
        if full:
            from kg_baked import baked_proof

            if not warm:
                report["baked"] = baked_proof(CACHE, receipt, provision=audit)
        report.update(
            dependency_key=key,
            root_key=root_key,
            validation_ms=round((time.monotonic() - started) * 1000, 3),
        )
        guard()
        if audit:
            require(
                load_receipt(path, inputs) == receipt and kernel_identity() == kernel,
                "cache changed during audit",
            )
            report.update(status="verified")
            return
        source = cwd / "source.ext4"
        image(project, source, 32)

        def populate(tmp, disk):
            tree = tmp / "seed"
            seed(project, tree)
            guard()
            image(tree, tmp / "live.ext4", WORK_MB)
            shutil.rmtree(tree)
            stats = drive(tmp, root, source, True, guard)
            (tmp / "live.ext4").rename(disk)
            return stats

        if warm:
            deps, deps_proof, report["deps_hit"] = provision_layer(
                "deps", key, WORK_MB, populate
            )
            receipt = dict(
                schema="kg-cache-v1",
                inputs=inputs,
                root=root_proof,
                deps=deps_proof,
                kernel=kernel,
            )
        else:
            deps = CACHE / f"deps-{key}/disk.ext4"
            guard()
            clone(deps, cwd / "live.ext4")
            require(
                load_receipt(path, inputs) == receipt and kernel_identity() == kernel,
                "cache changed before boot",
            )
            before_vm = time.monotonic()
            if full:
                try:
                    driver = serial_run
                    if binary_trial:
                        from functools import partial
                        from kg_binary_trial import run

                        driver = partial(
                            run, report=report, revision=revision, mode=trial_mode
                        )
                    log = driver(
                        cwd,
                        root,
                        source,
                        False,
                        guard,
                        CACHE,
                        timeout=240,
                        vcpus=vcpus,
                        profile_sha=profile_sha,
                    )
                    report.update(evidence(log, False, full=True))
                    if profile_sha is not None:
                        report.update(
                            profile_driver_sha256=profile_sha, **profile_records(log)
                        )
                except GuestFailure as exc:
                    failed = exc
            else:
                report.update(drive(cwd, root, source, False, guard))
            report["vm_seconds"] = round(time.monotonic() - before_vm, 3)
    require(
        not cwd.exists()
        and kernel_identity() == kernel
        and layer_proof(CACHE, "root", root_key, ROOT_MB) == receipt["root"]
        and layer_proof(CACHE, "deps", key, WORK_MB) == receipt["deps"],
        "base changed",
    )
    guard()
    if failed is not None:
        report.update(cleanup=True, status="failed")
        raise failed
    if warm:
        if full:
            report["baked"] = baked_proof(CACHE, receipt, provision=True)
        # Only the operator path may publish. A job must never adopt changed bytes.
        with tempfile.TemporaryDirectory(dir=CACHE) as temp:
            pending = Path(temp) / "verified.json"
            pending.write_text(json.dumps(receipt))
            pending.replace(path)
    report.update(cleanup=True, status="passed")


def main():
    import socket

    os.umask(0o077)
    os.environ.clear()
    os.environ.update(
        HOME=str(HOME), PATH=f"{HOME}/.local/bin:{HOME}/.cargo/bin:/usr/bin", LC_ALL="C"
    )
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HOME),
    )
    _, mode, revision = sys.argv
    require(
        mode in ("warm", "run", "warm-full", "run-full", "audit-full")
        and re.fullmatch("[a-f0-9]{40}", revision),
        "usage: warm|run|warm-full|run-full|audit-full SHA",
    )
    with status_lock(HOME / ".terraphim-checkpoint-probe.json") as lock:
        t = time.monotonic()
        result = dict(
            project="terraphim-kg-agents",
            sha=revision,
            mode=mode,
            status="running",
            started_unix=int(time.time()),
        )
        if mode == "audit-full":
            execute(revision, False, result, full=True, audit=True)
            print(json.dumps(result))
            return
        write_status(lock, result)
        try:
            execute(
                revision, mode.startswith("warm"), result, full=mode.endswith("-full")
            )
        except BaseException as e:
            result.update(status="failed", error=type(e).__name__)
            raise
        finally:
            result["seconds"] = round(time.monotonic() - t, 3)
            print(json.dumps(write_status(lock, result)))


if __name__ == "__main__":
    main()
