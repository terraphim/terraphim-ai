"""Pinned terraphim-core offline benchmark pilot."""

import hmac
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

import acp_trial as a
from acp_capacity import replay_lock, source_check, usage
from core_bake import verify
from core_source import REVISION
from kg_base import check_disk, disk_identity, require, sha

NATIVE = "583b7595f40e4b2adbdc66d5d7a5cc5aea1c445e98f160f3fe009ada02684280"
INPUTS = {
    "src": "15586fe3f3b24844b41b40f796e8dbce1026ad192d300cc62eb1974f185db944",
    "train": a.TRAIN,
    "loopback": "bd1ae0bc082a7f84b60d372745a8d786c3df1b837f05225587d07d91738a744a",
    "vendor": "3343e286fe6e7c88e14d5ff4823b23cbabc8f392c8a623410ed0ce491de4642e",
    "tool": "4521527a84babce5276a8448ddfc794e7ddc623835e7242f30606c522b3dce15",
}
SCRIPT = Path(__file__).resolve().with_name("core-guest.sh")
DISK = Path("candidate.ext4")
PROOF = Path("candidate.json")


def key():
    require(not a.MATCHED, "unexpected profile")
    root = a.base_key()
    require(root["fc"] == a.FC_SHA, "unexpected Firecracker binary")
    return dict(
        root=root["root"],
        kernel=root["kernel"],
        fc=root["fc"],
        guest=sha(SCRIPT),
        revision=REVISION,
        inputs=INPUTS,
    )


def seed(tmp):
    tree = tmp / "seed"
    (tree / "cargo").mkdir(parents=True)
    for name, expected in INPUTS.items():
        dest = tree / {"src": "project", "tool": "rust"}.get(name, name)
        subprocess.run(
            ["/usr/bin/cp", "--reflink=always", "-a", Path.cwd() / name, dest],
            check=True,
            timeout=60,
        )
        require(hmac.compare_digest(a.digest(dest), expected), "changed " + name)
    (tree / "cargo/config.toml").write_text(
        '[source.crates-io]\nreplace-with = "vendored"\n[source.vendored]\ndirectory = "/work/vendor"\n'
    )
    a.w.image(tree, tmp / "live.ext4", 4096)


def evidence(text, bake):
    phases = re.findall(r"^CORE_PHASE (\w+) ([\d.]+)", text, re.M)
    boots = re.findall(r"^CORE_BOOT ([0-9a-f-]{36})$", text, re.M)
    require(
        [p for p, _ in phases]
        == ["train", "fmt", "clippy", "build", "workspace", "automata", "done"]
        and len(boots) == 1
        and "127.0.0.1/8 scope host lo" in re.sub(r"\x1b\[[0-9;]*m", "", text)
        and text.count("Finished `test` profile [optimized]") == 2
        and text.splitlines().count("CORE_CLEAN") == 1
        and "CORE_ABORT" not in text
        and "train-check: terraphim-core OK: 6 crates at 3.0.0" in text,
        "incomplete Core guest",
    )
    builds = re.findall(r"^\s*(?:Compiling|Checking) (\S+)", text, re.M)
    if bake:
        verify(text)
        require(
            "terraphim_automata" in builds and "test result:" not in text,
            "invalid preparation",
        )
    else:
        require(not builds, "warm rebuild: " + str(builds[:8]))
    return dict(boot=boots[0], phases=phases, build_events=len(builds))


def trial(bake):
    with replay_lock(source=True), tempfile.TemporaryDirectory(dir=Path.cwd()) as name:
        baseline = usage()

        def guard():
            source_check(baseline, usage())

        tmp = Path(name)
        live = tmp / "live.ext4"
        tree = tmp / "input"
        tree.mkdir()
        binding = key()
        shutil.copyfile(SCRIPT, tree / "init")
        require(sha(tree / "init") == binding["guest"], "script drift")
        if bake:
            require(not DISK.exists() and not PROOF.exists(), "candidate exists")
            require(sha(a.w.KERNEL) == a.w.KERNEL_SHA, "changed kernel")
            seed(tmp)
            (tree / "bake").touch()
        else:
            proof, _ = a.w.private_json(PROOF.absolute())
            evidence(Path("bake.log").read_text(), True)
            require(
                proof["key"] == binding
                and proof["identity"] == list(disk_identity(DISK)),
                "candidate drift",
            )
            subprocess.run(
                ["/usr/bin/cp", "--reflink=always", DISK, live], check=True, timeout=15
            )
            live.chmod(0o600)
        log = Path("bake.log" if bake else "guest.log").resolve()
        guard()
        elapsed, text = a.run_vm(tmp, "bake" if bake else "test", log, guard=guard)
        report = evidence(text, bake)
        check_disk(live)
        guard()
        require(key() == binding, "base drift")
        if bake:
            live.chmod(0o400)
            checksum = sha(live)
            with live.open("rb") as sealed:
                os.fsync(sealed.fileno())
            live.rename(DISK)
            from kg_active import _save

            _save(
                PROOF,
                dict(key=binding, identity=list(disk_identity(DISK)), sha256=checksum),
            )
        else:
            from core_suite import compare

            native = Path("native.log")
            require(hmac.compare_digest(sha(native), NATIVE), "native evidence drift")
            report.update(compare(native.read_text(), text))
            require(proof["identity"] == list(disk_identity(DISK)), "candidate changed")
        return dict(revision=REVISION, bake=bake, seconds=round(elapsed, 3), **report)


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bake", action="store_true")
    os.umask(0o077)
    print(json.dumps(trial(parser.parse_args().bake), sort_keys=True))
