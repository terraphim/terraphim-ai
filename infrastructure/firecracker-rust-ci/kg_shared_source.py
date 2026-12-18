"""Public KG pilot and protected-main intake. Caller holds the shared work lock through checkout."""

import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import signal
import subprocess
import tempfile
import time

from kg_base import HERE, require
from kg_full import REF
from kg_shadow import REPO
from kg_workspace import MEMBERS
from kg_shared_refresh import refresh_request

URL = f"https://git.terraphim.cloud/{REPO}.git"
MAIN_REF = "refs/heads/main"
MAIN_WORKFLOW = ".gitea/workflows/kg-shared.yml"
MAIN_WORKFLOW_SHA256 = (
    "a84c2ecc2bc3be45afe9e863530b76ffd795e7fe7af49fc046947e1a6882de79"
)
MANIFESTS = {"Cargo.toml", *(f"crates/{member}/Cargo.toml" for member in MEMBERS)}
MAX_COMMITS = 128
SHA = re.compile(r"[0-9a-f]{40}")
SOURCE = re.compile(
    r"crates/([^/]+)/(src|tests)/(?:[A-Za-z0-9_-]+/)*[A-Za-z0-9_-]+\.rs"
)


class _Git:
    """Use the existing object store; only the fixed fetch sees user Git config."""

    def __init__(self, folder, repo):
        self.end = time.monotonic() + 60
        self.folder = folder
        self.env = dict(
            PATH="/usr/bin",
            HOME=str(folder),
            LC_ALL="C",
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_TERMINAL_PROMPT="0",
            GIT_NO_LAZY_FETCH="1",
            GIT_NO_REPLACE_OBJECTS="1",
        )
        for path in (repo, repo / "objects"):
            info = path.lstat()
            require(
                path.resolve() == path
                and path.is_dir()
                and info.st_uid == os.getuid()
                and not info.st_mode & 0o022,
                "unsafe object store",
            )
        for name in ("info/alternates", "info/http-alternates"):
            require(
                not os.path.lexists(repo / "objects" / name), "external object store"
            )
        self("init", "--bare", "--quiet", "--template=", "--object-format=sha1", ".")
        self.env.update(GIT_DIR=str(folder), GIT_OBJECT_DIRECTORY=str(repo / "objects"))

    def _fetch_env(self):
        # Git alone resolves the operator's configured noninteractive helper.
        env = dict(
            self.env,
            HOME=os.environ["HOME"],
            GIT_ASKPASS="/usr/bin/false",
            GIT_ALLOW_PROTOCOL="https",
        )
        del env["GIT_CONFIG_GLOBAL"]
        return env

    def fetch(self, *, main=False):
        env = self._fetch_env()
        # --get-url expands insteadOf locally without contacting the server.
        resolved = self._run(env, "ls-remote", "--get-url", URL)
        require(resolved == URL.encode() + b"\n", "KG URL rewrite refused")
        self._run(
            env,
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-recurse-submodules",
            "--no-write-fetch-head",
            "--no-auto-maintenance",
            URL,
            (MAIN_REF if main else REF) + ":refs/heads/intake",
        )

    def __call__(self, *args):
        return self._run(dict(self.env, GIT_ALLOW_PROTOCOL=""), *args)

    def _run(self, env, *args):
        remaining = self.end - time.monotonic()
        require(remaining > 0, "source intake deadline")
        proc = subprocess.Popen(
            [
                "/usr/bin/git",
                "-c",
                "core.hooksPath=/dev/null",
                "-c",
                "credential.interactive=false",
                "-c",
                "http.followRedirects=false",
                "-c",
                f"http.{URL}.followRedirects=false",
                "-c",
                "fetch.fsckObjects=true",
                "-c",
                "gc.auto=0",
                *args,
            ],
            cwd=self.folder,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            start_new_session=True,
        )
        try:
            out, _ = proc.communicate(timeout=remaining)
        except BaseException:
            try:
                os.killpg(proc.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            proc.wait()
            raise
        require(proc.returncode == 0, "source Git operation failed")
        return out


class DependencyChange(ValueError):
    """A new dependency generation is required; never build it in the job."""


def _main_workflow(git, tip):
    entry = git("ls-tree", "-l", "-z", tip, "--", MAIN_WORKFLOW)
    meta, _, name = entry.partition(b"\t")
    require(name == MAIN_WORKFLOW.encode() + b"\0", "missing main workflow")
    mode, kind, oid, size = meta.split()
    require(
        mode == b"100644" and kind == b"blob" and 0 < int(size) <= 8192,
        "unsafe main workflow",
    )
    data = git("cat-file", "blob", oid.decode("ascii"))
    require(
        hmac.compare_digest(hashlib.sha256(data).hexdigest(), MAIN_WORKFLOW_SHA256),
        "unreviewed main workflow",
    )
    return oid


def _changes(git, parent, commit, *, workflow_oid=None, allow_manifest=False):
    manifest_changed = False
    raw = git(
        "diff-tree",
        "-r",
        "--no-commit-id",
        "--raw",
        "-z",
        "--no-renames",
        "--no-ext-diff",
        "--no-textconv",
        parent,
        commit,
    )
    fields = raw.split(b"\0")
    require(fields.pop() == b"", "truncated source diff")
    for header, name in zip(fields[::2], fields[1::2], strict=True):
        old, new, previous_oid, oid, change = header.split()
        require(
            (old, new, change)
            in {
                (b":000000", b"100644", b"A"),
                (b":100644", b"100644", b"M"),
                (b":100644", b"000000", b"D"),
            },
            "unsafe source entry",
        )
        path = name.decode("ascii")
        # Only the initial addition of the reviewed tip blob is exceptional.
        if path == MAIN_WORKFLOW and change == b"A" and oid == workflow_oid:
            continue
        # Exact one-way removal of native push in the reviewed manual fallback.
        # Never accept a different command, label, reverse edit or pilot change.
        if (
            workflow_oid is not None
            and path == ".gitea/workflows/native-ci.yml"
            and change == b"M"
            and previous_oid == b"fd4aa528892121120e2add2b48db5778c4c7e31b"
            and oid == b"130d70a16c89f730d08dcbd755bcd491fe959ab7"
        ):
            continue
        if allow_manifest and change == b"M" and path in MANIFESTS:
            manifest_changed = True
            continue
        if (
            Path(path).name in ("Cargo.toml", "Cargo.lock")
            or path in (".cargo/config", ".cargo/config.toml")
            or (change != b"M" and re.fullmatch(r"crates/[^/]+/src/main\.rs", path))
        ):
            raise DependencyChange("dependency inputs outside KG source policy")
        match = SOURCE.fullmatch(path)
        require(
            match and match[1] in MEMBERS and not path.endswith("/build.rs"),
            "change outside KG Rust sources",
        )
    return manifest_changed


def _verify(git, tip, revision, baseline, *, main=False, allow_manifest=False):
    require(not (main and allow_manifest), "manifest refresh is pilot only")
    manifest_changed = False
    workflow_oid = None
    if main:
        require(tip == revision, "not the current main tip")
        # The operator's original pin predates the workflow (dry run only).
        if tip != baseline:
            workflow_oid = _main_workflow(git, tip)
    # Check the branch suffix too: a merged side branch must not establish reachability.
    chain = git(
        "rev-list", "--first-parent", "--parents", f"--max-count={MAX_COMMITS + 1}", tip
    )
    current = tip
    selected = False
    for line in chain.decode("ascii").splitlines():
        commit, *parents = line.split()
        require(commit == current, "disconnected KG history")
        selected |= commit == revision
        if commit == baseline:
            require(selected, "revision outside reviewed branch")
            return manifest_changed
        # Compare the entire landed tree against the previous main tree, not
        # Git's combined merge diff or the contents of the topic branch alone.
        if main:
            require(parents, "reviewed baseline not on main")
        else:
            require(len(parents) == 1, "nonlinear pilot history")
        current = parents[0]
        if selected:
            # Never short-circuit validation after seeing a manifest edit.
            manifest_changed |= _changes(
                git,
                current,
                commit,
                workflow_oid=workflow_oid,
                allow_manifest=allow_manifest,
            )
    raise ValueError("baseline not reached within KG history limit")


def _admit(git, tip, revision, baseline, *, main=False, allow_manifest=False):
    try:
        return _verify(
            git, tip, revision, baseline, main=main, allow_manifest=allow_manifest
        )
    except DependencyChange:
        report = refresh_request(HERE / "revision", baseline, revision)
        # One bounded private diagnostic, outside both the guest and the cache.
        # Even a reverted manifest edit breaks this generation's ancestry.
        report["blocked_by_history"] = True
        with tempfile.NamedTemporaryFile(dir=HERE, mode="w", delete=False) as f:
            json.dump(report, f, sort_keys=True)
            f.flush()
            os.fsync(f.fileno())
        os.replace(f.name, HERE / "refresh-request.json")
        raise


def stage(revision, baseline, *, main=False, allow_manifest=False) -> bool:
    """Stage the exact SHA. True requires offline generation checks before execution.

    The flag records edits anywhere between baseline and revision, even if
    reverted. It is not proof of manifest compatibility with the operator lock.
    """
    require(
        type(allow_manifest) is bool and not (main and allow_manifest),
        "invalid manifest policy",
    )
    require(type(main) is bool, "invalid branch selection")
    for value in (revision, baseline):
        require(isinstance(value, str) and SHA.fullmatch(value), "expected full SHA")
    repo = HERE / "revision"
    with tempfile.TemporaryDirectory(dir=HERE) as tmp:
        git = _Git(Path(tmp), repo)
        require(
            git("cat-file", "-t", baseline) == b"commit\n", "missing reviewed baseline"
        )
        if not main and revision == baseline:
            return False
        # The reviewed commit is the trust boundary, even if its parents were
        # deliberately omitted from the operator's shallow object store.
        (git.folder / "shallow").write_text(baseline + "\n", encoding="ascii")
        # An operator may already have staged this exact branch tip. Merely
        # finding an arbitrary commit in the object database is not sufficient.
        local = repo / REF
        if not main and local.is_file():
            require(
                local.resolve() == local and local.stat().st_size <= 41,
                "unsafe branch ref",
            )
            if local.read_bytes() in (revision.encode(), (revision + "\n").encode()):
                return _admit(
                    git, revision, revision, baseline, allow_manifest=allow_manifest
                )
        # Advertise the local reviewed history for negotiation. Only the fixed branch
        # is fetched; raw task SHAs never become refspecs or proof of membership.
        git("update-ref", "refs/heads/reviewed", baseline)
        # Main must confirm the current tip even for the trusted baseline.
        git.fetch(main=main)
        tip = git("rev-parse", "--verify", "refs/heads/intake").decode("ascii").strip()
        require(SHA.fullmatch(tip), "invalid KG branch")
        return _admit(
            git, tip, revision, baseline, main=main, allow_manifest=allow_manifest
        )
