"""One pinned ACP offline qualification. Run from a private staging directory."""

import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

import kg_workspace as w
from kg_base import check_disk, disk_identity, require, sha

ROOT = "ceee64830b3206ae2c239c4cc9c1cc69fb060d3272015dcb0bb65dc312cb7ee9"
RECEIPT = "f538a369a061521ed5961e235f469518776df414b374e0a6f8a6b39bb5440ef1"
SOURCE = "0123668312833ec0fd6934901505f74ff6128dd59cf06bdf7c407815f5245b23"
TRAIN = "21d52a0318d413432ace7bf557ae01fac23e02b02b91b4eb1d99ea55d5b4f6bf"
VENDOR = "7fc30db5c2c652511d20c57485b028ad34eb1e79d91354c9b3ba7be25ab751e1"
CONFIG = "03b6415cffb3cbc362786ef2aa4289f36ce07974040e4f8187ed3ac1a5b9b890"
FC = Path("/usr/local/bin/firecracker")
FC_SHA = "835bb33a7f4b75e924bc0635385951a55fbd4293964a956a6b4ad35345ce5419"
HERE = Path(__file__).resolve().parent
BASE = Path.cwd()
DISK = BASE / "acp.ext4"
PROOF = BASE / "acp.json"


# Opt in only in an independent, private installation. R17 remains unchanged.
MATCHED = (BASE / "matched-profile").is_file()
PROFILE = " ".join(
    f"CARGO_PROFILE_{profile}_{setting}={value}"
    for profile in ("DEV", "TEST")
    for setting, value in (("OPT_LEVEL", "1"), ("STRIP", "debuginfo"))
)


def digest(tree):
    h = hashlib.sha256()
    for p in sorted(tree.rglob("*")):
        require(not p.is_symlink(), "link in input")
        if p.is_file():
            h.update(
                p.relative_to(tree).as_posix().encode()
                + b"\0"
                + hashlib.sha256(p.read_bytes()).digest()
            )
    return h.hexdigest()


def seed(tmp, live):
    tree = tmp / "seed"
    (tree / "cargo").mkdir(parents=True)
    shutil.copytree(BASE / "train", tree / "train", symlinks=True)
    shutil.copytree(BASE / "vendor", tree / "vendor", symlinks=True)
    require(hmac.compare_digest(digest(tree / "vendor"), VENDOR), "vendor changed")
    require(hmac.compare_digest(digest(tree / "train"), TRAIN), "checker changed")
    config = (BASE / "vendor.toml").read_text()
    require(
        hmac.compare_digest(hashlib.sha256(config.encode()).hexdigest(), CONFIG),
        "vendor config changed",
    )
    require(config.count('directory = "../vendor"') == 1, "unexpected vendor layout")
    (tree / "cargo/config.toml").write_text(
        config.replace('"../vendor"', '"/work/vendor"')
    )
    w.image(tree, live, 3072)


def boot(tmp, bake):
    live = tmp / "live.ext4"
    if bake:
        seed(tmp, live)
    else:
        subprocess.run(
            ["/usr/bin/cp", "--reflink=always", DISK, live], check=True, timeout=15
        )
        live.chmod(0o600)
    tree = tmp / "input"
    shutil.copytree(BASE / "src", tree / "src", symlinks=True)
    require(hmac.compare_digest(digest(tree / "src"), SOURCE), "ACP source changed")
    shutil.copyfile(HERE / "acp-guest.sh", tree / "init")
    if bake:
        (tree / "bake").touch()
    return launch(
        tmp, "bake" if bake else "test", BASE / ("bake.log" if bake else "guest.log")
    )


def run_vm(tmp, phase, log, *, timeout=600, guard=None):
    """Run a prepared live disk and read-only input tree with the pinned KG root."""
    live = tmp / "live.ext4"
    tree = tmp / "input"
    source = tmp / "source.ext4"
    w.image(tree, source, 32)
    root = w.CACHE / f"root-{ROOT}/disk.ext4"
    cfg = w.guest_config(tmp, root, live, source, "/bin/bash")
    data = json.loads(cfg.read_text())
    if MATCHED:
        data["boot-source"]["boot_args"] += " " + PROFILE
    # Rustdoc links executable doctests separately and does not inherit RUSTFLAGS.
    # Pass an init environment variable only for the test boot, not the bake.
    if phase == "test":
        data["boot-source"]["boot_args"] += (
            " RUSTDOCFLAGS=-Clink-arg=-fno-use-linker-plugin"
        )
    data["boot-source"]["boot_args"] += (
        ' -- -c "/usr/bin/mount -t ext4 -o ro /dev/vdc /source && exec /bin/bash /source/init"'
    )
    data["machine-config"].update(w.machine_config())
    require(not data.get("network-interfaces"), "network not allowed")
    cfg.write_text(json.dumps(data))
    start = time.monotonic()
    next_check = start
    with (
        log.open("wb") as out,
        subprocess.Popen(
            [FC, "--no-api", "--config-file", cfg],
            cwd=tmp,
            stdin=subprocess.DEVNULL,
            stdout=out,
            stderr=subprocess.STDOUT,
            env={"PATH": "/usr/bin"},
        ) as proc,
    ):
        try:
            while proc.poll() is None:
                require(time.monotonic() - start < timeout, "Firecracker deadline")
                if guard and time.monotonic() >= next_check:
                    guard()
                    next_check = time.monotonic() + 1
                require(out.tell() < 16 << 20, "oversize log")
                try:
                    proc.wait(timeout=0.25)
                except subprocess.TimeoutExpired:
                    pass
            require(proc.returncode == 0, "Firecracker failed")
        finally:
            if proc.poll() is None:
                proc.kill()
    duration = time.monotonic() - start
    require(log.stat().st_size < 16 << 20, "oversize log")
    text = log.read_text(errors="replace")
    return duration, text


def launch(tmp, phase, log, *, timeout=600, guard=None):
    duration, text = run_vm(tmp, phase, log, timeout=timeout, guard=guard)
    live = tmp / "live.ext4"
    phases = re.findall(r"^ACP_PHASE (\w+) ([\d.]+)", text, re.M)
    require(
        [p for p, _ in phases] == ["train", "fmt", "clippy", phase, "done"]
        and text.splitlines().count("ACP_CLEAN") == 1
        and "ACP_ABORT" not in text
        and "train-check: agent-communication-protocol OK: 2 crates at 3.0.0" in text,
        "incomplete guest: see " + log.name,
    )
    check_disk(live)
    return dict(
        seconds=round(duration, 3),
        phases=phases,
        boot=re.search(r"^ACP_BOOT ([a-f0-9-]{36})$", text, re.M)[1],
    ), text


MEMBERS = {
    "protocol-adapters",
    "protocol-decision-trace",
    "protocol-demo",
    "protocol-knowledge",
    "protocol-raptorq",
    "protocol-runner",
    "terraphim-protocol-core",
    "terraphim-protocol-engine-events",
}


def warm_evidence(native, text):
    from acp_suite import compare

    # Cargo is not quiet in these phases. Any registry crate here is a bake miss.
    clippy, tests = text.split("ACP_PHASE clippy ", 1)[1].split("ACP_PHASE test ", 1)
    for phase, verb in ((clippy, "Checking"), (tests, "Compiling")):
        builds = re.findall(r"^\s*(Checking|Compiling) (\S+) (.*)$", phase, re.M)
        require(
            len(builds) == len(MEMBERS)
            and {name for _, name, _ in builds} == MEMBERS
            and all(
                action == verb and "(/work/project/crates/" in detail
                for action, _, detail in builds
            ),
            "missing workspace build or dependency cache miss",
        )
    result = compare(native, tests.split("ACP_PHASE done ")[0])
    require(
        result["digest"]
        == "981dd00155e1ced06624f086a8a6abc7ca021128a48f545401c12d8a409e1602",
        "native baseline drift",
    )
    return dict(**result, workspace_builds=len(MEMBERS), dependency_builds=0)


def base_key():
    require(
        BASE.stat().st_mode & 0o777 == 0o700 and BASE.stat().st_uid == os.getuid(),
        "private staging required",
    )
    require(shutil.disk_usage(BASE).free > 16 << 30, "low space")
    rec, _ = w.private_json(w.CACHE / f"verified-{RECEIPT}.json")
    root = w.layer_proof(w.CACHE, "root", ROOT, 1536)
    require(
        rec["root"] == root and rec["kernel"] == w.kernel_identity(), "base changed"
    )
    key = dict(
        root=root,
        kernel=rec["kernel"],
        guest=sha(HERE / "acp-guest.sh"),
        source=SOURCE,
        train=TRAIN,
        vendor=VENDOR,
        config=CONFIG,
        fc=sha(FC),
    )
    if MATCHED:
        key["profile"] = PROFILE
    return key


def verified_disk(key):
    proof, _ = w.private_json(PROOF)
    require(
        proof["key"] == key and proof["identity"] == list(disk_identity(DISK)),
        "stale ACP disk",
    )
    return proof


def trial():
    key = base_key()
    bake = not PROOF.exists()
    if bake:
        require(not DISK.exists(), "check staged inputs")
        require(
            key["fc"] == FC_SHA and sha(w.KERNEL) == w.KERNEL_SHA, "runtime changed"
        )
    else:
        verified_disk(key)
    with tempfile.TemporaryDirectory(dir=BASE) as name:
        tmp = Path(name)
        result, text = boot(tmp, bake)
        if bake:
            disk = tmp / "live.ext4"
            disk.chmod(0o400)
            disk.rename(DISK)
            with PROOF.open("x") as out:
                json.dump(
                    dict(key=key, identity=disk_identity(DISK), sha256=sha(DISK)), out
                )
        else:
            result.update(warm_evidence((BASE / "native-4.log").read_text(), text))
        print(json.dumps(dict(bake=bake, **result)))


if __name__ == "__main__":
    os.umask(0o077)
    with w.status_lock(Path.home() / ".terraphim-checkpoint-probe.json"):
        trial()
