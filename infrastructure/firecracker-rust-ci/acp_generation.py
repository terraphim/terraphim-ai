"""Offline ACP dependency disks. Caller admits the tree and holds the JSON lock."""

from contextlib import contextmanager
import json
import os
from pathlib import Path
import re
import shutil
import stat
import tempfile

import acp_trial as a
from kg_base import disk_identity, require, sha
from kg_shared_runner import private_dir
from kg_workspace import fingerprint, private_json

SCHEMA = "acp-dependencies-v1"
HEX = re.compile(r"[0-9a-f]{64}")
SIZE = 3 << 30
GUEST = "3d2b109ae88f7e5fc90a727623d2fccbc2d7c9245478d07578f988cb6f04a8dd"


def manifest_key(src: Path) -> str:
    """Compare admitted input trees without including workflow or Rust source edits."""
    require(src.is_dir() and not src.is_symlink(), "unsafe ACP source")
    inputs = {}
    for path in src.rglob("*"):
        require(not path.is_symlink(), "link in ACP source")
        name = path.relative_to(src).as_posix()
        if path.name in ("Cargo.toml", "Cargo.lock") or name in (
            ".cargo/config.toml",
            ".cargo/config",
        ):
            info = path.lstat()
            require(
                stat.S_ISREG(info.st_mode)
                and info.st_nlink == 1
                and 0 < info.st_size <= 1 << 20,
                "unsafe ACP manifest",
            )
            inputs[name] = sha(path)
    require({"Cargo.toml", "Cargo.lock"} <= inputs.keys(), "missing ACP manifests")
    return fingerprint(inputs)


def generation_key(manifests, recipe):
    return fingerprint(dict(schema=SCHEMA, manifests=manifests, recipe=recipe))


def _recipe():
    # The sealed release receipt binds the KG toolchain/root, kernel identity,
    # pinned vendor, train checker, Cargo configuration and optimized profile.
    recipe = a.base_key()
    require(
        a.MATCHED
        and recipe.get("profile") == a.PROFILE
        and recipe["guest"] == GUEST
        and recipe["fc"] == a.FC_SHA,
        "unapproved ACP bake recipe",
    )
    a.verified_disk(recipe)
    return recipe


def _sync(path):
    fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW)
    try:
        os.fsync(fd)
    finally:
        os.close(fd)


def _history(store):
    """Newest use first. Unknown or incomplete generations require operator review."""
    private_dir(store)
    files = set(store.iterdir())
    if not files:
        return []
    index = store / "current.json"
    require(index in files, "orphaned ACP generation")
    doc, _ = private_json(index)
    require(
        doc.pop("checksum", None) == fingerprint(doc)
        and set(doc) == {"schema", "entries"}
        and doc["schema"] == SCHEMA,
        "damaged ACP generation index",
    )
    entries = doc["entries"]
    require(
        type(entries) is list and 1 <= len(entries) <= 2, "invalid ACP generation count"
    )
    expected = {index}
    for entry in entries:
        require(
            isinstance(entry, dict)
            and set(entry) == {"key", "sha256", "identity"}
            and all(
                isinstance(entry[k], str) and HEX.fullmatch(entry[k])
                for k in ("key", "sha256")
            ),
            "invalid ACP generation",
        )
        disk = store / (entry["key"] + ".ext4")
        identity = disk_identity(disk)
        require(
            disk not in expected
            and identity[2] == SIZE
            and list(identity) == entry["identity"],
            "ACP generation changed",
        )
        expected.add(disk)
    require(files == expected, "unexpected ACP generation files")
    return entries


def _save(store, entries):
    record = dict(schema=SCHEMA, entries=entries)
    record["checksum"] = fingerprint(record)
    with tempfile.TemporaryDirectory(dir=store) as tmp:
        pending = Path(tmp) / "index"
        with pending.open("x") as stream:
            os.fchmod(stream.fileno(), 0o600)
            json.dump(record, stream, sort_keys=True)
            stream.flush()
            os.fsync(stream.fileno())
        os.replace(pending, store / "current.json")
    _sync(store)


def _reuse(store, key):
    entries = _history(store)
    for position, entry in enumerate(entries):
        if entry["key"] == key:
            if position:
                _save(store, entries[::-1])
            return store / (key + ".ext4")
    return None


def _publish(store, history, key, live, digest):
    require(HEX.fullmatch(key) and HEX.fullmatch(digest), "invalid ACP generation key")
    disk = store / (key + ".ext4")
    require(
        not os.path.lexists(disk) and disk_identity(live)[2] == SIZE, "unsafe candidate"
    )
    _sync(live)
    index = store / "current.json"
    prior = index.lstat() if history else None
    live.rename(disk)
    try:
        # ctime can change on rename. Record only the final sealed identity.
        entry = dict(key=key, sha256=digest, identity=list(disk_identity(disk)))
        _sync(store)
        _save(store, [entry, *history[:1]])
    except Exception:
        # Only roll back our candidate if the old index is demonstrably still
        # current. In particular, never unlink a disk after replace + failed fsync.
        try:
            current = index.lstat()
        except FileNotFoundError:
            current = None
        if current == prior:
            disk.rename(live)
            _sync(store)
        raise
    # Never delete before the new index is durable. A crash or ambiguous fsync
    # leaves extra files, which _history refuses rather than adopting or pruning.
    if len(history) == 2:
        retired = store / (history[1]["key"] + ".ext4")
        require(
            list(disk_identity(retired)) == history[1]["identity"],
            "retired disk changed",
        )
        retired.unlink()
        _sync(store)
    return disk


def _bake(tmp, src, manifests, *, guard):
    guard()
    require(sha(a.w.KERNEL) == a.w.KERNEL_SHA, "kernel changed")
    live = tmp / "live.ext4"
    # seed verifies the private vendor tree, checker and vendor.toml against
    # operator pins before constructing a fresh disk, never a previous clone.
    a.seed(tmp, live)
    tree = tmp / "input"
    shutil.copytree(src, tree / "src", symlinks=True)
    require(manifest_key(tree / "src") == manifests, "staged manifests changed")
    shutil.copyfile(a.HERE / "acp-guest.sh", tree / "init")
    require(sha(tree / "init") == GUEST, "guest script changed")
    (tree / "bake").touch()
    # launch checks network isolation, release train, phases, ACP_CLEAN and fsck.
    guard()
    _, text = a.launch(tmp, "bake", tmp / "bake.log", timeout=360, guard=guard)
    guard()
    _check_bake(text)
    live.chmod(0o400)
    before = disk_identity(live)
    require(before[2] == SIZE, "wrong dependency disk size")
    digest = sha(live)
    require(disk_identity(live) == before, "changed while sealing")
    return live, digest


def _check_bake(text):
    # The pinned guest cleans these exact packages and removes /work/project
    # before the clean unmount. No test execution is part of this generation.
    compiled = set(
        re.findall(r"^\s*Compiling (\S+) [^\n]*\(/work/project/crates/", text, re.M)
    )
    require(
        compiled == a.MEMBERS
        and "Finished `dev` profile [optimized]" in text
        and "Finished `test` profile [optimized]" in text
        and len(re.findall(r"^\s*Executable ", text, re.M)) >= 15
        and re.search(r"^\s*Removed [1-9][0-9]* files", text, re.M)
        and "test result:" not in text,
        "invalid ACP dependency bake",
    )


def proof(key: str) -> str:
    """Fingerprint only a retained, published entry with a verified disk identity."""
    for entry in _history(a.BASE / "generations"):
        if entry["key"] == key:
            return fingerprint(entry)
    raise ValueError("missing published ACP generation")


@contextmanager
def ensure(src: Path, *, guard):
    """Yield (sealed disk to reflink, key). Publish cold disks only on success."""
    guard()
    manifests = manifest_key(src)
    recipe = _recipe()
    key = generation_key(manifests, recipe)
    store = a.BASE / "generations"
    store.mkdir(mode=0o700, exist_ok=True)
    cached = _reuse(store, key)
    if cached is not None:
        yield cached, key
        return
    history = _history(store)
    with tempfile.TemporaryDirectory(dir=store) as folder:
        live, digest = _bake(Path(folder), src, manifests, guard=guard)
        identity = disk_identity(live)
        require(
            _recipe() == recipe and manifest_key(src) == manifests,
            "ACP recipe changed during bake",
        )
        guard()
        yield live, key
        require(disk_identity(live) == identity, "ACP candidate changed during use")
        guard()
        disk = _publish(store, history, key, live, digest)
    require(_reuse(store, key) == disk, "missing published generation")
