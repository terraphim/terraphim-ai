"""Read the operator-approved disk.rs from the local bare revision store."""

import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import stat
import subprocess


_SOURCE = "fcctl-core/src/snapshot/disk.rs"
_LIMIT = 128 * 1024
_COMMIT = re.compile(r"[0-9a-f]{40}")
_DIGEST = re.compile(r"[0-9a-f]{64}")


def _unique(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate approval key")
        result[key] = value
    return result


def _expected(path: Path, revision: str) -> str:
    # Check the opened file, not a path that could change between stat and open.
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(path, flags), "rb") as stream:
        info = os.fstat(stream.fileno())
        if (
            not stat.S_ISREG(info.st_mode)
            or stat.S_IMODE(info.st_mode) != 0o600
            or info.st_uid != os.geteuid()
            or info.st_nlink != 1
        ):
            raise ValueError("expected private operator approvals file")
        raw = stream.read(_LIMIT + 1)
    if len(raw) > _LIMIT:
        raise ValueError("oversized approvals file")
    try:
        doc = json.loads(raw.decode("utf-8"), object_pairs_hook=_unique)
    except (UnicodeDecodeError, json.JSONDecodeError, RecursionError):
        raise ValueError("malformed approvals JSON") from None
    if (
        not isinstance(doc, dict)
        or doc.keys() != {"schema", "repository", "revisions"}
        or doc["schema"] != "fc-disk-v1"
        or doc["repository"] != "terraphim/firecracker-rust"
        or not isinstance(doc["revisions"], dict)
    ):
        raise ValueError("invalid approvals schema")
    revisions = doc["revisions"]
    for oid, digest in revisions.items():
        if not (
            _COMMIT.fullmatch(oid)
            and isinstance(digest, str)
            and _DIGEST.fullmatch(digest)
        ):
            raise ValueError("invalid approval entry")
    if revision not in revisions:
        raise ValueError("unapproved revision")
    return revisions[revision]


def _source(repo: Path, revision: str) -> bytes:
    def git(*args):
        return subprocess.check_output(
            ["/usr/bin/git", "--no-replace-objects", "--git-dir=.", *args],
            cwd=repo,
            env={
                "PATH": "/usr/bin",
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_ALLOW_PROTOCOL": "",
                "GIT_NO_LAZY_FETCH": "1",
                "GIT_TERMINAL_PROMPT": "0",
            },
            stdin=subprocess.DEVNULL,
            stderr=subprocess.DEVNULL,
            timeout=15,
        )

    # A linked worktree or alternate object store could satisfy a missing object
    # from outside the installed pack, even with every transport disabled.
    if (
        repo.is_symlink()
        or (repo / "objects").is_symlink()
        or os.path.lexists(repo / "commondir")
        or os.path.lexists(repo / "objects/info/alternates")
        or git("rev-parse", "--is-bare-repository") != b"true\n"
    ):
        raise ValueError("expected local bare revision store")
    # Do not peel tags or use a checkout, archive filters, or mutable branch names.
    if git("cat-file", "-t", revision) != b"commit\n":
        raise ValueError("expected exact commit object")
    entry = git("ls-tree", "-z", revision, "--", _SOURCE)
    match = re.fullmatch(
        rb"100644 blob ([0-9a-f]{40})\t" + re.escape(_SOURCE.encode()) + rb"\x00", entry
    )
    if not match:
        raise ValueError("expected regular disk.rs source")
    oid = match[1].decode("ascii")
    if git("cat-file", "-t", oid) != b"blob\n":
        raise ValueError("expected disk.rs blob")
    size = int(git("cat-file", "-s", oid))
    if not 0 < size <= _LIMIT:
        raise ValueError("invalid disk.rs size")
    data = git("cat-file", "blob", oid)
    if len(data) != size:
        raise ValueError("disk.rs size changed")
    return data


def approved(directory: Path, revision: str) -> bytes:
    """Return exact approved source bytes or raise ValueError without fetching."""
    if not isinstance(revision, str) or not _COMMIT.fullmatch(revision):
        raise ValueError("expected full lowercase commit SHA")
    try:
        digest = _expected(directory / "approvals.json", revision)
        source = _source(directory / "revision", revision)
    except (OSError, subprocess.SubprocessError) as exc:
        raise ValueError("local approval or revision unavailable") from exc
    if not hmac.compare_digest(hashlib.sha256(source).hexdigest(), digest):
        raise ValueError("disk.rs digest mismatch")
    return source
