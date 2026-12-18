"""Audit operator-built KG layers once. Jobs only read a receipt bound to both disks."""

import json
import re
import subprocess
import tempfile
import tomllib
from pathlib import Path

from kg_base import require, sha
from kg_vendor import REGISTRY, GIT_SOURCE, WEBPKI, TAG
from kg_workspace import (
    LOCK,
    MEMBERS,
    fingerprint,
    private_json,
    layer_proof,
    WORK_MB,
    ROOT_MB,
)


def debug(cwd, disk, cmd, write=False):
    return subprocess.run(
        ["/usr/bin/debugfs", *(["-w"] if write else []), "-R", cmd, disk],
        cwd=cwd,
        check=True,
        capture_output=True,
        timeout=10,
        text=True,
    ).stdout


def inventory(cwd, disk, vendor_count):
    base = "/project/target/debug/build"
    dirs = re.findall(
        r"^/\d+/04\d+/\d+/\d+/([a-zA-Z0-9_-]+)//$",
        debug(cwd, disk, "ls -p " + base),
        re.M,
    )

    require(not set(dirs).intersection(MEMBERS), "workspace build in dependency image")

    def batch(paths):
        cmds = "".join("ls -p " + path + "\n" for path in paths)
        return subprocess.run(
            ["/usr/bin/debugfs", "-f", "-", disk],
            input=cmds,
            check=True,
            capture_output=True,
            text=True,
            timeout=15,
        ).stdout

    parent = None
    paths = []
    for line in batch([base + "/" + d for d in dirs]).splitlines():
        if line.startswith("debugfs: ls -p "):
            parent = line.split()[-1]
        m = re.fullmatch(r"/\d+/04\d+/\d+/\d+/([a-f0-9]{16})//", line)
        if m:
            require(parent is not None, "missing artifact parent")
            paths.append(parent + "/" + m[1] + "/out")
    listing = batch(paths)
    names = [r.split("/")[5] for r in listing.splitlines() if r.startswith("/")]
    counts = {
        ext: sum(n.endswith(ext) for n in names) for ext in (".rlib", ".rmeta", ".so")
    }
    prefixes = tuple(
        prefix + member + "-" for member in MEMBERS for prefix in ("lib", "")
    )
    require(
        not any(name.startswith(prefixes) for name in names), "leftover member output"
    )
    counts["vendor_entries"] = vendor_count
    require(
        any(
            name.startswith("libterraphim_task_decomposition-")
            and name.endswith(".rlib")
            for name in names
        ),
        "missing precompiled task decomposition",
    )
    require(
        counts[".rlib"] and counts[".rmeta"] and counts["vendor_entries"] > 0,
        "missing dependency artifacts",
    )
    return counts


def locked_packages(raw):
    packages = tomllib.loads(raw)["package"]
    expected = {}
    workspace = []
    for pkg in packages:
        name = pkg["name"]
        source = pkg.get("source")
        if source is None:
            workspace.append(name)
            continue
        directory = f"{name}-{pkg['version']}"
        require(
            re.fullmatch(r"[a-zA-Z0-9_.+-]+", directory) and directory not in expected,
            "ambiguous vendor entry",
        )
        if source == REGISTRY:
            checksum = pkg["checksum"]
            require(re.fullmatch("[a-f0-9]{64}", checksum), "invalid registry checksum")
        else:
            require(
                source == GIT_SOURCE and directory == "rustls-webpki-0.103.12",
                "unexpected Git dependency",
            )
            checksum = None
        expected[directory] = checksum
    require(sorted(workspace) == sorted(MEMBERS), "unexpected workspace members")
    return expected


def inspect(cwd, root, deps):
    def entries(disk, path):
        rows = debug(cwd, disk, "ls -p " + path).splitlines()
        require(rows and rows[0].endswith("/.//"), "missing baked directory")
        return {r.split("/")[5] for r in rows if r.startswith("/")} - {".", ".."}

    require(
        {
            "cargo",
            "rustc",
            "rustdoc",
            "cargo-clippy",
            "clippy-driver",
            "cargo-fmt",
            "rustfmt",
        }
        <= entries(root, "/rust/bin")
        and {"gcc", "ld", "rg", "ar", "as"} <= entries(root, "/usr/bin"),
        "incomplete guest tools",
    )
    require(
        not any(
            n.startswith(MEMBERS) or n.startswith(tuple("lib" + x for x in MEMBERS))
            for n in entries(deps, "/project/target/debug")
        ),
        "workspace binary in dependency layer",
    )
    require(
        entries(deps, "/") == {"lost+found", "cargo", "project", "vendor"}
        and entries(deps, "/project")
        == {"Cargo.toml", "Cargo.lock", "README.md", "target"},
        "dependency layer contains job state",
    )
    debug(cwd, deps, "dump /project/Cargo.lock embedded.lock")
    lock = cwd / "embedded.lock"
    require(sha(lock) == LOCK, "baked lock drift")
    expected = locked_packages(lock.read_text())
    require(
        entries(deps, "/vendor") == set(expected),
        "baked vendor inventory differs from lock",
    )
    config = tomllib.loads(debug(cwd, deps, "cat /cargo/config.toml"))
    require(
        config
        == {
            "net": {"offline": True},
            "source": {
                "vendored": {"directory": "/work/vendor"},
                "crates-io": {"replace-with": "vendored"},
                "webpki": {"git": WEBPKI, "tag": TAG, "replace-with": "vendored"},
            },
        },
        "unexpected offline source configuration",
    )
    # Only lock-derived safe paths and numeric destinations reach debugfs.
    commands = "".join(
        f"dump /vendor/{name}/.cargo-checksum.json checksum-{i}\n"
        for i, name in enumerate(expected)
    )
    subprocess.run(
        ["/usr/bin/debugfs", "-f", "-", deps],
        cwd=cwd,
        input=commands,
        text=True,
        capture_output=True,
        timeout=30,
        check=True,
    )
    for i, checksum in enumerate(expected.values()):
        doc = json.loads((cwd / f"checksum-{i}").read_bytes())
        require(
            doc["package"] == checksum
            and re.fullmatch("[a-f0-9]{64}", doc["files"]["Cargo.toml"]),
            "vendor checksum metadata mismatch",
        )
    return dict(
        artifacts=inventory(cwd, deps, len(expected)),
        registry=sum(c is not None for c in expected.values()),
        git=sum(c is None for c in expected.values()),
        vendor_digest=fingerprint(expected),
    )


VENDOR_DIGEST = "1d06c11e757129006b779f660634294ff2720de136cdd96c6b1357c1ad477e6d"


# Exact baseline for the approved Linux full image. Compiler changes can
# legitimately alter these counts and require a new operator-reviewed baseline.
ARTIFACTS = {".rlib": 299, ".rmeta": 520, ".so": 18, "vendor_entries": 371}


def validate(doc, binding):
    require(
        doc.get("binding") == binding
        and doc.get("registry") == 370
        and doc.get("git") == 1
        and doc.get("vendor_digest") == VENDOR_DIGEST
        and doc.get("artifacts") == ARTIFACTS,
        "invalid baked dependency audit",
    )
    return doc


def baked_proof(cache, receipt, *, provision=False):
    # The trusted local receipt already covers the original whole-layer digests,
    # manifest hashes and current inode identities. Never scan disks on a job.
    binding = fingerprint([receipt, LOCK, sha(Path(__file__))])
    path = cache / f"baked-{binding}.json"
    if provision and not path.exists():
        root = cache / f"root-{receipt['root']['key']}/disk.ext4"
        deps = cache / f"deps-{receipt['deps']['key']}/disk.ext4"
        with tempfile.TemporaryDirectory(dir=cache) as tmp:
            cwd = Path(tmp)
            proof = inspect(cwd, root, deps)
            for name, mb in (("root", ROOT_MB), ("deps", WORK_MB)):
                require(
                    layer_proof(cache, name, receipt[name]["key"], mb) == receipt[name],
                    "layer changed during audit",
                )
            validate(dict(binding=binding, **proof), binding)
            pending = cwd / "audit.json"
            pending.write_text(
                json.dumps(dict(binding=binding, **proof), sort_keys=True)
            )
            pending.chmod(0o600)
            pending.rename(path)
    require(path.is_file(), "missing baked dependency audit; run audit-full")
    doc, _ = private_json(path)
    return validate(doc, binding)
