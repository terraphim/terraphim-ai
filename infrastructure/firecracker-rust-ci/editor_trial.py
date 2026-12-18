"""Editor workspace and WASM compilation only, not browser execution or Trunk."""

import argparse
import json
import os
from pathlib import Path
import re
import tomllib
from uuid import UUID

import core_trial as core
import editor_suite
from kg_base import require
import small_trial

REVISION = "b20b3a28243c0583395d89b2876a990030bae79e"
SCRIPT = Path(__file__).resolve().with_name("editor-guest.sh")
NATIVE = "e880faf096c1133232e17b5094eb79a4c49c19fdaa61dce2d636aa36dfd3c8d4"
INPUTS = dict(
    src="19ae7735b570e883a66036876f91764aa260a3a1a72203513696e975e57759d1",
    tool="f98136471aaddef8240c4b5f0a13d80e83a7b69a864796a91610607c56001a49",
    vendor="522bb6ab05af6335d31dff7e8db6e352a9c3741a85052a775bcbbb3454657667",
    tools="196504c2dbbee60a12c7f5b65f6cb1ed8a9905316ac8540502ee28773da00166",
)
MEMBERS = {
    "terraphim_alternatives",
    "terraphim_lab",
    "terraphim_lsp_core",
    "terraphim_rolegraph_browser",
}


def policy(src):
    small_trial.policy(src)
    root = tomllib.loads((src / "Cargo.toml").read_text())
    require(
        set(root["workspace"]["members"]) == {".", *("crates/" + m for m in MEMBERS)},
        "unexpected Editor workspace",
    )
    for member in MEMBERS:
        doc = tomllib.loads((src / "crates" / member / "Cargo.toml").read_text())
        require(
            doc.get("lints", {}).get("rust", {}).get("unsafe_code") == "forbid",
            "unsafe Rust in " + member,
        )


def prepare(tmp, scratch):
    policy(Path("src"))
    core.seed(tmp, INPUTS, 4096, scratch=scratch)


def wasm(text):
    binaries = re.findall(
        r"^\s*Executable ((?:unittests )?[\w./-]+\.rs) \([^()]+/wasm32-unknown-unknown/debug/deps/[\w-]+-[a-f0-9]{16}\.wasm\)$",
        text,
        re.M,
    )
    require(
        len(set(binaries)) == len(binaries) == 70, "incomplete Editor WASM compilation"
    )
    return sorted(binaries)


def evidence(text, bake):
    phases = re.findall(r"^EDITOR_PHASE (\w+) ([\d.]+)", text, re.M)
    boots = re.findall(r"^EDITOR_BOOT (.+)$", text, re.M)
    require(
        [p for p, _ in phases] == "fmt fetch clippy test wasm done".split()
        and len(boots) == 1
        and UUID(boots[0]).version == 4
        and text.splitlines().count("EDITOR_CLEAN") == 1
        and "EDITOR_ABORT" not in text,
        "incomplete Editor guest",
    )
    events = re.findall(r"^\s*(Compiling|Checking|Documenting) (\S+)", text, re.M)
    if bake:
        require(
            all(
                ("Compiling", m) in events
                for m in MEMBERS | {"terraphim-editor", "wasm-bindgen"}
            )
            and ("Checking", "terraphim-editor") in events
            and "test result:" not in text,
            "missing Editor compilation",
        )
    else:
        require(not events, "unexpected Editor rebuild")
    return dict(
        boot=boots[0],
        phases=phases,
        build_events=len(events),
        wasm_targets=len(wasm(text)),
    )


def compare(native, guest):
    require(wasm(native) == wasm(guest), "different Editor WASM targets")
    return editor_suite.compare(native, guest)


def trial(bake, *, scratch=False):
    return core.run_candidate(
        bake,
        lambda: core.key(SCRIPT, REVISION, INPUTS),
        SCRIPT,
        lambda tmp: prepare(tmp, scratch),
        evidence,
        compare,
        NATIVE,
        marker="editor",
        scratch=scratch,
    )


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--bake", action="store_true")
    parser.add_argument("--tmpfs", action="store_true")
    args = parser.parse_args()
    os.umask(0o077)
    print(json.dumps(trial(args.bake, scratch=args.tmpfs), sort_keys=True))
