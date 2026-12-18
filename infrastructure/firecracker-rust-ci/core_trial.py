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
from acp_capacity import check, replay_lock, source_check, usage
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


def key(script=SCRIPT, revision=REVISION, inputs=INPUTS):
    require(not a.MATCHED, "unexpected profile")
    root = a.base_key()
    require(root["fc"] == a.FC_SHA, "unexpected Firecracker binary")
    return dict(
        root=root["root"],
        kernel=root["kernel"],
        fc=root["fc"],
        guest=sha(script),
        revision=revision,
        inputs=inputs,
    )


def _copy_mode(scratch):
    if not scratch:
        return "--reflink=always"
    from kg_shared_runner import private_dir

    private_dir(Path.cwd())
    fs = subprocess.check_output(
        ["/usr/bin/stat", "-f", "-c", "%T", "."], text=True
    ).strip()
    require(
        fs == "tmpfs" and shutil.disk_usage(".").free >= 8 << 30,
        "requires private tmpfs staging with 8 GiB free",
    )
    return "--sparse=always"


def seed(tmp, inputs=INPUTS, size=4096, *, scratch=False):
    tree = tmp / "seed"
    (tree / "cargo").mkdir(parents=True)
    mode = _copy_mode(scratch)
    for name, expected in inputs.items():
        dest = tree / {"src": "project", "tool": "rust"}.get(name, name)
        subprocess.run(
            ["/usr/bin/cp", mode, "-a", Path.cwd() / name, dest],
            check=True,
            timeout=60,
        )
        require(hmac.compare_digest(a.digest(dest), expected), "changed " + name)
    config = '[source.crates-io]\nreplace-with = "vendored"\n[source.vendored]\ndirectory = "/work/vendor"\n'
    (tree / "cargo/config.toml").write_text(config)
    a.w.image(tree, tmp / "live.ext4", size)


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


def trial(bake, *, evidence_dir=None):
    from core_suite import compare

    return run_candidate(
        bake, key, SCRIPT, seed, evidence, compare, NATIVE, evidence_dir=evidence_dir
    )


def run_candidate(
    bake,
    recipe,
    script,
    prepare,
    inspect,
    compare,
    native_sha,
    *,
    marker=None,
    evidence_dir=None,
    fetch_source=False,
    scratch=False,
):
    """Bake once or run a fresh clone against a pinned native transcript."""
    # Small projects have a <=3 GiB disk and reflinked inputs. Use the
    # existing 4 GiB envelope, retaining the same 128 GiB free-space floor.
    # A cold automatic intake also stages Git objects, so use the source guard.
    require(
        not scratch
        or (marker == "editor" and not fetch_source and evidence_dir is None),
        "unexpected scratch lane",
    )
    # In scratch mode the 4 GiB image, inputs and logs all live on tmpfs.
    # Retain the 4 GiB Btrfs replay reserve, but charge build growth to tmpfs.
    if scratch:
        _copy_mode(True)
    small = scratch or (marker in ("catalog", "meta") and not fetch_source)
    guard_usage = check if small else source_check
    with (
        replay_lock(source=not small),
        tempfile.TemporaryDirectory(dir=Path.cwd()) as name,
    ):
        baseline = usage()
        available = shutil.disk_usage(".").free if scratch else None

        def guard():
            guard_usage(baseline, usage())
            if available is not None:
                free = shutil.disk_usage(".").free
                require(
                    free >= 1 << 30 and available - free <= 8 << 30,
                    "tmpfs capacity limit",
                )

        tmp = Path(name)
        live = tmp / "live.ext4"
        tree = tmp / "input"
        tree.mkdir()
        binding = recipe()
        if marker:
            (tree / marker).touch()
        shutil.copyfile(script, tree / "init")
        require(sha(tree / "init") == binding["guest"], "script drift")
        if bake:
            require(not DISK.exists() and not PROOF.exists(), "candidate exists")
            require(sha(a.w.KERNEL) == a.w.KERNEL_SHA, "changed kernel")
            prepare(tmp)
            (tree / "bake").touch()
        else:
            proof, _ = a.w.private_json(PROOF.absolute())
            inspect(Path("bake.log").read_text(), True)
            require(
                proof["key"] == binding
                and proof["identity"] == list(disk_identity(DISK)),
                "candidate drift",
            )
            subprocess.run(
                ["/usr/bin/cp", _copy_mode(scratch), DISK, live], check=True, timeout=15
            )
            live.chmod(0o600)
        if evidence_dir is not None:
            from kg_shared_runner import private_dir

            private_dir(evidence_dir)
            log = evidence_dir / "guest.log"
            require(not bake and not os.path.lexists(log), "invalid assignment log")
        else:
            log = Path("bake.log" if bake else "guest.log").resolve()
        guard()
        # The small projects have no doctests. Keep rustdoc flags identical
        # to their bake so that `cargo doc` can reuse its verified output.
        phase = "bake" if bake else ("replay" if marker else "test")
        elapsed, text = a.run_vm(tmp, phase, log, guard=guard)
        report = inspect(text, bake)
        check_disk(live)
        guard()
        require(recipe() == binding, "base drift")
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
            native = Path("native.log")
            require(
                hmac.compare_digest(sha(native), native_sha), "native evidence drift"
            )
            report.update(compare(native.read_bytes().decode(), text))
            require(proof["identity"] == list(disk_identity(DISK)), "candidate changed")
        return dict(
            revision=binding["revision"], bake=bake, seconds=round(elapsed, 3), **report
        )


if __name__ == "__main__":
    import argparse

    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bake", action="store_true")
    os.umask(0o077)
    print(json.dumps(trial(parser.parse_args().bake), sort_keys=True))
