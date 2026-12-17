"""Build once, then boot isolated offline kg-agents tests on linux-laptop-gpu."""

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
import tomllib

from checkpoint_preflight import (
    GiB,
    MiB,
    admit,
    check_mount,
    command,
    parse_usage,
    status_lock,
    write_status,
)

HERE = Path(__file__).resolve().parent
HOME = Path.home().resolve()
PROJECT = HOME / "projects/terraphim/terraphim-kg-agents"
KERNEL = (
    HOME
    / "projects/terraphim/wt-fc/firecracker-rust-ci/firecracker-ci-artifacts/vmlinux-5.10.225"
)
KERNEL_SHA = "14e25497df87b5c69a32231749bb694bb025164728e5d7ab5ec88793a7929ca6"
CACHE = HOME / ".terraphim-kg-base"
CRATE = "terraphim_codebase_eval"
MEMBER = Path("crates") / CRATE
INDEX = "index.crates.io-1949cf8c6b5b557f"
TARGET = "x86_64-unknown-linux-gnu"
ROOT_MB, DEPS_MB = 1280, 768
LIMIT = 8 * GiB
RUST_CONFIG = '[build]\nrustflags = ["-C", "link-arg=-fno-use-linker-plugin"]\n'


def sha(path):
    if sys.platform == "linux" and path.stat().st_size >= 16 * MiB:
        return subprocess.check_output(
            ["/usr/bin/sha256sum", path], text=True, timeout=90
        ).split()[0]
    with path.open("rb") as f:
        return hashlib.file_digest(f, "sha256").hexdigest()


def require(condition, message):
    if not condition:
        raise ValueError(message)


def closure(packages):
    pending = [CRATE]
    result = {}
    while pending:
        ref = pending.pop().split()
        (pkg,) = [
            p
            for p in packages
            if p["name"] == ref[0] and (len(ref) == 1 or p["version"] == ref[1])
        ]
        key = (pkg["name"], pkg["version"])
        if key in result:
            continue
        result[key] = pkg
        pending.extend(pkg.get("dependencies", []))
    return result


def run(*args, **kwargs):
    subprocess.run(args, check=True, timeout=90, **kwargs)


def image(tree, path, mb):
    with path.open("xb") as f:
        f.truncate(mb * MiB)
    run(
        "/usr/bin/mkfs.ext4",
        "-q",
        "-F",
        "-m",
        "0",
        "-O",
        "^orphan_file",
        "-d",
        tree,
        path,
    )
    check_disk(path)


def check_disk(path):
    run("/usr/bin/e2fsck", "-fn", path, stdout=subprocess.DEVNULL)


def base_files(toolchain):
    # Allowlist binaries and runtime libraries; never copy a host home or Cargo config.
    files = {}
    gcc = Path(command("gcc", "-print-file-name=crtbegin.o")).parent
    binaries = [
        Path("/usr/bin") / name
        for name in ("bash", "mount", "umount", "sync", "cp", "gcc", "ld")
    ]
    binaries += [gcc / "collect2", gcc / "liblto_plugin.so"]
    for path in binaries + [
        toolchain / "bin" / name for name in ("rustc", "cargo", "rustfmt")
    ]:
        for lib in re.findall(r"(/usr/lib/[^\s]+)\s+\(", command("ldd", path)):
            files[lib] = Path(lib)
    for path in binaries + list(gcc.glob("crt*.o")) + list(gcc.glob("libgcc*")):
        files[str(path)] = path
    for name in (
        "ld-linux-x86-64.so.2",
        "libc.so",
        "libc_nonshared.a",
        "libm.so",
        "libmvec.so.1",
        "libdl.a",
        "librt.a",
        "libpthread.a",
        "libutil.a",
        "libresolv.so",
        "Scrt1.o",
        "crt1.o",
        "crti.o",
        "crtn.o",
    ):
        files["/usr/lib/" + name] = Path("/usr/lib") / name
    for pattern in (
        "bin/rustc",
        "bin/cargo",
        "bin/rustfmt",
        "lib/librustc_driver*.so",
        "lib/libLLVM.so.*",
        f"lib/rustlib/{TARGET}/lib/*",
        f"lib/rustlib/{TARGET}/bin/rust-lld",
        f"lib/rustlib/{TARGET}/bin/gcc-ld/ld.lld",
    ):
        for path in toolchain.glob(pattern):
            if path.is_file():
                files["/rust/" + str(path.relative_to(toolchain))] = path
    files["/kg-init"] = HERE / "kg-init.sh"
    return files


def build_root(files, tree, disk, mb=ROOT_MB):
    for name in ("dev", "proc", "work", "tmp", "source", "etc", "usr/bin", "usr/lib"):
        (tree / name).mkdir(parents=True, exist_ok=True)
    for dest, src in files.items():
        out = tree / dest.lstrip("/")
        out.parent.mkdir(parents=True, exist_ok=True)
        shutil.copyfile(src, out)
        out.chmod(0o755 if dest == "/kg-init" or os.access(src, os.X_OK) else 0o644)
    for dest, src in {
        "bin": "usr/bin",
        "lib": "usr/lib",
        "lib64": "usr/lib",
        "usr/lib64": "lib",
        "usr/bin/sh": "bash",
        "usr/bin/cc": "gcc",
    }.items():
        (tree / dest).symlink_to(src)
    image(tree, disk, mb)


def seed_tree(tree, toolchain, lock, manifest):
    cargo = tree / "cargo"
    project = tree / "project"
    (project / MEMBER / "src").mkdir(parents=True)
    (project / MEMBER / "src/lib.rs").write_text("// dependency seed only\n")
    (project / "Cargo.toml").write_text(manifest)
    # No GCC LTO wrapper in this Rust-only guest. Keep the same flags in both VMs.
    (project / ".cargo").mkdir()
    (project / ".cargo/config.toml").write_text(RUST_CONFIG)
    shutil.copyfile(PROJECT / MEMBER / "Cargo.toml", project / MEMBER / "Cargo.toml")
    shutil.copyfile(PROJECT / "Cargo.lock", project / "Cargo.lock")
    registry = Path("registry")
    index = registry / "index" / INDEX
    (cargo / index).mkdir(parents=True)
    (cargo / index / "config.json").write_text(
        '{"dl":"https://static.crates.io/crates"}'
    )
    for (name, version), pkg in lock.items():
        if name == CRATE:
            continue
        require(
            pkg["source"] == "registry+https://github.com/rust-lang/crates.io-index",
            "unexpected source",
        )
        require(
            re.fullmatch("[A-Za-z0-9_-]+", name)
            and re.fullmatch("[A-Za-z0-9.+-]+", version),
            "invalid package",
        )
        lower = name.lower()
        prefix = (
            lower[:2] + "/" + lower[2:4]
            if len(name) > 3
            else "3/" + lower[0]
            if len(name) == 3
            else str(len(name))
        )
        archive = registry / "cache" / INDEX / f"{name}-{version}.crate"
        for rel in (archive, index / ".cache" / prefix / lower):
            (cargo / rel).parent.mkdir(parents=True, exist_ok=True)
            shutil.copyfile(HOME / ".cargo" / rel, cargo / rel)
        require(sha(cargo / archive) == pkg["checksum"], f"checksum mismatch: {name}")
    # Reduce the original lock to this member, without fetching or executing build scripts.
    run(
        toolchain / "bin/cargo",
        "metadata",
        "--offline",
        "--format-version",
        "1",
        # Cargo also searches every ancestor of cwd for .cargo/config.toml.
        "--manifest-path",
        project / "Cargo.toml",
        cwd="/",
        env={
            "HOME": str(tree),
            "CARGO_HOME": str(cargo),
            "PATH": str(toolchain / "bin") + ":/usr/bin",
        },
        stdout=subprocess.DEVNULL,
    )
    reduced = tomllib.loads((project / "Cargo.lock").read_text())["package"]
    for pkg in reduced:
        orig = lock[pkg["name"], pkg["version"]]
        require(
            all(orig.get(k) == pkg.get(k) for k in ("source", "checksum")), "lock drift"
        )
    return len(reduced) - 1


def guest_config(tmp, root, work, source, init):
    drives = [root, work] + ([source] if source else [])
    config = {
        "boot-source": {
            "kernel_image_path": str(KERNEL),
            "boot_args": f"console=ttyS0 reboot=k panic=1 pci=off quiet root=/dev/vda ro init={init}",
        },
        "drives": [
            dict(
                drive_id=f"d{i}",
                path_on_host=str(d),
                is_root_device=i == 0,
                is_read_only=i != 1,
            )
            for i, d in enumerate(drives)
        ],
        "machine-config": {"vcpu_count": 2, "mem_size_mib": 1024},
    }
    cfg = tmp / "vm.json"
    cfg.write_text(json.dumps(config))
    return cfg


def run_guest(tmp, root, work, source, init):
    cfg = guest_config(tmp, root, work, source, init)
    p = subprocess.run(
        ["/usr/local/bin/firecracker", "--no-api", "--config-file", cfg],
        cwd=tmp,
        stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE,
        stderr=subprocess.STDOUT,
        timeout=150,
        env={"PATH": "/usr/bin"},
    )
    log = p.stdout.decode(errors="replace")
    if p.returncode:
        raise RuntimeError(f"Firecracker exit {p.returncode}: {log[-1000:]}")
    return log


def boot(tmp, root, work, source=None):
    started = time.monotonic()
    log = run_guest(tmp, root, work, source, "/kg-init")
    builds = re.findall(r"Compiling ([^\s]+)", log)
    tests = re.search(r"test result: ok\. (\d+) passed; 0 failed", log)
    if (
        "KG_DISK_CLEAN" not in log
        or (source and not tests)
        or (not source and "KG_WARM" not in log)
    ):
        print(log[-2300:], file=sys.stderr)
        raise RuntimeError("guest proof failed")
    if source:
        require(
            builds == [CRATE] and int(tests[1]) > 0, f"unexpected warm build: {builds}"
        )
    check_disk(work)
    return dict(
        seconds=round(time.monotonic() - started, 3),
        compiled=builds,
        passed=int(tests[1]) if tests else 0,
    )


def disk_identity(disk):
    info = disk.lstat()
    require(
        disk.is_file()
        and not disk.is_symlink()
        and info.st_nlink == 1
        and info.st_uid == os.getuid()
        and info.st_mode & 0o777 == 0o400,
        "unsafe base disk",
    )
    return info.st_dev, info.st_ino, info.st_size, info.st_ctime_ns


def cached_disk(name, key, mb, build, *, cache=CACHE):
    folder = cache / name
    require(not folder.is_symlink(), "unsafe cache folder")
    if folder.exists():
        meta = json.loads((folder / "manifest.json").read_text())
        disk = folder / "disk.ext4"
        require(
            meta["key"] == key,
            f"{name} inputs changed; review before retiring previous base",
        )
        identity = disk_identity(disk)
        require(
            identity[2] == mb * MiB
            and sha(disk) == meta["sha256"]
            and identity == disk_identity(disk),
            f"{name} corrupted",
        )
        return disk, meta, True
    with tempfile.TemporaryDirectory(dir=cache) as temp:
        tmp = Path(temp)
        publish = tmp / "publish"
        publish.mkdir()
        disk = publish / "disk.ext4"
        info = build(tmp, disk)
        require(disk.stat().st_size == mb * MiB, "wrong disk size")
        disk.chmod(0o400)
        meta = dict(key=key, sha256=sha(disk), size_mib=mb, build=info)
        (publish / "manifest.json").write_text(json.dumps(meta, indent=2))
        publish.rename(folder)
    return folder / "disk.ext4", meta, False


def pilot(report, benchmark=None, *, cache_only=False):
    baseline = parse_usage(command("btrfs", "filesystem", "usage", "-b", "/home"))

    def guard():
        admit(
            parse_usage(command("btrfs", "filesystem", "usage", "-b", "/home")),
            LIMIT,
            baseline,
        )

    guard()
    require(sha(KERNEL) == KERNEL_SHA, "kernel mismatch")
    CACHE.mkdir(mode=0o700, exist_ok=True)
    require(
        CACHE.resolve() == CACHE
        and CACHE.stat().st_uid == os.getuid()
        and CACHE.stat().st_mode & 0o077 == 0,
        "unsafe cache",
    )
    if cache_only:
        for layer in ("rust", "deps"):
            require(
                (CACHE / layer / "manifest.json").is_file(),
                f"missing warmed {layer} layer",
            )
    toolchain = Path(
        subprocess.check_output(["rustup", "which", "rustc"], text=True).strip()
    ).parent.parent
    files = base_files(toolchain)
    require(sum(f.stat().st_size for f in files.values()) < GiB, "toolchain too large")
    inventory = {k: sha(v) for k, v in files.items()}

    def fingerprint(obj):
        return hashlib.sha256(json.dumps(obj, sort_keys=True).encode()).hexdigest()

    report.update(
        kernel=KERNEL_SHA,
        rust=command(toolchain / "bin/rustc", "-V"),
        cargo=command(toolchain / "bin/cargo", "-V"),
    )
    root, base, hit = cached_disk(
        "rust",
        fingerprint([inventory, 1]),
        ROOT_MB,
        lambda tmp, disk: build_root(files, tmp / "root", disk),
    )
    root_id = disk_identity(root)
    report.update(root=base, root_hit=hit)
    guard()
    raw = (PROJECT / "Cargo.toml").read_text()
    manifest = (
        '[workspace]\nresolver = "2"\nmembers = ["'
        + str(MEMBER)
        + '"]\n\n[workspace.package]'
        + raw.split("[workspace.package]")[1].split("[patch.crates-io]")[0]
    )
    lock = closure(tomllib.loads((PROJECT / "Cargo.lock").read_text())["package"])
    member_sha = sha(PROJECT / MEMBER / "Cargo.toml")
    dep_key = fingerprint(
        [
            KERNEL_SHA,
            base["sha256"],
            manifest,
            member_sha,
            RUST_CONFIG,
            sorted(lock.values(), key=lambda p: (p["name"], p["version"])),
            1,
        ]
    )

    def warm(tmp, disk):
        tree = tmp / "seed"
        count = seed_tree(tree, toolchain, lock, manifest)
        image(tree, disk, DEPS_MB)
        stats = boot(tmp, root, disk)
        require(len(stats["compiled"]) > 1, "empty dependency build")
        return dict(stats, locked=count)

    deps, meta, hit = cached_disk("deps", dep_key, DEPS_MB, warm)
    deps_id = disk_identity(deps)
    report.update(deps=meta, deps_hit=hit, lock_sha256=sha(PROJECT / "Cargo.lock"))
    guard()
    with tempfile.TemporaryDirectory(dir=CACHE) as temp:
        tmp = Path(temp)
        tree = tmp / "source"
        tree.mkdir()
        for name in ("lib.rs", "manifest.rs", "error.rs"):
            path = PROJECT / MEMBER / "src" / name
            require(
                not path.is_symlink() and path.stat().st_size < MiB, "unexpected source"
            )
            shutil.copyfile(path, tree / name)
        report["sources"] = {f.name: sha(f) for f in tree.iterdir()}
        source = tmp / "source.ext4"
        image(tree, source, 16)
        work = tmp / "job.ext4"
        command("cp", "--reflink=always", deps, work)
        work.chmod(0o600)
        # Fixtures belong to the job, never to the dependency seed. Only edit
        # the unmounted private clone, before exposing it to the guest.
        fixture = PROJECT / MEMBER / "fixtures/manifest-minimal.toml"
        require(
            fixture.is_file()
            and not fixture.is_symlink()
            and fixture.stat().st_size < MiB,
            "unexpected fixture",
        )
        dest = f"/project/{MEMBER}/fixtures"
        command("debugfs", "-w", "-R", f"mkdir {dest}", work)
        command("debugfs", "-w", "-R", f"write {fixture} {dest}/{fixture.name}", work)
        # debugfs may exit zero even on a failed command; check the actual bytes.
        command("debugfs", "-R", f"dump {dest}/{fixture.name} {tmp}/fixture", work)
        report["fixture_sha256"] = sha(tmp / "fixture")
        require(report["fixture_sha256"] == sha(fixture), "fixture transfer failed")
        if benchmark is None:
            report["job"] = boot(tmp, root, work, source)
        else:
            benchmark(report, tmp, root, work, source, guard)
    guard()
    # Both hashes were verified before boot. Check inode and ctime after the job
    # rather than reading another 2 GiB from the laptop.
    require(
        disk_identity(root) == root_id and disk_identity(deps) == deps_id,
        "base changed",
    )
    report.update(status="passed", cleanup=True)


def main(benchmark=None, *, cache_only=False):
    import socket

    os.umask(0o077)
    check_mount(
        socket.gethostname(),
        os.getuid(),
        command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", HOME),
    )
    with status_lock(HOME / ".terraphim-checkpoint-probe.json") as f:
        result = dict(
            status="running",
            project="terraphim-kg-agents",
            crate=CRATE,
            started_unix=int(time.time()),
        )
        write_status(f, result)
        start = time.monotonic()
        try:
            pilot(result, benchmark, cache_only=cache_only)
        except BaseException as e:
            result.update(status="failed", error=type(e).__name__)
            raise
        finally:
            result["pilot_seconds"] = round(time.monotonic() - start, 3)
            print(json.dumps(write_status(f, result)))


if __name__ == "__main__":
    main()
