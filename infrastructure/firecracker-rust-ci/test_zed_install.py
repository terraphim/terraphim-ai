"""Check the pinned Zed installation in an isolated HOME without any RPCs."""

import hashlib
import hmac
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest


SHA = "930eb894abe8d9ab4ec1e6da22bc16e41f163a7a"
WORKFLOW = """name: Zed Firecracker shadow
on:
  push:
    branches: [task/zed-fc-shadow]
  workflow_dispatch:
jobs:
  verify:
    runs-on: terraphim-zed-shadow
    timeout-minutes: 10
    steps:
      - name: Verify pinned source and run offline Zed CI
        run: python3 -B -s zed_trial.py
"""


def check_installed():
    # Import after switching HOME and installation path: these choose the lane.
    import catalog_active as worker
    import catalog_listener as listener
    import zed_job as job
    import zed_source
    from test_catalog_listener import task

    pilot = Path.home() / ".local/share/fc-r29/final"
    assert listener.worker is worker
    assert worker.ZED and worker.job_module() is job
    assert hmac.compare_digest(
        hashlib.sha256(WORKFLOW.encode()).hexdigest(), zed_source.WORKFLOW_SHA256
    )
    assert listener.HERE == worker.HERE == Path.cwd() == pilot
    assert (
        listener.STATE
        == worker.STATE
        == job.worker.STATE
        == Path.home() / ".local/state/terraphim-zed-shadow"
    )
    assert listener.PROJECT == worker.PROJECT == "zed"
    assert listener.REVISION == job.REVISION == zed_source.REVISION == SHA
    assert listener.LABEL == "terraphim-zed-shadow"
    assert listener.NAME == "linux-laptop-gpu-zed-shadow"
    step = "python3 -B -s zed_trial.py"
    ctx = dict(
        repository="terraphim/zed-terraphim",
        ref="refs/heads/task/zed-fc-shadow",
        workflow="zed-shadow.yml",
        sha=SHA,
        event={"after": SHA},
    )
    run, sha, tid = listener.authorize(task(WORKFLOW, **ctx))
    assert sha == SHA and listener.route(sha) == (ctx["ref"], step)
    manual = ctx | dict(event_name="workflow_dispatch", event={"inputs": {}})
    if listener.authorize(task(WORKFLOW, **manual)) != (run, sha, tid):
        raise AssertionError("manual dispatch changed the pinned assignment")
    cmd = worker._command(dict(run=run, sha=sha, task=tid), "a" * 32)
    assert f"--unit=terraphim-zed-shadow-{run}.service" in cmd
    assert f"--working-directory={pilot}" in cmd
    assert str(pilot / "catalog_active.py") in cmd

    def reject(assignment):
        try:
            listener.authorize(assignment)
        except ValueError:
            return
        raise AssertionError("accepted assignment outside pinned Zed shadow")

    reject(task())
    for repo in (
        "terraphim/meta-skill",
        "terraphim/grok-build-model-catalog",
        "other/zed-terraphim",
    ):
        reject(task(WORKFLOW, **(ctx | dict(repository=repo))))
    reject(task(WORKFLOW, **(ctx | dict(ref="refs/heads/main"))))
    reject(task(WORKFLOW, **(ctx | dict(sha="a" * 40, event={}))))
    reject(task(WORKFLOW.replace(step, step + " --bake"), **ctx))
    # A different SHA paired with the corresponding ref and command must not
    # fall through to the shared small-project routing logic.
    for lane in ("layer", "auto"):
        plan = WORKFLOW.replace("zed-fc-shadow", f"zed-fc-{lane}").replace(
            step, f"python3 -B -s small_{lane}.py zed"
        )
        for revision in (SHA, "b" * 40):
            reject(
                task(
                    plan,
                    **(
                        ctx
                        | dict(
                            ref=f"refs/heads/task/zed-fc-{lane}",
                            sha=revision,
                            event={"after": revision},
                        )
                    ),
                )
            )


class ZedInstall(unittest.TestCase):
    def test_pinned_lane_only(self):
        source = Path(__file__).resolve().parent
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve()
            pilot = home / ".local/share/fc-r29/final"
            pilot.mkdir(mode=0o700, parents=True)
            for name in (
                "catalog_listener.py",
                "catalog_active.py",
                "zed_job.py",
                "zed_source.py",
            ):
                shutil.copyfile(source / name, pilot / name)
            subprocess.run(
                [
                    sys.executable,
                    "-B",
                    "-s",
                    "-c",
                    "from test_zed_install import check_installed; check_installed()",
                ],
                cwd=pilot,
                check=True,
                timeout=15,
                env=dict(
                    HOME=str(home), PATH="/usr/bin", PYTHONPATH=str(source), LC_ALL="C"
                ),
            )
