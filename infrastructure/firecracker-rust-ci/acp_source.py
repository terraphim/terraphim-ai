"""Fixed-ref ACP intake. Materialize Git blobs only; never use checkout filters."""

import json
import hmac
import re
from pathlib import Path
import tomllib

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


REGISTRIES = {
    "crates-io": "registry+https://github.com/rust-lang/crates.io-index",
    "terraphim": "sparse+https://git.terraphim.cloud/api/packages/terraphim/cargo/",
}


def _toml(path):
    with path.open("rb") as stream:
        return tomllib.load(stream)


def _same(left, right):
    # Python equality would treat e.g. TOML true, 1 and 1.0 as interchangeable.
    return json.dumps(left, sort_keys=True) == json.dumps(right, sort_keys=True)


def _lock(doc):
    require(
        set(doc) == {"version", "package"}
        and type(doc["version"]) is int
        and isinstance(doc["package"], list),
        "invalid ACP lock",
    )
    packages = {}
    for pkg in doc["package"]:
        require(
            isinstance(pkg, dict)
            and set(pkg) <= {"name", "version", "source", "checksum", "dependencies"},
            "invalid locked package",
        )
        key = (pkg.get("name"), pkg.get("version"), pkg.get("source"))
        require(
            all(isinstance(v, str) and v for v in key[:2])
            and (key[2] is None or key[2] in REGISTRIES.values())
            and key not in packages,
            "invalid locked identity",
        )
        deps = pkg.get("dependencies", [])
        require(
            isinstance(deps, list)
            and all(isinstance(dep, str) for dep in deps)
            and len(set(deps)) == len(deps),
            "invalid locked dependencies",
        )
        packages[key] = pkg
    return packages


def _registry_policy(before, after):
    # Only versions and checksums already approved by the pinned offline release.
    # Cargo --locked in the guest still verifies resolution and version ranges.
    old, new = _lock(before), _lock(after)
    local = {key for key in old if key[2] is None}
    require(
        before["version"] == after["version"]
        and new.keys() <= old.keys()
        and local <= new.keys(),
        "ACP lock identity changed",
    )
    names = {name for name, _, _ in local}

    def paths(pkg):
        return {
            dep for dep in pkg.get("dependencies", []) if dep.split(" ")[0] in names
        }

    refs = {ref for name, version, _ in new for ref in (name, f"{name} {version}")}
    for key, pkg in new.items():
        require(
            pkg.get("checksum") == old[key].get("checksum")
            and set(pkg.get("dependencies", [])) <= refs
            and paths(pkg) == paths(old[key]),
            "ACP checksum or path dependency changed",
        )
    return {(name, registry) for name, _, registry in old if registry}


def _dependency(name, spec, approved, workspace):
    if isinstance(spec, str):
        spec = {"version": spec}
    require(
        isinstance(spec, dict)
        and set(spec)
        <= {
            "version",
            "registry",
            "features",
            "optional",
            "default-features",
            "workspace",
        },
        "unsupported ACP dependency",
    )
    require(
        all(type(spec.get(k, False)) is bool for k in ("optional", "default-features")),
        "invalid dependency option",
    )
    features = spec.get("features", [])
    require(
        isinstance(features, list) and all(isinstance(v, str) for v in features),
        "invalid dependency features",
    )
    if "workspace" in spec:
        require(
            spec["workspace"] is True
            and name in workspace
            and not {"registry", "version"}.intersection(spec),
            "invalid inherited dependency",
        )
        _dependency(name, workspace[name], approved, {})
    else:
        version = spec.get("version")
        registry = spec.get("registry", "crates-io")
        require(
            isinstance(version, str)
            and version.strip()
            and isinstance(registry, str)
            and (name, REGISTRIES.get(registry)) in approved,
            "unapproved registry dependency",
        )
    return spec.get("optional", False)


def _manifest(before, after, approved, workspace, *, root):
    removed, added = set(), set()
    left, right = (
        (before.get("workspace"), after.get("workspace")) if root else (before, after)
    )
    require(isinstance(left, dict) and isinstance(right, dict), "missing workspace")
    sections = ("dependencies",) if root else ("dependencies", "dev-dependencies")
    for section in sections:
        old, new = left.pop(section, {}), right.pop(section, {})
        require(
            isinstance(old, dict) and isinstance(new, dict), "invalid dependency table"
        )
        for name in old.keys() | new.keys():
            if _same(old.get(name), new.get(name)):
                continue
            was = name in old and _dependency(name, old[name], approved, workspace)
            now = name in new and _dependency(name, new[name], approved, workspace)
            require(name in new or was, "required dependency removed")
            if was and not now:
                removed.add(name)
            if now and not was:
                added.add(name)
    if not root and (removed or added):
        old, new = before.pop("features", {}), after.pop("features", {})
        require(
            isinstance(old, dict) and isinstance(new, dict), "invalid feature table"
        )
        for name in old.keys() | new.keys():
            prior, current = old.get(name, []), new.get(name, [])
            require(
                all(
                    isinstance(items, list) and all(isinstance(v, str) for v in items)
                    for items in (prior, current)
                ),
                "invalid feature list",
            )
            require(
                [v for v in prior if v not in {"dep:" + dep for dep in removed}]
                == [v for v in current if v not in {"dep:" + dep for dep in added}]
                and (name in old or current)
                and (name in new or prior),
                "unrelated ACP feature change",
            )
    require(_same(before, after), "ACP manifest structure changed")


def _manifest_policy(release, dest, changed):
    old, new = _toml(release / "Cargo.lock"), _toml(dest / "Cargo.lock")
    approved = _registry_policy(old, new)
    workspace = _toml(release / "Cargo.toml")["workspace"].get("dependencies", {})
    for name in changed - {"Cargo.lock"}:
        _manifest(
            _toml(release / name),
            _toml(dest / name),
            approved,
            workspace,
            root=name == "Cargo.toml",
        )


def compatible(base, current, *, manifests=False):
    for name in base.keys() | current.keys():
        if base.get(name) != current.get(name):
            if (
                manifests
                and name in base
                and name in current
                and (
                    name in {"Cargo.toml", "Cargo.lock"}
                    or (
                        name.count("/") == 2
                        and name.endswith("/Cargo.toml")
                        and RUST.fullmatch(
                            name.removesuffix("Cargo.toml") + "src/lib.rs"
                        )
                    )
                )
            ):
                require(current[name][0] == "100644", "executable manifest")
                continue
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
    compatible(expected, current, manifests=True)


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
        compatible(base, current, manifests=True)
    for name in base.keys() ^ current.keys():
        require(
            not re.fullmatch(
                r"crates/[^/]+/src/(?:lib|main|bin/[^/]+(?:/main)?)\.rs", name
            ),
            "ACP target topology changed",
        )
    dest.mkdir()
    for name, (mode, oid, size) in current.items():
        path = dest / name
        path.parent.mkdir(parents=True, exist_ok=True)
        data = git("cat-file", "blob", oid)
        require(len(data) == size, "short ACP blob")
        with path.open("xb") as f:
            f.write(data)
        path.chmod(0o755 if mode == "100755" else 0o644)
    changed = {
        name
        for name in current
        if Path(name).name in ("Cargo.toml", "Cargo.lock")
        and base.get(name) != current[name]
    }
    if changed:
        import acp_trial as a

        release = a.BASE / "src"
        require(
            not release.is_symlink()
            and hmac.compare_digest(a.digest(release), a.SOURCE),
            "wrong ACP release tree",
        )
        _manifest_policy(release, dest, changed)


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
