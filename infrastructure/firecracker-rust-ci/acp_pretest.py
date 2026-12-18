"""Pinned ACP pre-test benchmark. No provider registration or network in the VM."""

import argparse
from contextlib import ExitStack
import hmac
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile
import time

import acp_trial as a
from acp_suite import compare, source_inventory
from kg_base import disk_identity, require, sha

RUN = a.BASE / "r18"
SCRIPT = a.HERE / "acp-pretest.sh"
DISK = RUN / "pretest.ext4"
PROOF = RUN / "pretest.json"
DELTA = "b18fcfa1ee4e334112f7c2c0df2b7d5fc6777af8da85c243d192cd38aced064d"
CHANGED = "4bb55430a118d61585dbc3a21fcc6dcd21700a388e42b4d14bef0c1af4f1e34f"
SUITES = {
    "same": "981dd00155e1ced06624f086a8a6abc7ca021128a48f545401c12d8a409e1602",
    "changed": "31b06f70c26b633fc2fe01cf65720a97e5aa0e9f82daccff1b6023efedcd7bc9",
}
MODES = {
    "prepare": a.MEMBERS,
    "same": set(),
    "changed": a.MEMBERS - {"protocol-decision-trace"},
    "control": a.MEMBERS,
}


def check_builds(text, mode):
    expected = MODES[mode]
    split = "prepare" if mode == "prepare" else "test"
    clippy, tests = text.split("ACP_PHASE clippy ", 1)[1].split(
        f"ACP_PHASE {split} ", 1
    )
    for phase, verb in ((clippy, "Checking"), (tests, "Compiling")):
        rows = re.findall(r"^\s*(Checking|Compiling) (\S+) (.*)$", phase, re.M)
        require(
            len(rows) == len(expected)
            and {name for _, name, _ in rows} == expected
            and all(
                action == verb and "(/work/project/crates/" in detail
                for action, _, detail in rows
            ),
            f"unexpected {verb} inventory: {rows}",
        )
    if mode == "prepare":
        require(
            len(re.findall(r"^\s*Executable ", tests, re.M)) == 15
            and "test result:" not in text,
            "not a pre-test checkpoint",
        )
    return tests.split("ACP_PHASE done ")[0]


def inputs(tree, mode):
    tree.mkdir()
    shutil.copyfile(SCRIPT, tree / "init")
    (tree / "mode").write_text(mode + "\n")
    if mode == "same":
        return
    if mode == "changed":
        origin, dest, pin = RUN / "delta", tree / "delta", DELTA
    elif mode == "control":
        origin, dest, pin = RUN / "control", tree / "src", CHANGED
    else:
        origin, dest, pin = a.BASE / "src", tree / "src", a.SOURCE
    shutil.copytree(origin, dest, symlinks=True)
    require(hmac.compare_digest(a.digest(dest), pin), "source mismatch")


def select(mode, key):
    if mode == "prepare":
        require(not DISK.exists() and not PROOF.exists(), "checkpoint already exists")
    if mode in ("control", "prepare"):
        return a.DISK
    doc, _ = a.w.private_json(PROOF)
    require(
        doc["key"] == key and doc["identity"] == list(disk_identity(DISK)),
        "checkpoint changed",
    )
    return DISK


def run(mode, *, evidence=None, revision=None, main=False):
    if revision is not None:
        require(
            mode == "control" and evidence is not None,
            "source requires clean dependency clone",
        )
    else:
        require(evidence is None or mode == "same", "provider replay only")
    start = time.monotonic()
    require(
        RUN.is_dir()
        and not RUN.is_symlink()
        and RUN.stat().st_uid == os.getuid()
        and RUN.stat().st_mode & 0o777 == 0o700,
        "unsafe pilot directory",
    )
    parent = a.verified_disk(a.base_key())
    key = dict(schema="acp-pretest-v1", parent=parent, script=sha(SCRIPT))
    source = select(mode, key)
    if evidence is not None:
        from acp_capacity import usage, check

        if revision is not None:
            from acp_capacity import source_check as check

        require(source.stat().st_size == 3 << 30, "unexpected writable disk size")
        baseline = usage()
        check(baseline, baseline)
    validation_ms = round((time.monotonic() - start) * 1000, 3)

    def guard():
        # Reserve 30s for the lock and 30s for cleanup and delivery.
        require(time.monotonic() - start < 480, "ACP cumulative deadline")
        check(baseline, usage())

    replay_guard = guard
    plan = None
    generation = workspace = None
    builds = 0
    with tempfile.TemporaryDirectory(dir=RUN) as folder, ExitStack() as layers:
        tmp = Path(folder)
        live = tmp / "live.ext4"
        if revision is None:
            inputs(tmp / "input", mode)
        else:
            import acp_generation as gen
            import acp_select
            import acp_source

            tree = tmp / "input"
            tree.mkdir()
            src = tree / "src"
            acp_source.fetch(tmp, revision, src, main=main)
            guard()
            if gen.manifest_key(src) == gen.manifest_key(a.BASE / "src"):
                source = select("same", key)
                if acp_select._plan(a.BASE / "src", src):
                    import acp_workspace as ws

                    checkpoint, _ = a.w.private_json(PROOF)
                    source, workspace, builds, replay_guard = layers.enter_context(
                        ws.ensure(
                            src, source, checkpoint, evidence / "prime.log", guard
                        )
                    )
                    # The exact tree is already on the disk. The replay script
                    # rejects additional source and any workspace recompilation.
                    tree.rename(tmp / "admitted")
                    inputs(tree, "same")
                else:
                    plan = acp_select.prepare(tree, a.BASE / "src")
            else:
                source, generation = layers.enter_context(gen.ensure(src, guard=guard))
                shutil.copyfile(SCRIPT, tree / "init")
                (tree / "mode").write_text("control\n")
            guard()
            require(source.stat().st_size == 3 << 30, "wrong ACP disk geometry")
        subprocess.run(
            ["/usr/bin/cp", "--reflink=always", source, live], check=True, timeout=15
        )
        live.chmod(0o600)
        phase = "prepare" if mode == "prepare" else "test"
        if evidence is None:
            result, text = a.launch(tmp, phase, RUN / f"{mode}.log")
        else:
            result, text = a.launch(
                tmp,
                phase,
                evidence / "guest.log",
                timeout=120,
                guard=replay_guard,
            )
            require(
                "Finished `dev` profile [optimized]" in text
                and "Finished `test` profile [optimized]" in text,
                "profile drift",
            )
        if plan is not None:
            result.update(acp_select.check(text, plan))
        else:
            tests = check_builds(text, "same" if workspace else mode)
        if mode == "prepare":
            live.chmod(0o400)
            live.rename(DISK)
            with PROOF.open("x") as out:
                json.dump(
                    dict(key=key, identity=disk_identity(DISK), sha256=sha(DISK)), out
                )
        elif revision is not None:
            if plan is None:
                result.update(source_inventory(tests))
                guard()
        else:
            label = "same" if mode == "same" else "changed"
            native = (RUN / f"{label}-4.log").read_text()
            suite = compare(native, tests, dedup=label == "changed")
            require(
                hmac.compare_digest(suite["digest"], SUITES[label]),
                "native inventory drift",
            )
            result.update(suite)
    if workspace is not None:
        result.update(
            workspace=workspace,
            workspace_proof=ws.proof(workspace),
            workspace_builds=builds,
        )
        mode = "primed" if builds else "workspace"
    elif generation is not None:
        mode = "generation"
        result.update(generation=generation, generation_proof=gen.proof(generation))
    elif plan is not None:
        mode = "selective"
    return dict(
        mode=mode,
        validation_ms=validation_ms,
        workspace_builds=result.pop(
            "workspace_builds", len(MODES.get(mode, a.MEMBERS))
        ),
        dependency_builds=0,
        total_s=round(time.monotonic() - start, 3),
        **result,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("mode", choices=MODES)
    args = parser.parse_args()
    os.umask(0o077)
    with a.w.status_lock(Path.home() / ".terraphim-checkpoint-probe.json"):
        print(json.dumps(run(args.mode)))
