"""Offline R28 proof checks. Only the archived disk identity is host-specific."""

import hashlib
import json
import os
from pathlib import Path
import tempfile
import unittest

from checkpoint_preflight import status_lock
from kg_base import disk_identity, sha
from kg_workspace import fingerprint
import small_auto as auto

ROOT = Path(
    os.environ.get(
        "SMALL_PAIR_FIXTURES",
        Path(__file__).resolve().parents[4]
        / "terraphim-ai/.docs/runner-checkpoints-r28",
    )
)


def write(path, doc):
    path.write_text(json.dumps(doc, sort_keys=True))
    path.chmod(0o600)


@unittest.skipUnless(
    (ROOT / "catalog/live/prepared.json").is_file(),
    "set SMALL_PAIR_FIXTURES to the R28 archive",
)
class AutomaticProof(unittest.TestCase):
    def fixture(self, project):
        live = ROOT / project / "live"
        raw = (live / "candidate.json").read_bytes()
        candidate = json.loads(raw)
        prepared = json.loads((live / "prepared.json").read_bytes())
        self.assertEqual(prepared["receipt"], hashlib.sha256(raw).hexdigest())
        key = candidate["key"]
        self.assertEqual(key["project"], project)
        self.assertTrue(auto.valid(key["revision"]))
        size = (3 if project == "meta" else 2) << 30
        self.assertEqual(candidate["identity"][2], size)

        root = Path(self.enterContext(tempfile.TemporaryDirectory())).resolve()
        self.enterContext(status_lock(root / "status.json"))
        folder = root / key["revision"]
        folder.mkdir(mode=0o700)
        # Rebind metadata to a private sparse file; no image content or VM needed.
        disk = folder / "candidate.ext4"
        with disk.open("xb") as file:
            file.truncate(size)
        disk.chmod(0o400)
        candidate["identity"] = list(disk_identity(disk))
        write(folder / "candidate.json", candidate)
        prepared["receipt"] = sha(folder / "candidate.json")
        write(folder / "prepared.json", prepared)
        bake = folder / "bake.log"
        bake.write_bytes((live / "bake.log").read_bytes())
        bake.chmod(0o600)
        return folder, key, prepared

    def test_run_binding_and_recovery(self):
        for project in ("catalog", "meta"):
            with self.subTest(project=project):
                folder, key, prepared = self.fixture(project)
                run = prepared["run"]
                seal = fingerprint([sha(folder / "prepared.json"), prepared["receipt"]])
                cold = dict(
                    prepared=True,
                    prepare_seconds=prepared["seconds"],
                    local_builds=prepared["build_events"],
                )
                hit = dict(prepared=False, prepare_seconds=0.0, local_builds=0)
                for current, expected in (
                    (run, cold),
                    (str(int(run) + 1), hit),
                    (run, cold),
                ):
                    self.assertEqual(self.proof(folder, key, current), (seal, expected))
                # Reassigning the original preparation also changes its proof.
                write(folder / "prepared.json", prepared | {"run": str(int(run) + 1)})
                changed, extra = self.proof(folder, key, run)
                self.assertNotEqual(changed, seal)
                self.assertEqual(extra, hit)

    def test_preparation_drift(self):
        for project in ("catalog", "meta"):
            folder, key, prepared = self.fixture(project)
            for change in (
                dict(receipt="0" * 64),
                dict(run="01"),
                dict(seconds=0.0),
                dict(seconds=541.0),
                dict(seconds=True),
                dict(build_events=0),
            ):
                with self.subTest(project=project, change=change):
                    write(folder / "prepared.json", prepared | change)
                    with self.assertRaises(ValueError):
                        self.proof(folder, key, prepared["run"])

    def test_private_receipts_required(self):
        for project in ("catalog", "meta"):
            folder, key, prepared = self.fixture(project)
            for name in ("prepared.json", "candidate.json"):
                with self.subTest(project=project, name=name):
                    path = folder / name
                    path.chmod(0o644)
                    with self.assertRaises(ValueError):
                        self.proof(folder, key, prepared["run"])
                    path.chmod(0o600)

    def test_recipe_bake_and_disk_drift(self):
        for project in ("catalog", "meta"):
            folder, key, prepared = self.fixture(project)
            run = prepared["run"]
            for field in ("policy", "parent", "guest"):
                with (
                    self.subTest(project=project, field=field),
                    self.assertRaises(ValueError),
                ):
                    self.proof(folder, key | {field: "0" * 64}, run)
            bake = folder / "bake.log"
            original = bake.read_bytes()
            bake.write_bytes(original.replace(b"SMALL_CLEAN", b"SMALL_ABORT"))
            with self.assertRaises(ValueError):
                self.proof(folder, key, run)
            bake.write_bytes(original)
            disk = folder / "candidate.ext4"
            disk.rename(folder / "old.ext4")
            with disk.open("xb") as file:
                file.truncate((folder / "old.ext4").stat().st_size)
            disk.chmod(0o400)
            with self.assertRaises(ValueError):
                self.proof(folder, key, run)

    def proof(self, folder, key, run):
        return auto._proof(key["project"], key["revision"], run, folder, key)
