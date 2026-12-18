"""Prove the Meta shadow revision adds only the approved workflow to sealed inputs."""

import hashlib
import hmac
import os
from pathlib import Path
import subprocess

from kg_base import require
import small_trial

REVISION = "5df7fa2afa5a3f370306b13a39989ac1f032a87c"
WORKFLOW = ".gitea/workflows/meta-shadow.yml"
BLOB = "c55776a860f9682291f6a42484d30819106acd87"


def _git(repo, *args):
    return subprocess.check_output(
        ["/usr/bin/git", *args],
        cwd=repo,
        env=dict(
            PATH="/usr/bin:/bin",
            LC_ALL="C",
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_NO_REPLACE_OBJECTS="1",
            GIT_NO_LAZY_FETCH="1",
            GIT_ALLOW_PROTOCOL="",
            GIT_TERMINAL_PROMPT="0",
        ),
        stdin=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
        timeout=15,
    )


def _digest(repo, parent):
    # Match acp_trial.digest's component-wise Path ordering and raw file bytes.
    # Read objects directly: no checkout, filters, export attributes or hooks.
    records = _git(repo, "ls-tree", "-rz", "--full-tree", parent)
    blobs = []
    for row in records.rstrip(b"\0").split(b"\0"):
        header, name = row.split(b"\t", 1)
        mode, kind, oid = header.split()
        require(kind == b"blob" and mode in (b"100644", b"100755"), "unsafe Meta entry")
        blobs.append((Path(name.decode()), oid.decode()))
    digest = hashlib.sha256()
    for path, oid in sorted(blobs):
        data = _git(repo, "cat-file", "blob", oid)
        digest.update(path.as_posix().encode() + b"\0" + hashlib.sha256(data).digest())
    return digest.hexdigest()


def _verify(repo, revision, parent, expected):
    # Raw commit headers, not history traversal (shallow boundaries or grafts).
    headers = _git(repo, "cat-file", "commit", revision).split(b"\n\n", 1)[0]
    parents = [line[7:] for line in headers.splitlines() if line.startswith(b"parent ")]
    require(parents == [parent.encode()], "unexpected Meta parent")
    delta = _git(
        repo,
        "diff-tree",
        "-r",
        "-z",
        "--no-renames",
        "--no-abbrev",
        "--raw",
        "--ignore-submodules=none",
        parent,
        revision,
    )
    require(
        delta == f":000000 100644 {'0' * 40} {BLOB} A\0{WORKFLOW}\0".encode(),
        "unexpected Meta workflow delta",
    )
    # diff-tree alone can list an absent blob in a partial object store.
    workflow = _git(repo, "cat-file", "blob", BLOB)
    require(
        hmac.compare_digest(
            hashlib.sha256(workflow).hexdigest(),
            "10bfe82d3b0a42caff3701b1888c277a1e0c94f9f52ebf0d57cbbe80ad53c326",
        ),
        "wrong Meta workflow blob",
    )
    digest = _digest(repo, parent)
    require(hmac.compare_digest(digest, expected), "sealed Meta source mismatch")
    return digest


def verify(repo):
    """Return the verified parent source digest, independent of the working tree."""
    return _verify(
        repo, REVISION, small_trial.REVISIONS["meta"], small_trial.INPUTS["meta"]["src"]
    )
