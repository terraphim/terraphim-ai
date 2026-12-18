"""Branch-only automatic pre-test layers. One supervised worker per repository."""

from contextlib import chdir
from functools import partial
import hashlib
import math
import os
from pathlib import Path
import re
import shutil
import subprocess
import tempfile

import core_trial as core
from kg_active import _save, _sync
from kg_base import disk_identity, require, sha
from kg_shared_runner import private_dir
from kg_workspace import fingerprint, private_json
import small_intake
import small_inventory
import small_layer

ROOT = Path.home() / ".local/share/fc-r28"
EXTRA = ("prepared", "prepare_seconds", "local_builds")
MAX_ENTRIES = 3


def valid(revision):
    return (
        isinstance(revision, str)
        and revision != "0" * 40
        and bool(re.fullmatch("[0-9a-f]{40}", revision))
    )


def directory(project, revision):
    require(
        project in small_layer.PINS and valid(revision), "invalid automatic checkpoint"
    )
    store = ROOT / project
    private_dir(store)
    return store / revision


def script(project):
    body = small_layer.script(project)
    if project == "meta":
        # Only integration test edits are admitted. Invalidate the local test
        # profile even for old mtimes, keeping the release evaluation binary.
        anchor = "    cp -R /source/delta/."
        require(body.count(anchor) == 1, "changed overlay point")
        body = body.replace(
            anchor,
            "    cargo clean --locked --profile test -p terraphim-meta-skill\n"
            + anchor,
        )
    return body


def key(project, revision):
    import catalog_job as job

    require(project == job.PROJECT and valid(revision), "wrong automatic lane")
    return dict(
        schema="small-auto-v1",
        project=project,
        revision=revision,
        parent=job.binding(job.LAYER["workflow"]),
        guest=hashlib.sha256(script(project).encode()).hexdigest(),
        policy=sha(Path(small_intake.__file__)),
    )


def proof(project, revision, run):
    """Revalidate the local seal and original bake, never refetch or boot on recovery."""
    return _proof(
        project, revision, run, directory(project, revision), key(project, revision)
    )


def _proof(project, revision, run, folder, expected_key):
    private_dir(folder)
    record, receipt = private_json(folder / core.PROOF)
    meta, identity = private_json(folder / "prepared.json")
    disk = folder / core.DISK
    require(
        set(record) == {"key", "identity", "sha256"}
        and expected_key["revision"] == revision
        and expected_key["project"] == project
        and record["key"] == expected_key
        and record["identity"] == list(disk_identity(disk))
        and disk.stat().st_size == (3 if project == "meta" else 2) << 30
        and re.fullmatch("[a-f0-9]{64}", record["sha256"])
        and set(meta) == {"receipt", "seconds", "build_events", "run"}
        and meta["receipt"] == receipt,
        "automatic checkpoint drift",
    )
    baked = small_layer.inspect(project, (folder / "bake.log").read_text(), True)
    seconds = meta["seconds"]
    require(
        type(seconds) is float
        and math.isfinite(seconds)
        and 0 < seconds <= 540
        and type(meta["build_events"]) is int
        and meta["build_events"] == baked["build_events"]
        and re.fullmatch("[1-9][0-9]{0,15}", meta["run"]),
        "invalid preparation evidence",
    )
    cold = meta["run"] == run
    return fingerprint([identity, receipt]), dict(
        prepared=cold,
        prepare_seconds=seconds if cold else 0.0,
        local_builds=baked["build_events"] if cold else 0,
    )


def _prepare(tmp, project, revision):
    import catalog_job as job

    paths = small_intake.fetch(tmp, project, revision, tmp / "input/delta")
    require(paths, "no project changes to prepare")
    live = tmp / "live.ext4"
    subprocess.run(
        ["/usr/bin/cp", "--reflink=always", job.LAYER_DIR / core.DISK, live],
        check=True,
        timeout=15,
    )
    live.chmod(0o600)


def _boot(project, revision, folder):
    # core.run_candidate handles the shared JSON lock, disk identity, capacity,
    # offline VM and fsck on both boots. Never run tests on the sealed layer.
    bake = folder is None
    with tempfile.TemporaryDirectory(dir=Path.cwd()) as tmp:
        init = Path(tmp) / "init"
        init.write_text(script(project))
        return core.run_candidate(
            bake,
            partial(key, project, revision),
            init,
            partial(_prepare, project=project, revision=revision),
            partial(small_layer.inspect, project),
            lambda native, text: small_inventory.check(project, text, native),
            small_layer.PINS[project]["native"],
            marker=project,
            fetch_source=bake,
            evidence_dir=folder,
        )


def trial(project, revision, run, folder):
    import catalog_job as job

    dest = directory(project, revision)
    if os.path.lexists(dest):
        before, _ = proof(project, revision, run)
        with chdir(dest):
            result = _boot(project, revision, folder)
    else:
        require(
            len(list(dest.parent.iterdir())) < MAX_ENTRIES, "automatic layer store full"
        )
        with tempfile.TemporaryDirectory(dir=dest.parent) as tmp:
            staging = Path(tmp) / "layer"
            staging.mkdir(mode=0o700)
            shutil.copyfile(job.LAYER_DIR / "native.log", staging / "native.log")
            with chdir(staging):
                try:
                    baked = _boot(project, revision, None)
                except Exception:
                    if (staging / "bake.log").is_file():
                        (staging / "bake.log").rename(folder / "failed-bake.log")
                    raise
                _, receipt = private_json(staging / core.PROOF)
                _save(
                    staging / "prepared.json",
                    dict(
                        run=run,
                        receipt=receipt,
                        seconds=baked["seconds"],
                        build_events=baked["build_events"],
                    ),
                )
                result = _boot(project, revision, folder)
            require(not os.path.lexists(dest), "concurrent automatic layer")
            staging.rename(dest)
            _sync(dest.parent)
        before, _ = proof(project, revision, run)
    after, extra = proof(project, revision, run)
    require(before == after, "automatic layer changed during replay")
    return dict(result, **extra), after
