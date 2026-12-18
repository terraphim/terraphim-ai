"""Replay the native ACP workflow against two pinned trees, keeping the warm target."""

import hmac
import json
import os
from pathlib import Path
import shutil
import subprocess
import time

from acp_pretest import CHANGED, DELTA, SUITES
from acp_suite import inventory
from acp_trial import BASE, SOURCE, digest, require, w

STEPS = (
    "bash scripts/train-check.sh --release",
    "cargo fmt --all -- --check",
    "cargo clippy --workspace --all-targets --locked -- -W clippy::pedantic -W clippy::nursery",
    "cargo test --workspace --locked",
)


def measure(folder):
    source = folder / "control"
    target = folder / "native-target"
    require(hmac.compare_digest(digest(source), SOURCE), "wrong release tree")
    require(hmac.compare_digest(digest(folder / "delta"), DELTA), "wrong #41 patch")
    env = dict(
        os.environ,
        CARGO_TARGET_DIR=str(target),
        CARGO_BUILD_JOBS="4",
        CARGO_PROFILE_DEV_DEBUG="0",
        CARGO_PROFILE_TEST_DEBUG="0",
    )
    # Reuse the R17 host cache, never the guest disk. Warm any path-specific outputs.
    for i in (3, 4):
        with (folder / f"baseline-{i}.log").open("xb") as log:
            subprocess.run(
                STEPS[i - 1].split(),
                cwd=source,
                env=env,
                check=True,
                stdout=log,
                stderr=subprocess.STDOUT,
            )
    for label in ("same", "changed"):
        if label == "changed":
            for patch in (folder / "delta").rglob("*.rs"):
                out = source / patch.relative_to(folder / "delta")
                out.parent.mkdir(exist_ok=True)
                shutil.copyfile(patch, out)
            require(hmac.compare_digest(digest(source), CHANGED), "wrong changed tree")
        times = []
        for i, step in enumerate(STEPS, 1):
            start = time.monotonic()
            with (folder / f"{label}-{i}.log").open("xb") as log:
                subprocess.run(
                    step.split(),
                    cwd=source,
                    env=env,
                    check=True,
                    stdout=log,
                    stderr=subprocess.STDOUT,
                )
            times.append(round(time.monotonic() - start, 3))
        transcript = (folder / f"{label}-4.log").read_text()
        suite = inventory(transcript, dedup=label == "changed")
        require(
            hmac.compare_digest(suite["digest"], SUITES[label]), "native test drift"
        )
        with (folder / f"native-{label}.json").open("x") as out:
            json.dump(times, out)
        print(label, times, round(sum(times), 3), suite, flush=True)


if __name__ == "__main__":
    os.umask(0o077)
    with w.status_lock(Path.home() / ".terraphim-checkpoint-probe.json"):
        run = BASE / "r18"
        require(
            not run.is_symlink()
            and run.stat().st_uid == os.getuid()
            and run.stat().st_mode & 0o777 == 0o700,
            "unsafe directory",
        )
        require(shutil.disk_usage(BASE).free > 16 << 30, "low space")
        for name, dest in (("src", "control"), ("native-target", "native-target")):
            require(not (run / dest).exists(), "use a fresh directory")
            subprocess.run(
                ["/usr/bin/cp", "-a", "--reflink=always", BASE / name, run / dest],
                check=True,
            )
        measure(run)
