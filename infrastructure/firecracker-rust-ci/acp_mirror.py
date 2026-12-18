"""R21 independent ACP backup. Run publish|restore deps|pretest, one at a time.

The private host seal is separate from Filer data. Never transmit source receipts,
recreate the seal from a mirror, or install into the active R19 directory.
"""

from dataclasses import dataclass
import hashlib
import hmac
import json
import os
from pathlib import Path
import re
import signal
import socket
import subprocess
import sys
import tempfile
import time

import kg_mirror as m
from kg_base import disk_identity, require
from kg_distribution import _identity, _request
from kg_shared_runner import private_dir, work_lock


t = m.t
HERE = Path(__file__).resolve().parent
SHARE = t.w.HOME / ".local/share"
R19 = SHARE / "acp-r19"
STORE = SHARE / "acp-r21-mirror"
RESTORED = SHARE / "acp-r21-restore"
PATHS = {"deps": Path("acp.ext4"), "pretest": Path("r18/pretest.ext4")}
REVISION = "d3b50fa8ccedf735d5a2516efcb36d5bc9fef66a"
SIZE = 3 << 30
DIGEST = {
    "deps": "8b4ce1c25c24da3bd36daaf3d80e751c2d34898f733a518ef2ca0d18b7251434",
    "pretest": "c6e50f24035085eb1ff8c5019e0d13f7c62800b76155dc77bbe3692b193aa363",
}


def selection(args):
    require(
        len(args) == 2 and args[0] in ("publish", "restore") and args[1] in PATHS,
        "expected publish|restore deps|pretest",
    )
    return tuple(args)


@dataclass(frozen=True)
class Artifact:
    role: str
    sha256: str
    size: int = SIZE
    kind = "deps"  # R15 sparse importer and volume sizing, not a KG namespace.

    def __post_init__(self):
        require(
            self.role in PATHS
            and isinstance(self.sha256, str)
            and re.fullmatch("[0-9a-f]{64}", self.sha256)
            and type(self.size) is int
            and 0 < self.size <= SIZE,
            "invalid ACP pin",
        )

    @property
    def object_path(self):
        return f"/acp-layers/v1/{REVISION}/{self.role}/{self.sha256}.ext4"

    def approval(self):
        return dict(
            schema="acp-mirror-v1",
            revision=REVISION,
            role=self.role,
            sha256=self.sha256,
            size_bytes=self.size,
            weed_sha256=t.WEED_SHA,
        )


def _source():
    # Only publish needs ACP code, live files and the approved matched recipe.
    import acp_pretest as p

    a = p.a
    require(
        a.BASE == R19 and a.MATCHED,
        "publish requires R19 working directory and profile",
    )
    private_dir(R19)
    private_dir(R19 / "r18")
    key = a.base_key()
    require(key["fc"] == a.FC_SHA, "unknown VMM")
    parent = a.verified_disk(key)
    p.select(
        "same", dict(schema="acp-pretest-v1", parent=parent, script=a.sha(p.SCRIPT))
    )
    pretest, _ = t.w.private_json(p.PROOF)
    result = {}
    for role, doc in (("deps", parent), ("pretest", pretest)):
        identity = list(disk_identity(R19 / PATHS[role]))
        require(
            identity == doc["identity"] and identity[2] == SIZE, "stale ACP identity"
        )
        require(doc["sha256"] == DIGEST[role], "unapproved R19 image")
        result[role] = dict(
            sha256=Artifact(role, doc["sha256"]).sha256,
            identity=identity,
            recipe=t.w.fingerprint(doc["key"]),
        )
    return dict(schema="acp-r21-pair-v1", revision=REVISION, disks=result)


def _allocated():
    return t._scratch_usage(STORE) + t._scratch_usage(RESTORED)


def _seal(action):
    path = STORE / "pair.json"
    if action == "publish":
        pair = _source()
        if not os.path.lexists(path):
            m._record(path, dict(pair, checksum=t.w.fingerprint(pair)))
    sealed, _ = t.w.private_json(path)
    checksum = sealed.pop("checksum", None)
    require(
        checksum == t.w.fingerprint(sealed)
        and sealed.get("schema") == "acp-r21-pair-v1"
        and sealed.get("revision") == REVISION
        and set(sealed["disks"]) == set(PATHS),
        "invalid local ACP seal",
    )
    require(action != "publish" or pair == sealed, "R19 pair changed")
    return sealed


class _Stream:
    def __init__(self, source):
        self.source = source
        self.digest = hashlib.sha256()

    def read(self, count):
        data = self.source.read(count)
        self.digest.update(data)
        return data


def upload(item, path, identity):
    require(
        list(disk_identity(path)) == identity and identity[2] == item.size,
        "unsealed source",
    )
    flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
    with os.fdopen(os.open(path, flags), "rb") as source:
        require(_identity(source) == identity, "source replaced")
        with _request("HEAD", item) as response:
            require(response.status == 404, "object already exists or lookup failed")
        body = _Stream(source)
        with _request("PUT", item, body) as response:
            require(response.status in (200, 201, 204), "upload failed")
        require(
            _identity(source) == identity
            and list(disk_identity(path)) == identity
            and hmac.compare_digest(body.digest.hexdigest(), item.sha256),
            "upload digest or identity changed",
        )


def _recipe(role):
    # Rebind the pretest recipe to the freshly restored parent. Do not read the
    # original ACP receipts or disks here, even if they are still present.
    import acp_pretest as p

    a = p.a
    require(a.MATCHED, "matched profile required")
    key = a.base_key()
    require(key["fc"] == a.FC_SHA, "VMM changed")
    if role == "deps":
        return key
    target = RESTORED / PATHS["deps"]
    parent = verify(target, Artifact("deps", DIGEST["deps"]), key)
    return dict(schema="acp-pretest-v1", parent=parent, script=a.sha(p.SCRIPT))


def verify(target, item, key):
    """Check the fresh local disk identity against an independently approved item."""
    private_dir(target.parent)
    doc, _ = t.w.private_json(target.with_suffix(".json"))
    identity = list(disk_identity(target))
    require(
        identity[2] == item.size
        and doc == dict(key=key, sha256=item.sha256, identity=identity),
        "restored ACP disk changed",
    )
    return doc


def retain(disk, target, item, key):
    private_dir(target.parent)
    require(disk_identity(disk)[2] == item.size, "wrong restore size")
    sidecar = target.with_suffix(".json")
    if os.path.lexists(sidecar):
        raise FileExistsError(sidecar)
    os.link(disk, target, follow_symlinks=False)
    disk.unlink()
    m._record(
        sidecar, dict(key=key, sha256=item.sha256, identity=list(disk_identity(target)))
    )
    verify(target, item, key)


def _install(data, store, item):
    private_dir(data)
    m._validate_data(data)
    for entry in data.rglob("*"):
        m._sync(entry)
    m._sync(data)
    store.mkdir(mode=0o700)
    data.rename(store / "weed-data")
    m._record(store / "approval.json", item.approval())
    m._sync(store.parent)


def _child():
    plan = json.load(sys.stdin)
    require(
        os.getuid() == 0
        and plan["uid"] > 0
        and Path("/proc/self/uid_map").read_text().split()
        == ["0", str(plan["uid"]), "1"]
        and os.readlink("/proc/self/ns/net") != plan["host_net"]
        and [name for _, name in socket.if_nameindex()] == ["lo"],
        "private namespace required",
    )
    subprocess.run(["ip", "link", "set", "lo", "up"], check=True, timeout=5)
    action, role = selection(plan["command"])
    scratch = Path(plan["scratch"])
    private_dir(scratch)
    require(scratch.parent == STORE, "unexpected scratch directory")
    item = Artifact(role, DIGEST[role])
    data = (scratch if action == "publish" else STORE / role) / "weed-data"
    started = time.monotonic()
    with m._server(data, plan["fd"], item) as server:
        t._ready(server, Artifact(role, "0" * 64))
        startup = t._ms(started)
        started = time.monotonic()
        if action == "publish":
            upload(item, R19 / PATHS[role], plan["identity"])
        else:
            t._sparse_import(item, scratch, m.allowance(_allocated()))
        transfer = t._ms(started)
    print(json.dumps(dict(startup_ms=startup, transfer_ms=transfer)))


def _isolated(plan, fd, baseline):
    args = [
        "/usr/bin/unshare",
        "-Urn",
        "--pid",
        "--fork",
        "--kill-child=KILL",
        sys.executable,
        "-B",
        "-s",
        "-c",
        "from acp_mirror import _child; _child()",
    ]
    payload = json.dumps(
        dict(plan, fd=fd, uid=os.getuid(), host_net=os.readlink("/proc/self/ns/net"))
    )
    deadline = time.monotonic() + 300
    with subprocess.Popen(
        args,
        cwd=HERE,
        env=dict(t.ENV, PYTHONPATH=str(t.w.HERE)),
        pass_fds=(fd,),
        start_new_session=True,
        stdin=subprocess.PIPE,
        stdout=subprocess.PIPE,
        text=True,
    ) as worker:
        peak = 0
        try:
            while True:
                try:
                    output, _ = worker.communicate(payload, timeout=0.5)
                except subprocess.TimeoutExpired:
                    payload = None
                peak = max(peak, _allocated())
                current = t.usage()
                t.w.admit(current, t.w.LIMIT, baseline)
                require(
                    max(peak, baseline.free - current.free) < t.w.LIMIT,
                    "ACP storage limit",
                )
                require(time.monotonic() < deadline, "ACP mirror deadline exceeded")
                if worker.returncode is not None:
                    require(worker.returncode == 0, "isolated ACP transfer failed")
                    return dict(json.loads(output), sampled_peak_bytes=peak)
        finally:
            if worker.poll() is None:
                os.killpg(worker.pid, signal.SIGKILL)
                worker.wait()


def _prepare(action, item, store, target):
    for parent, create in (
        (STORE, action == "publish"),
        (RESTORED, action == "restore"),
    ):
        if create:
            parent.mkdir(mode=0o700, exist_ok=True)
        if os.path.lexists(parent):
            private_dir(parent)
            require(parent.stat().st_dev == SHARE.stat().st_dev, "wrong filesystem")
    if action == "publish":
        require(not os.path.lexists(store), "mirror already exists")
        m.allowance(_allocated(), SIZE)
        return
    private_dir(store)
    private_dir(store / "weed-data")
    require(
        t.w.private_json(store / "approval.json")[0] == item.approval(),
        "wrong ACP approval",
    )
    m._validate_data(store / "weed-data")
    m.allowance(_allocated())
    target.parent.mkdir(mode=0o700, exist_ok=True)
    private_dir(target.parent)
    require(
        not os.path.lexists(target)
        and not os.path.lexists(target.with_suffix(".json")),
        "restore target already present",
    )
    marker = RESTORED / "matched-profile"
    if not os.path.lexists(marker):
        m._record(marker, {"profile": "matched"})
    require(
        t.w.private_json(marker)[0] == {"profile": "matched"}, "wrong restore profile"
    )


def run(action, role):
    selection([action, role])
    item = Artifact(role, DIGEST[role])
    store = STORE / role
    target = RESTORED / PATHS[role]
    with work_lock():
        t.w.check_mount(
            socket.gethostname(),
            os.getuid(),
            t.w.command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", SHARE),
        )
        require(SHARE.resolve(strict=True) == SHARE, "unexpected staging root")
        baseline = t.usage()
        t.w.admit(baseline, t.w.LIMIT)
        _prepare(action, item, store, target)
        pair = _seal(action)
        require(
            all(pair["disks"][name]["sha256"] == DIGEST[name] for name in PATHS),
            "ACP pair drift",
        )
        if action == "restore":
            key = _recipe(role)
            # Compare with the original recipe using the original parent identity
            # only for the comparison; retained proofs always use new identities.
            original = key
            if role == "pretest":
                original = dict(
                    key,
                    parent=dict(
                        key["parent"], identity=pair["disks"]["deps"]["identity"]
                    ),
                )
            require(
                t.w.fingerprint(original) == pair["disks"][role]["recipe"],
                "ACP recipe drift",
            )
        with t._binary() as fd, tempfile.TemporaryDirectory(dir=STORE) as name:
            scratch = Path(name)
            plan = dict(command=[action, role], scratch=name)
            if action == "publish":
                plan["identity"] = pair["disks"][role]["identity"]
                (scratch / "weed-data").mkdir(mode=0o700)
            report = _isolated(plan, fd, baseline)
            require(_seal(action) == pair, "ACP seal changed")
            if action == "publish":
                _install(scratch / "weed-data", store, item)
            else:
                require(_recipe(role) == key, "ACP runtime changed")
                retain(scratch / "disk.ext4", target, item, key)
        require(not os.path.lexists(scratch), "scratch cleanup failed")
        t.w.admit(t.usage(), t.w.LIMIT, baseline)
        return dict(
            report,
            action=action,
            role=role,
            revision=REVISION,
            cleanup=True,
            status="published" if action == "publish" else "verified",
            sha256=item.sha256,
            size_bytes=item.size,
            persistent_bytes=_allocated(),
            weed_sha256=t.WEED_SHA,
        )


if __name__ == "__main__":
    for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(sig, t._interrupt)
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(t.ENV)
    try:
        require(os.getuid() != 0, "run as normal user")
        print(json.dumps(run(*selection(sys.argv[1:])), sort_keys=True))
    except Exception as exc:
        print(json.dumps(dict(status="failed", error=str(exc))))
        sys.exit(1)
