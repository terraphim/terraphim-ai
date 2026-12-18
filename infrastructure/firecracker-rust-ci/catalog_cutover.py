"""Offline tree qualification only; no checkout, runner admission or deployment."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess

from kg_base import require
from small_trial import INPUTS, REVISIONS

BASE = "7dffdcb96d83b248aaa834c857dac0a7d2656f8a"
SHADOW = ".gitea/workflows/catalog-shadow.yml"
NATIVE = ".gitea/workflows/native-ci.yml"


def _git(repo, *args):
    return subprocess.check_output(
        ["/usr/bin/git", *args],
        cwd=repo,
        timeout=10,
        stdin=subprocess.DEVNULL,
        stderr=subprocess.PIPE,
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


def _tree(repo, sha):
    # Read Git objects, never an archive with export-ignore filters or a dirty checkout.
    records = _git(repo, "ls-tree", "-r", "-l", "-z", sha).rstrip(b"\0").split(b"\0")
    require(len(records) == 11, "unexpected Catalog tree size")
    tree = {}
    for record in records:
        header, path = record.split(b"\t", 1)
        mode, kind, oid, size = header.decode("ascii").split()
        name = path.decode("utf-8")
        require(
            name not in tree
            and kind == "blob"
            and mode == "100644"
            and 0 <= int(size) <= 1024 * 1024,
            "unexpected Catalog file",
        )
        data = _git(repo, "cat-file", "blob", oid)
        require(len(data) == int(size), "truncated Catalog blob")
        tree[name] = (mode, data)
    return tree


def _digest(tree):
    # Same framing and path order as acp_trial.digest, used by core_trial.seed.
    digest = hashlib.sha256()
    for name in sorted(tree, key=Path):
        digest.update(name.encode() + b"\0" + hashlib.sha256(tree[name][1]).digest())
    return digest.hexdigest()


def _check(original, proposed):
    require(
        REVISIONS["catalog"] == BASE and _digest(original) == INPUTS["catalog"]["src"],
        "Catalog baked source drift",
    )
    # Byte-exact replacements also freeze job labels, commands, timeouts, native
    # PRs and manual fallback. Dispatch ref admission belongs to the listener.
    expected = original.copy()
    for name, old, new in (
        (
            SHADOW,
            b"    branches: [task/catalog-fc-shadow]\n",
            b"    branches: [main]\n",
        ),
        (
            NATIVE,
            b"  push:\n  pull_request:\n  workflow_dispatch:\n",
            b"  push:\n    branches-ignore: [main]\n  pull_request:\n  workflow_dispatch:\n",
        ),
    ):
        mode, body = original[name]
        require(body.count(old) == 1, "unexpected baked Catalog trigger")
        expected[name] = (mode, body.replace(old, new))
    require(proposed == expected, "not the reviewed Catalog workflow-only cutover")
    project = {
        name: value for name, value in proposed.items() if name not in (SHADOW, NATIVE)
    }
    return dict(
        project_files=len(project),
        project_digest=_digest(project),
        baked_source=INPUTS["catalog"]["src"],
        proposed_source=_digest(proposed),
    )


def qualify(repo: Path, commit: str) -> dict:
    """Check a local commit against the exact reviewed routing change, including merge trees."""
    require(
        re.fullmatch(r"[0-9a-f]{7,40}|HEAD", commit),
        "expected a local commit ID or HEAD",
    )
    sha = (
        _git(repo, "rev-parse", "--verify", commit + "^{commit}")
        .decode("ascii")
        .strip()
    )
    require(
        re.fullmatch("[0-9a-f]{40}", sha)
        and (commit == "HEAD" or sha.startswith(commit)),
        "ambiguous Catalog commit",
    )
    return dict(sha=sha, baked_sha=BASE, **_check(_tree(repo, BASE), _tree(repo, sha)))


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path)
    parser.add_argument("commit")
    args = parser.parse_args()
    try:
        print(json.dumps(qualify(args.repo, args.commit), sort_keys=True))
    except (ValueError, OSError, subprocess.SubprocessError) as exc:
        parser.error(str(exc))
