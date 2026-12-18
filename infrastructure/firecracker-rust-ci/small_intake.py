"""R27-relative source overlays for the fixed Catalog and Meta auto branches."""

import hashlib
import hmac
import os
from pathlib import Path
import re
import shutil

from acp_source import _Git, valid
from kg_base import require
import small_delta as delta
import small_layer

URLS = {
    "catalog": "https://git.terraphim.cloud/terraphim/grok-build-model-catalog.git",
    "meta": "https://git.terraphim.cloud/terraphim/meta-skill.git",
}
WORKFLOWS = {
    "catalog": "fe5eba532138ab0f3bc9fe0b1446f22c1d077b901a7636f937780f6968536781",
    "meta": "0e945905b002222e43118bfc70b5052a0352af58661c34afd8cbd021cea3a870",
}


def _assignment(project, revision, dest):
    require(
        isinstance(project, str) and project in URLS and valid(revision),
        "invalid auto assignment",
    )
    if os.path.lexists(dest):
        raise FileExistsError(dest)


def _overlay(repo, project, base, current, dest):
    workflow = f".gitea/workflows/{project}-shadow.yml"
    require(base.keys() == current.keys(), "auto file set changed")
    changed = []
    for name in sorted(base):
        require(base[name][0] == current[name][0], "auto mode changed")
        if name == workflow or base[name] == current[name]:
            continue
        require(
            re.fullmatch(r"tests/[A-Za-z0-9_-]+\.rs", name)
            or (project == "catalog" and name in ("src/lib.rs", "data/catalog.json")),
            "frozen auto input changed",
        )
        changed.append(name)
    require(
        workflow in base
        and base[workflow] != current[workflow]
        and current[workflow][0] == "100644"
        and hmac.compare_digest(
            hashlib.sha256(delta._blob(repo, current[workflow])).hexdigest(),
            WORKFLOWS[project],
        ),
        "wrong auto workflow",
    )
    # The reviewed workflow switch is mandatory, but never copied into the guest.
    dest.mkdir(mode=0o700)
    try:
        for name in changed:
            path = dest / name
            path.parent.mkdir(mode=0o700, exist_ok=True)
            with path.open("xb") as stream:
                stream.write(delta._blob(repo, current[name]))
                os.fchmod(stream.fileno(), int(current[name][0], 8) & 0o777)
    except BaseException:
        shutil.rmtree(dest)
        raise
    return changed


def stage(repo: Path, project: str, revision: str, dest: Path) -> list[str]:
    """Preflight existing local objects; a worktree's HEAD and index are irrelevant."""
    _assignment(project, revision, dest)
    anchor = small_layer.PINS[project]["workflow"]
    require(
        revision != anchor
        and delta._git(repo, "merge-base", anchor, revision)
        == (anchor + "\n").encode(),
        "not an R27 descendant",
    )
    return _overlay(
        repo,
        project,
        delta._entries(repo, anchor),
        delta._entries(repo, revision),
        dest,
    )


def _tip(repo, project, revision, dest):
    require(
        delta._git(repo, "rev-parse", "refs/heads/intake")
        == (revision + "\n").encode(),
        "stale auto assignment",
    )
    return stage(repo, project, revision, dest)


def fetch(tmp: Path, project: str, revision: str, dest: Path) -> list[str]:
    """Fetch only the fixed auto branch into a fresh private bare repository."""
    _assignment(project, revision, dest)
    url = URLS[project]
    repo = tmp / "repo"
    repo.mkdir(mode=0o700)
    (repo / "objects").mkdir(mode=0o700)
    git = _Git(repo, repo)
    env = git._fetch_env()
    require(
        git._run(env, "ls-remote", "--get-url", url) == url.encode() + b"\n",
        "auto URL rewrite",
    )
    git._run(
        env,
        "-c",
        f"http.{url}.followRedirects=false",
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--no-auto-maintenance",
        "--depth=128",
        url,
        f"refs/heads/task/{project}-fc-auto:refs/heads/intake",
    )
    return _tip(repo, project, revision, dest)
