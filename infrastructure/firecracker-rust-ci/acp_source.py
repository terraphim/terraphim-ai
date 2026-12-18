"""Fixed-ref ACP intake. Materialize Git blobs only; never use checkout filters."""

import re
from pathlib import Path

from kg_base import require
from kg_shared_source import _Git

URL = "https://git.terraphim.cloud/terraphim/agent-communication-protocol.git"
REF = "refs/heads/task/acp-fc-auto"
BASE = "9ccfe0704af3733a237abb54cfc7eae478eff5fd"
MAIN_REF = "refs/heads/main"
RELEASE = "a71a9d0077538b14c3161ad97608fdfdc43e00dd"
MAIN_WORKFLOWS = {
    ".gitea/workflows/ci.yml": "e210a925bd7f63a84166cac006e517cb5de10013",
    ".gitea/workflows/acp-shadow.yml": "2ab3ddbe104a3c1b11552311baa53b11550b1dbe",
}
RUST = re.compile(
    r"crates/protocol-(?:adapters|core|decision-trace|demo|engine-events|knowledge|raptorq|runner)/(?:src|tests)/(?:[a-zA-Z0-9_-]+/)*[a-zA-Z0-9_-]+\.rs"
)


def valid(revision):
    return (
        isinstance(revision, str)
        and revision != "0" * 40
        and bool(re.fullmatch("[0-9a-f]{40}", revision))
    )


def files(raw):
    entries = {}
    total = 0
    for row in raw.removesuffix(b"\0").split(b"\0"):
        meta, name = row.decode("ascii").split("\t")
        mode, kind, oid, size = meta.split()
        require(
            kind == "blob" and mode in ("100644", "100755") and valid(oid),
            "unexpected ACP entry",
        )
        require(
            name not in entries
            and not Path(name).is_absolute()
            and not {"", ".", "..", ".git"}.intersection(name.split("/")),
            "unsafe source path",
        )
        total += int(size)
        require(
            len(entries) < 512 and 0 <= int(size) <= 1 << 20 and total <= 8 << 20,
            "ACP source budget",
        )
        entries[name] = (mode, oid, int(size))
    return entries


def compatible(base, current):
    for name in base.keys() | current.keys():
        if base.get(name) != current.get(name):
            require(
                RUST.fullmatch(name)
                and (name not in current or current[name][0] == "100644"),
                "ACP change outside Rust source policy",
            )


def main_policy(base, current):
    # The proposed main workflow changes exactly two files. Require both blobs
    # even when Gitea creates a new merge commit instead of fast-forwarding.
    expected = dict(base)
    for path, oid in MAIN_WORKFLOWS.items():
        require(
            path in current and current[path][:2] == ("100644", oid),
            "unreviewed main workflow",
        )
        expected[path] = current[path]
    compatible(expected, current)


def materialize(git, revision, dest, *, main=False):
    require(
        valid(revision)
        and git("rev-parse", "refs/heads/intake").strip() == revision.encode(),
        "stale ACP assignment",
    )
    anchor = RELEASE if main else BASE
    git("merge-base", "--is-ancestor", anchor, revision)
    base = files(git("ls-tree", "-rlz", anchor))
    current = files(git("ls-tree", "-rlz", revision))
    if main:
        main_policy(base, current)
    else:
        compatible(base, current)
    dest.mkdir()
    for name, (mode, oid, size) in current.items():
        path = dest / name
        path.parent.mkdir(parents=True, exist_ok=True)
        data = git("cat-file", "blob", oid)
        require(len(data) == size, "short ACP blob")
        with path.open("xb") as f:
            f.write(data)
        path.chmod(0o755 if mode == "100755" else 0o644)


def fetch(tmp, revision, dest, *, main=False):
    require(valid(revision), "invalid ACP revision")
    repo = tmp / "repo"
    (repo / "objects").mkdir(parents=True, mode=0o700)
    git = _Git(repo, repo)
    env = git._fetch_env()
    require(
        git._run(env, "ls-remote", "--get-url", URL) == URL.encode() + b"\n",
        "ACP URL rewrite",
    )
    git._run(
        env,
        "-c",
        f"http.{URL}.followRedirects=false",
        "fetch",
        "--quiet",
        "--no-tags",
        "--no-recurse-submodules",
        "--no-write-fetch-head",
        "--no-auto-maintenance",
        "--depth=128",
        URL,
        (MAIN_REF if main else REF) + ":refs/heads/intake",
    )
    materialize(git, revision, dest, main=main)
