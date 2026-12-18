"""Selective replay on a private clone of the verified ACP pre-test disk."""

import hashlib
import hmac
import re
import stat

import acp_source
from acp_suite import source_inventory
import acp_trial as trial
from kg_base import require

SCRIPT = trial.HERE / "acp-select.sh"
# Cargo package names differ from the directories for core and engine-events.
DIRECTORIES = {name: name.removeprefix("terraphim-") for name in trial.MEMBERS}
PACKAGES = {directory: name for name, directory in DIRECTORIES.items()}


def _files(root):
    require(root.is_dir() and not root.is_symlink(), "unsafe ACP tree")
    result = {}
    for path in root.rglob("*"):
        info = path.lstat()
        if stat.S_ISDIR(info.st_mode):
            continue
        require(stat.S_ISREG(info.st_mode), "unsafe ACP source entry")
        name = path.relative_to(root).as_posix()
        result[name] = (
            bool(info.st_mode & 0o111),
            hashlib.sha256(path.read_bytes()).digest(),
        )
    return result


def _plan(release, incoming):
    before, after = _files(release), _files(incoming)
    changed = set()
    for name in before.keys() | after.keys():
        if before.get(name) == after.get(name):
            continue
        # acp_source.materialize already authorised the workflow blobs. Mirror
        # the workflow directory, but don't invalidate Rust for workflow edits.
        require(name not in after or not after[name][0], "executable ACP change")
        if name in acp_source.MAIN_WORKFLOWS:
            continue
        require(acp_source.RUST.fullmatch(name), "incompatible ACP change")
        changed.add(PACKAGES[name.split("/")[1]])
    return frozenset(changed)


def prepare(tree, release):
    """After acp_source.materialize, compare against the source sealed by R19."""
    require(
        hmac.compare_digest(trial.digest(release), trial.SOURCE),
        "wrong ACP release tree",
    )
    plan = _plan(release, tree / "src")
    with (tree / "packages").open("x") as out:
        for package in sorted(plan):
            print(package, file=out)
    with (tree / "init").open("xb") as out:
        out.write(SCRIPT.read_bytes())
    return plan


def _builds(text, verb):
    seen = set()
    for raw in text.splitlines():
        line = raw.strip()
        if not re.match(r"(?:Checking|Compiling)\b", line):
            continue
        row = re.fullmatch(
            r"(Checking|Compiling) ([\w-]+) v\S+ \(/work/project/crates/([\w-]+)\)",
            line,
        )
        require(
            row
            and row[1] == verb
            and DIRECTORIES.get(row[2]) == row[3]
            and row[2] not in seen,
            "external or unexpected ACP build",
        )
        seen.add(row[2])
    return seen


def check(text, plan):
    """Check cargo output after trial.launch verified shutdown and phase order."""
    require(plan <= trial.MEMBERS, "invalid ACP selection")
    text = re.sub(r"\x1b\[[0-9;:]*m", "", text)
    phases = re.split(r"^ACP_PHASE (clippy|test|done) ", text, flags=re.M)
    require(phases[1::2] == ["clippy", "test", "done"], "incomplete ACP build phases")
    before, clippy, tests, after = phases[::2]
    require(
        re.findall(r"^ACP_CLEANED (.*)$", before, re.M) == sorted(plan)
        and text.count("ACP_CLEANED ") == len(plan),
        "missing package clean",
    )
    # Check even the train phase: a rebuild outside the workspace is a miss.
    _builds(before, None)
    _builds(after, None)
    checked = _builds(clippy, "Checking")
    built = _builds(tests, "Compiling")
    require(plan <= checked and plan <= built, "changed ACP package was not rebuilt")
    require(plan or not (checked or built), "unexpected unchanged ACP rebuild")
    return dict(**source_inventory(tests), workspace_builds=len(checked | built))
