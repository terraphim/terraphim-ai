"""Qualify reviewed changes on reflinks of the R25 pre-test disks, with pinned shadow replays."""

import argparse
from functools import partial
import hmac
import json
import os
from pathlib import Path
import re
import subprocess
import tempfile

import core_trial as core
from kg_base import disk_identity, require, sha
from kg_shared_runner import private_dir
from kg_workspace import private_json
import small_delta
import small_suite
import small_trial

BASE = Path.home() / ".local/share/fc-r25"
PINS = {
    "catalog": dict(
        folder="pilot",
        workflow="ae880f4747ea4d68d0e4e041c13f9dc599b44b18",
        disk="79464c9593bab0b45e5dbb3fdb26c7830afb6a4a20897896e49d952d149846a4",
        inventory="d4de9fa339f70e73a0ddddc9fd37fca186cc2a21647ad0cb0edbba4e73c1b088",
        parent="e319d0a0de9b8043ee98cc1b7910cb0195fe855671dbbab46013c35ba6895b86",
        revision="d08a94dfa377853e4d8d5b1d001e8fb888def2b0",
        delta="f8807bc142abb8171a4cf148b82614a5d500f1e9627ee7f0c99fcb9b5e243bfb",
        native="596bf659052ee38e922b75f6a9ddc159c1828eb4f3199e1e0b258b31fe1d9640",
        package="terraphim-model-catalog v0.2.0",
        case="catalog_has_twenty_seven_entries",
        tests=22,
    ),
    "meta": dict(
        folder="meta3",
        workflow="03eb226affa3818876c8906874741d06052251dc",
        disk="a5b18f8fa35f4afc2a6473117a8eb41cf27f2e562b6369f2830b1e1354dfedfb",
        inventory="7aaa812adcd30bd5abd68db5fba1b170ed2d892a91afa3ed8e44031266c9fc78",
        parent="e47f76e43b92a43fa05d8a503695eea55f1ab51399f78a427139735beea2d539",
        revision="614e45008be1ddb8b42a7f1c4eaa295637b81ad7",
        delta="6bc5e0a2655c9d40d9451181cd8195b9f06e94d9791c721c39e1963895aba07d",
        native="b9e5a503343970b551ea27eca4fd93bebabc0d8c0801af5fb1c8eb98bbe1411f",
        package="terraphim-meta-skill v0.1.0",
        case="eval_rejects_nonfinite_and_out_of_range_min_pass",
        tests=29,
    ),
}


def inspect(project, text, bake):
    report = small_trial.evidence(project, text, bake)
    if bake:
        rows = re.findall(r"^[ \t]*(Checking|Compiling|Documenting) (.*)$", text, re.M)
        expected = PINS[project]["package"] + " (/work/project)"
        require(
            len(rows) == report["build_events"]
            and all(detail == expected for _, detail in rows),
            "dependency rebuild or wrong package",
        )
        verbs = [verb for verb, _ in rows]
        require(
            "Checking" in verbs
            and "Compiling" in verbs
            and (project != "catalog" or "Documenting" in verbs),
            "missing local rebuild",
        )
        require(text.splitlines().count("SMALL_OVERLAY") == 1, "missing overlay")
    else:
        require("SMALL_OVERLAY" not in text, "overlay during replay")
    return report


def compare(project, native, text):
    pin = PINS[project]
    result = small_suite.compare(project, native, text, expected_sha256=pin["native"])
    require(
        result["tests"] == pin["tests"]
        and result["ignored"] == 0
        and result["digest"] == pin["inventory"]
        and f"test {pin['case']} ... ok" in text.splitlines(),
        "stale small-project inventory",
    )
    return result


def parent(project):
    pin = PINS[project]
    folder = BASE / pin["folder"]
    private_dir(folder)
    disk = folder / core.DISK
    doc, receipt = private_json(folder / core.PROOF)
    require(
        doc
        == dict(
            key=small_trial.recipe(project),
            identity=list(disk_identity(disk)),
            sha256=pin["parent"],
        ),
        "parent checkpoint changed",
    )
    return disk, receipt


def prepare(tmp, project):
    pin = PINS[project]
    delta = tmp / "input/delta"
    paths = small_delta.stage(Path("objects"), project, pin["revision"], delta)
    require(hmac.compare_digest(core.a.digest(delta), pin["delta"]), "changed overlay")
    if project == "meta":
        require(paths == ["tests/cli_contract.rs"], "not a test-only Meta delta")
    live = tmp / "live.ext4"
    disk, _ = parent(project)
    subprocess.run(
        ["/usr/bin/cp", "--reflink=always", disk, live], check=True, timeout=15
    )
    live.chmod(0o600)


def script(project):
    # Preserve the sealed recipe exactly except at the pre-fmt overlay point.
    # For the test-only Meta delta the release binary must stay warm. Require
    # observed compilation and a new case rather than trusting file timestamps.
    body = small_trial.script(project).read_text()
    anchor = "\nphase fmt\n"
    require(body.count(anchor) == 1, "guest script changed")
    overlay = """
if [[ -f /source/bake ]]; then
    [[ -d /source/delta ]]
    if [[ -f /source/catalog ]]; then
        cargo clean --locked -p terraphim-model-catalog
    fi
    cp -R /source/delta/. /work/project/
    echo SMALL_OVERLAY
fi
"""
    return body.replace(anchor, overlay + anchor)


def recipe(project, guest):
    _, receipt = parent(project)
    pin = PINS[project]
    return dict(
        project=project,
        revision=pin["revision"],
        parent=receipt,
        guest=guest,
        delta=pin["delta"],
    )


def trial(project, bake, *, evidence_dir=None):
    pin = PINS[project]
    private_dir(Path.cwd())
    with tempfile.TemporaryDirectory(dir=Path.cwd()) as folder:
        init = Path(folder) / "init"
        init.write_text(script(project))

        return core.run_candidate(
            bake,
            lambda: recipe(project, sha(init)),
            init,
            partial(prepare, project=project),
            partial(inspect, project),
            partial(compare, project),
            pin["native"],
            marker=project,
            evidence_dir=evidence_dir,
        )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", choices=PINS)
    parser.add_argument("--bake", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    print(json.dumps(trial(args.project, args.bake), sort_keys=True))
