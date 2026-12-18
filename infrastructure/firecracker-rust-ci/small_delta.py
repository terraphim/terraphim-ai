"""Offline, nonempty source overlays for the two sealed small-project disks."""

import hashlib
import hmac
import os
from pathlib import Path
import re
import shutil
import subprocess

from kg_base import require
import small_trial

_SHA = re.compile("[0-9a-f]{40}")
_RUST = re.compile(r"(?:src|tests)/(?:[a-zA-Z0-9_-]+/)*[a-zA-Z0-9_-]+\.rs")


def _git(repo, *args, data=b""):
    return subprocess.check_output(
        ["/usr/bin/git", *args],
        cwd=repo,
        input=data,
        stderr=subprocess.PIPE,
        timeout=10,
        env=dict(
            PATH="/usr/bin:/bin",
            LC_ALL="C",
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_OPTIONAL_LOCKS="0",
            GIT_TERMINAL_PROMPT="0",
            GIT_ALLOW_PROTOCOL="",
            GIT_NO_LAZY_FETCH="1",
            GIT_NO_REPLACE_OBJECTS="1",
        ),
    )


def _entries(repo, sha):
    require(
        _git(repo, "cat-file", "-t", sha) == b"commit\n", "expected a commit object"
    )
    raw = _git(repo, "ls-tree", "--full-tree", "-r", "-l", "-z", sha)
    entries = {}
    total = 0
    for row in raw.rstrip(b"\0").split(b"\0"):
        header, path = row.split(b"\t", 1)
        mode, kind, oid, size = header.decode("ascii").split()
        name = path.decode("utf-8")
        require(
            kind == "blob"
            and mode in ("100644", "100755")
            and _SHA.fullmatch(oid)
            and name not in entries,
            "unsafe small-project entry",
        )
        size = int(size)
        total += size
        require(
            0 <= size <= 1 << 20 and total <= 8 << 20 and len(entries) < 128,
            "oversize small-project tree",
        )
        entries[name] = (mode, oid, size)
    return entries


def _blob(repo, entry):
    _, oid, size = entry
    data = _git(repo, "cat-file", "blob", oid)
    require(
        len(data) == size
        and hmac.compare_digest(
            _git(repo, "hash-object", "--no-filters", "--stdin", data=data),
            (oid + "\n").encode(),
        ),
        "wrong Git blob",
    )
    return data


def _digest(repo, entries):
    # Match acp_trial.digest, including component-wise Path ordering. Git modes
    # are checked separately because they aren't encoded by that digest.
    h = hashlib.sha256()
    for name in sorted(entries, key=Path):
        h.update(
            name.encode() + b"\0" + hashlib.sha256(_blob(repo, entries[name])).digest()
        )
    return h.hexdigest()


def _changes(project, base, current):
    require(base.keys() == current.keys(), "small-project file set changed")
    changed = []
    for name in sorted(base):
        require(base[name][0] == current[name][0], "small-project mode changed")
        if base[name] != current[name]:
            require(
                _RUST.fullmatch(name)
                or (project == "catalog" and name == "data/catalog.json"),
                "frozen small-project input changed",
            )
            changed.append(name)
    require(changed, "empty small-project delta")
    return changed


def stage(repo: Path, project: str, revision: str, dest: Path) -> list[str]:
    """Verify local Git objects and write only allowed replacements to a new directory."""
    require(
        isinstance(project, str)
        and project in ("catalog", "meta")
        and isinstance(revision, str)
        and _SHA.fullmatch(revision),
        "invalid small-project assignment",
    )
    if os.path.lexists(dest):
        raise FileExistsError(dest)
    base = _entries(repo, small_trial.REVISIONS[project])
    require(
        hmac.compare_digest(_digest(repo, base), small_trial.INPUTS[project]["src"]),
        "sealed small-project source mismatch",
    )
    current = _entries(repo, revision)
    changed = _changes(project, base, current)
    dest.mkdir(mode=0o700)
    try:
        for name in changed:
            path = dest / name
            path.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
            with path.open("xb") as file:
                file.write(_blob(repo, current[name]))
                os.fchmod(file.fileno(), int(current[name][0], 8) & 0o777)
    except BaseException:
        shutil.rmtree(dest)
        raise
    return changed


_WORKFLOWS = {
    "catalog": "5d8d4a953ca52638481ab24d1f5b1f1c62ad9e328d4e40fbb3053bcfcf84b035",
    "meta": "52c9537261e51cd9e52ab947435b7838e71616228e03b8dc1e3c6051862c89f3",
}


def _workflow_tree(project, before, after):
    path = f".gitea/workflows/{project}-shadow.yml"
    entry = after.get(path)
    require(
        entry is not None
        and entry[0] == "100644"
        and (path in before) == (project == "catalog")
        and before.get(path) != entry
        and after == before | {path: entry},
        "not a workflow-only layer change",
    )
    return entry


def verify_workflow(repo: Path, project: str) -> str:
    """Bind a reviewed workflow child to its exact source pin, without resolving refs."""
    import small_layer

    require(project in _WORKFLOWS, "invalid layer project")
    pin = small_layer.PINS[project]
    revision, workflow = pin["revision"], pin["workflow"]
    require(_SHA.fullmatch(revision) and _SHA.fullmatch(workflow), "invalid layer pin")
    # Read actual headers, not a history walk that may stop at a shallow boundary.
    header = _git(repo, "cat-file", "commit", workflow).split(b"\n\n", 1)[0]
    parents = [row for row in header.split(b"\n") if row.startswith(b"parent ")]
    require(parents == [b"parent " + revision.encode()], "wrong layer workflow parent")
    entry = _workflow_tree(project, _entries(repo, revision), _entries(repo, workflow))
    require(
        hmac.compare_digest(
            hashlib.sha256(_blob(repo, entry)).hexdigest(), _WORKFLOWS[project]
        ),
        "wrong layer workflow content",
    )
    return workflow
