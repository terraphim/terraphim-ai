"""Offline R16 qualification: python3 -B -s kg_mirror_replay.py (no promotion)."""

import json
import os
from pathlib import Path
import signal
import socket
import sys
import tempfile

import kg_generation as generation
import kg_mirror as mirror
import kg_workspace as w
from kg_base import check_disk, disk_identity, require
from kg_distribution_trial import ENV, LAYERS, _interrupt
from kg_ram_trial import CASES
from kg_shared_runner import private_dir, work_lock

REVISION = "0f42255985bd41f519b4e078d014a1412b68bbba"
INPUTS = "f538a369a061521ed5961e235f469518776df414b374e0a6f8a6b39bb5440ef1"


def restored_proof(store, kind):
    """Only admit a retained, pinned mirror disk; never consult a live receipt."""
    private_dir(store)
    key, mb = LAYERS[kind]
    proof = w.layer_proof(store, kind, key, mb)
    path = store / f"{kind}-{key}" / "manifest.json"
    doc, digest = w.private_json(path)
    require(
        digest == proof["manifest"]
        and doc
        == dict(mirror.approval(mirror.layer(kind)), identity=proof["identity"]),
        f"unapproved restored {kind}",
    )
    return proof


def _write(path, doc):
    with path.open("x") as output:
        os.fchmod(output.fileno(), 0o600)
        json.dump(doc, output, sort_keys=True)


def _stage(store, scratch, kind, source):
    key, mb = LAYERS[kind]
    folder = scratch / f"{kind}-{key}"
    folder.mkdir(mode=0o700)
    disk = folder / "disk.ext4"
    w.clone(store / folder.name / disk.name, disk)
    disk.chmod(0o400)
    before = disk_identity(disk)
    require(
        before[2] == mb << 20 and w.sha(disk) == source["sha256"],
        f"{kind} digest mismatch",
    )
    check_disk(disk)
    _write(
        folder / "manifest.json", dict(key=key, size_mib=mb, sha256=source["sha256"])
    )
    proof = w.layer_proof(scratch, kind, key, mb)
    require(
        proof["identity"] == list(before) and restored_proof(store, kind) == source,
        f"{kind} changed during qualification",
    )
    return proof


def _validate(audit, run):
    for result, status in ((audit, "verified"), (run, "passed")):
        require(
            result["status"] == status
            and result["root_hit"] is True
            and result["deps_hit"] is True
            and result["root_key"] == LAYERS["root"][0]
            and result["dependency_key"] == LAYERS["deps"][0]
            and result["baked"] == audit["baked"],
            "mirror audit/replay mismatch",
        )
    # Main differs from the reviewed 57561 tree only in workflow files.
    require(
        run["cleanup"] is True
        and run["restores"] == 0
        and run["compiled"] == sorted(w.MEMBERS)
        and run["tests"] == len(run["cases"]) == 16
        and w.fingerprint(run["cases"]) == CASES["a"],
        "invalid main replay evidence",
    )


def replay():
    with work_lock():
        live = w.CACHE
        private_dir(live)
        w.check_mount(
            socket.gethostname(),
            os.getuid(),
            w.command("findmnt", "-n", "-o", "TARGET,FSTYPE", "-T", live),
        )
        store = live / "mirror-restore-v1"
        sources = {kind: restored_proof(store, kind) for kind in LAYERS}
        baseline = generation._usage()
        with (
            generation._budget(baseline),
            tempfile.TemporaryDirectory(dir=live, prefix="mirror-replay-") as tmp,
        ):
            scratch = Path(tmp)
            private_dir(scratch)
            with generation._isolated(scratch):
                kernel = w.kernel_identity()
                require(
                    w.sha(w.KERNEL) == w.KERNEL_SHA and w.kernel_identity() == kernel,
                    "kernel drift",
                )
                receipt = dict(schema="kg-cache-v1", inputs=INPUTS, kernel=kernel)
                for kind, source in sources.items():
                    w.admit(generation._usage(), w.LIMIT)
                    receipt[kind] = _stage(store, scratch, kind, source)
                # execute derives the input and dependency keys from the pinned checkout.
                # Only this exact receipt exists; audit generates its own baked proof.
                path = scratch / f"verified-{INPUTS}.json"
                _write(path, receipt)
                audit, run = {}, {}
                w.execute(REVISION, False, audit, full=True, audit=True)
                w.execute(REVISION, False, run, full=True)
                _validate(audit, run)
                require(
                    w.load_receipt(path, INPUTS) == receipt
                    and w.kernel_identity() == kernel,
                    "replay receipt drift",
                )
        require(
            w.CACHE == live and not os.path.lexists(scratch), "scratch cleanup failed"
        )
        require(
            all(restored_proof(store, k) == p for k, p in sources.items()),
            "restored layers changed",
        )
        w.admit(generation._usage(), w.LIMIT, baseline)
        return dict(
            run,
            sha=REVISION,
            inputs=INPUTS,
            audit=audit["status"],
            layer_sha256={k: p["sha256"] for k, p in sources.items()},
        )


def main():
    require(
        sys.platform == "linux" and os.getuid() != 0 and len(sys.argv) == 1,
        "requires unprivileged Linux user and no arguments",
    )
    for sig in (signal.SIGTERM, signal.SIGHUP, signal.SIGINT):
        signal.signal(sig, _interrupt)
    os.umask(0o077)
    os.environ.clear()
    os.environ.update(ENV, CARGO_NET_OFFLINE="true")
    print(json.dumps(replay(), sort_keys=True, allow_nan=False))


if __name__ == "__main__":
    main()
