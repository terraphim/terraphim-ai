"""Run one reviewed small project in its own private staging directory."""

import argparse
from functools import partial
import json
import os
from pathlib import Path
import re
import tomllib

import core_trial as core
from kg_base import require
import small_suite

SCRIPT = Path(__file__).resolve().with_name("small-guest.sh")
REVISIONS = {
    "meta": "426cb9f081bece059a878c3dbdff55c15b115078",
    "catalog": "7dffdcb96d83b248aaa834c857dac0a7d2656f8a",
}
INPUTS = {
    "meta": dict(
        src="fb729d30cf4be7a62484b4c351d55e1c3c66f3b4989b2b4d80a6328659c950c6",
        vendor="fc767cd544c1a1091726275322ce186075ec53684782a0631469f14072eee7b3",
        tools="ef57f45ca83eea85ca7328c4e5984fd45b2a758c4ad9e9bc20358e4813d1bfd3",
    ),
    "catalog": dict(
        src="a14fa1700f27db7819a3ac42fe03e7f5abde62faf564259b327127d4a6b3fdd2",
        vendor="39410957c20caa33e9774d8a602bec4119d75a080c2530e88c1765ec11e7888f",
        tool=core.INPUTS["tool"],
    ),
}


def script(name):
    return SCRIPT if name == "catalog" else SCRIPT.with_name("meta-guest.sh")


def recipe(name):
    return dict(core.key(script(name), REVISIONS[name], INPUTS[name]), project=name)


def evidence(name, text, bake):
    phases = re.findall(r"^SMALL_PHASE (\w+) ([\d.]+)", text, re.M)
    boots = re.findall(r"^SMALL_BOOT ([0-9a-f-]{36})$", text, re.M)
    expected = (
        "fmt clippy test doc done"
        if name == "catalog"
        else "fmt clippy build test eval done"
    )
    require(
        [p for p, _ in phases] == expected.split()
        and len(boots) == 1
        and text.splitlines().count("SMALL_CLEAN") == 1
        and "SMALL_ABORT" not in text,
        "incomplete " + name + " guest",
    )
    builds = re.findall(r"^\s*(?:Compiling|Checking|Documenting) (\S+)", text, re.M)
    if bake:
        require(
            builds
            and "test result:" not in text
            and "Executable " in text
            and ("Generated " if name == "catalog" else "Finished `release`") in text,
            "missing prebuilt targets",
        )
    else:
        require(not builds, "warm rebuild: " + str(builds[:8]))
    return dict(boot=boots[0], phases=phases, build_events=len(builds))


def policy(src):
    lock = tomllib.loads((src / "Cargo.lock").read_text())
    manifest = tomllib.loads((src / "Cargo.toml").read_text())
    require(
        not any(p["name"] == "ring" for p in lock["package"]),
        "ring dependency forbidden",
    )
    require(
        manifest.get("lints", {}).get("rust", {}).get("unsafe_code") == "forbid",
        "unsafe Rust must be forbidden",
    )


def prepare(tmp, name):
    policy(Path("src"))
    core.seed(tmp, INPUTS[name], 2048 if name == "catalog" else 3072)


def trial(name, bake, *, evidence_dir=None):
    return core.run_candidate(
        bake,
        partial(recipe, name),
        script(name),
        partial(prepare, name=name),
        partial(evidence, name),
        partial(small_suite.compare, name),
        small_suite.PINS[name],
        marker=name,
        evidence_dir=evidence_dir,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("project", choices=REVISIONS)
    parser.add_argument("--bake", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    print(json.dumps(trial(args.project, args.bake), sort_keys=True))
