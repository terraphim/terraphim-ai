"""Offline full-workflow Zed pilot. Bake once, replay on disposable reflinks."""

import argparse
import json
import os
from pathlib import Path
import re
import subprocess
from uuid import UUID

import core_trial as core
from kg_base import require, disk_identity, sha
import small_trial
import zed_suite

REVISION = "9111ad35ecd96663f8a9ab95050143ce88cbadf7"
SCRIPT = Path(__file__).resolve().with_name("zed-guest.sh")
INPUTS = {
    "src": "552302c3e3371983885d686d073469f032fa1330aee3d4d733bc7ecdb30fc25d",
    "tool": "43cd17e7b80bc932150ebcc6e4ae5550819ef581ca54d2d47d265baee02709d0",
    "vendor": "bf62aabc99d74d52b6177e0dc4cfb2cbf8db136cfe22fca44469d881c051382c",
    "tools": "196504c2dbbee60a12c7f5b65f6cb1ed8a9905316ac8540502ee28773da00166",
}


WASM = "a4a153fd212b0534a91a88e9ec5f441116cd6f0cf1842597c2424a4825c014e8"
PREFIX = "1a20b56eb585c4c72f8894ac08ae3cee07e81d3e184b60c8d825f09c6421adbb"
SEED = "3790e014b74b099b5abdc8ff76222823466a121afd198ef6e5afe41ec1bcccd1"


def prepare(tmp, seed=None):
    prefix = tmp / "input/registry-prefix"
    prefix.write_text(
        str(Path.home() / ".cargo/registry/src/git.terraphim.cloud-7254296bcbb894e4")
    )
    require(sha(prefix) == PREFIX, "unexpected native registry prefix")
    if seed is None:
        small_trial.policy(Path("src"))
        core.seed(tmp, INPUTS, 3072)
        return
    # One-time path correction: reuse only the reviewed, unmapped R29 bake.
    doc, receipt = core.a.w.private_json(seed / core.PROOF)
    disk = seed / core.DISK
    require(
        receipt == SEED
        and doc["key"]["inputs"] == INPUTS
        and doc["identity"] == list(disk_identity(disk)),
        "wrong Zed seed",
    )
    live = tmp / "live.ext4"
    subprocess.run(
        ["/usr/bin/cp", "--reflink=always", disk, live], check=True, timeout=15
    )
    require(doc["identity"] == list(disk_identity(disk)), "Zed seed drift")
    live.chmod(0o600)


def evidence(text, bake):
    phases = re.findall(r"^ZED_PHASE (\w+) ([\d.]+)", text, re.M)
    expected = list(zed_suite.PHASES)
    if bake:
        expected = expected[:6] + ["done"]
    boots = re.findall(r"^ZED_BOOT (.+)$", text, re.M)
    require(
        [name for name, _ in phases] == expected
        and len(boots) == 1
        and UUID(boots[0]).version == 4
        and text.splitlines().count("ZED_CLEAN") == 1
        and "ZED_ABORT" not in text,
        "incomplete Zed guest",
    )
    events = re.findall(r"^[ \t]*(Compiling|Checking|Documenting) (\S+)", text, re.M)
    require(
        re.findall(r"^ZED_WASM (.*)$", text, re.M) == [WASM], "different WASI artifact"
    )
    if bake:
        counts = (
            events.count(("Checking", "zed-terraphim")),
            events.count(("Compiling", "zed-terraphim")),
        )
        require(
            counts in ((2, 2), (0, 1))
            and ("Compiling", "zed_extension_api") in events
            and "Executable unittests src/lib.rs" in text
            and "Finished `release`" in text
            and "test result:" not in text,
            "missing Zed compilation",
        )
    else:
        require(not events, "unexpected Zed rebuild")
    return dict(
        boot=boots[0], phases=phases, build_events=len(events), wasm_sha256=WASM
    )


def recipe():
    return core.key(SCRIPT, REVISION, dict(INPUTS, prefix=PREFIX, wasm=WASM))


def trial(bake, seed=None, *, evidence_dir=None):
    require(bake or seed is None, "seed is for provisioning only")
    return core.run_candidate(
        bake,
        recipe,
        SCRIPT,
        lambda tmp: prepare(tmp, seed),
        evidence,
        zed_suite.compare,
        zed_suite.NATIVE,
        marker="zed",
        evidence_dir=evidence_dir,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bake", action="store_true")
    parser.add_argument("--from-seed", type=Path)
    args = parser.parse_args()
    os.umask(0o077)
    print(json.dumps(trial(args.bake, args.from_seed), sort_keys=True))
