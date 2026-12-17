"""Operator-seeded, offline KG workspace. Only an approved local Git object may run."""

import hashlib
import json
import os
from pathlib import Path
import re
import shutil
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


def root_files():
    tool = Path(
        subprocess.check_output(["rustup", "which", "rustc"], text=True).strip()
    ).parent.parent
    files = base_files(tool)
    files["/kg-init"] = HERE / "kg-session.sh"
    files["/kg-workspace"] = HERE / "kg-workspace.sh"
    gcc = Path(command("gcc", "-print-file-name=cc1"))
    for name in ("cargo-fmt", "cargo-clippy", "clippy-driver"):
        files["/rust/bin/" + name] = tool / "bin" / name
    for path in [gcc, *(Path("/usr/bin") / x for x in ("as", "ar", "ranlib", "rm"))]:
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


def serial_run(cwd, root, source, warm, guard, diagnostics):
    cfg = guest_config(cwd, root, cwd / "live.ext4", source, "/kg-init")
    data = json.loads(cfg.read_text())
    require(not data.get("network-interfaces"), "guest must be offline")
    data["machine-config"].update(vcpu_count=4, mem_size_mib=4096)
    data["drives"][1].update(cache_type="Writeback", io_engine="Sync")
    cfg.write_text(json.dumps(data))
    deadline = time.monotonic() + (1050 if warm else 760)
    with (cwd / "serial.log").open("xb") as log:
        proc = subprocess.Popen(
            [HERE / "kg_workspace", *(["warm"] if warm else [])],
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
        raise RuntimeError(f"guest failed: {proc.returncode}")
    return log


def evidence(log, warm):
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
    require(compiled == set(MEMBERS), "missing member or dependency recompiled")
    restores = re.findall(r"^KG_RESTORE .*", log, re.M)
    require(restores in ([], ["KG_RESTORE test transport_loss"]), "invalid restore")
    counts = re.findall(r"test result: ok\. (\d+) passed; 0 failed;", log)
    require(len(counts) == 3 and sum(map(int, counts)) > 0, "missing workspace results")
    return dict(
        tests=sum(map(int, counts)),
        restores=len(restores),
        phases=expected,
        compiled=sorted(compiled),
    )


def execute(revision, warm, report):
    def usage():
        return parse_usage(command("btrfs", "filesystem", "usage", "-b", "/home"))

    baseline = usage()

    def guard():
        admit(usage(), LIMIT, baseline)

    guard()
    require(sha(KERNEL) == KERNEL_SHA, "kernel mismatch")
    CACHE.mkdir(mode=0o700, exist_ok=True)
    require(
        CACHE.resolve() == CACHE
        and CACHE.stat().st_uid == os.getuid()
        and CACHE.stat().st_mode & 0o077 == 0,
        "unsafe cache",
    )

    def layer(name, key, mb, build):
        directory = f"{name}-{key}"
        if not warm:
            require(
                (CACHE / directory / "manifest.json").is_file(),
                "operator must warm this layer",
            )
        return cached_disk(directory, key, mb, build, cache=CACHE)

    files = root_files()
    root_key = fingerprint({k: sha(v) for k, v in files.items()})
    root, meta, report["root_hit"] = layer(
        "root",
        root_key,
        ROOT_MB,
        lambda tmp, disk: build_root(files, tmp / "root", disk, ROOT_MB),
    )
    guard()
    root_id = disk_identity(root)
    with tempfile.TemporaryDirectory(dir=CACHE) as folder:
        cwd = Path(folder)
        project = cwd / "src"
        checkout(revision, project)
        manifests = {
            str(p.relative_to(project)): sha(p) for p in project.rglob("Cargo.toml")
        }
        key = fingerprint(
            [KERNEL_SHA, meta["sha256"], LOCK, manifests, sha(HERE / "kg_vendor.py"), 1]
        )
        report.update(dependency_key=key, root_key=root_key)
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

        deps, _, report["deps_hit"] = layer("deps", key, WORK_MB, populate)
        deps_id = disk_identity(deps)
        guard()
        if not warm:
            clone(deps, cwd / "live.ext4")
            report.update(drive(cwd, root, source, False, guard))
    require(
        not cwd.exists()
        and disk_identity(root) == root_id
        and disk_identity(deps) == deps_id,
        "base changed",
    )
    guard()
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
        mode in ("warm", "run") and re.fullmatch("[a-f0-9]{40}", revision),
        "usage: warm|run SHA",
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
        write_status(lock, result)
        try:
            execute(revision, mode == "warm", result)
        except BaseException as e:
            result.update(status="failed", error=type(e).__name__)
            raise
        finally:
            result["seconds"] = round(time.monotonic() - t, 3)
            print(json.dumps(write_status(lock, result)))


if __name__ == "__main__":
    main()
