"""KG_ROTATION_LINUX=1 python3 -B -s -m unittest -v test_kg_rotation_linux"""

import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from checkpoint_preflight import status_lock
from kg_shared_cache import publish, select

BINDING = "1" * 64


def checkpoint(saved, label):
    # Keep the production 4 GiB disk contract, but format only 8192 x 4 KiB.
    # Reformat the same inode so later writes exercise copy-on-write isolation.
    if not saved.exists():
        with saved.open("xb") as stream:
            stream.truncate(4 << 30)
    saved.chmod(0o600)
    subprocess.run(
        ["mkfs.ext4", "-q", "-F", "-b", "4096", "-L", label, saved, "8192"],
        check=True,
        timeout=30,
    )
    saved.chmod(0o400)


def volume_label(disk):
    # ext4 s_volume_name in the primary superblock; no mount privileges needed.
    with disk.open("rb") as stream:
        stream.seek(1024 + 0x78)
        return stream.read(16).rstrip(b"\0").decode("ascii")


@unittest.skipUnless(
    sys.platform == "linux" and os.environ.get("KG_ROTATION_LINUX") == "1",
    "requires Linux and KG_ROTATION_LINUX=1",
)
class RotationLinuxTests(unittest.TestCase):
    def test_btrfs_reflink_rotation(self):
        with tempfile.TemporaryDirectory(prefix="kg-rotation-", dir=Path.home()) as tmp:
            root = Path(tmp).resolve()
            filesystem = subprocess.check_output(
                ["/usr/bin/stat", "-f", "-c", "%T", root], text=True, timeout=10
            ).strip()
            self.assertEqual(filesystem, "btrfs", "requires a Btrfs home directory")
            cache = root / "store"
            cache.mkdir(mode=0o700)
            saved = root / "checkpoint.ext4"
            with status_lock(root / "lock.json"):
                self.assertEqual(select(cache, BINDING, "a" * 40), (None, "seed"))
                # Expected most-recent distinct revisions, including promotion,
                # repeat publication and eviction. Labels identify actual bytes.
                labels = {}
                for step, recent in enumerate(("a", "ba", "cba", "bca", "bca", "dbc")):
                    key = recent[0]
                    labels[key] = f"{key}-{step}"
                    checkpoint(saved, labels[key])
                    publish(cache, BINDING, key * 40, saved)
                    disks = set()
                    for candidate in "abcd":
                        disk, mode = select(cache, BINDING, candidate * 40)
                        hit = candidate in recent
                        self.assertEqual(mode, "binary" if hit else "cache")
                        self.assertEqual(
                            volume_label(disk), labels[candidate if hit else key]
                        )
                        self.assertFalse(saved.samefile(disk))
                        self.assertEqual(disk.stat().st_mode, 0o100400)
                        disks.add(disk)
                    self.assertEqual(len(disks), len(recent))
                    self.assertEqual(set(cache.glob("*.ext4")), disks)

                # Invalid ext4 of the correct logical size must not evict a good image.
                before = {key: select(cache, BINDING, key * 40) for key in "abcd"}
                saved.unlink()
                with saved.open("xb") as stream:
                    stream.truncate(4 << 30)
                saved.chmod(0o400)
                with self.assertRaises(subprocess.CalledProcessError) as failure:
                    publish(cache, BINDING, "e" * 40, saved)
                self.assertEqual(Path(failure.exception.cmd[0]).name, "e2fsck")
                self.assertEqual(set(cache.glob("*.ext4")), disks)
                for key, expected in before.items():
                    self.assertEqual(select(cache, BINDING, key * 40), expected)
        self.assertFalse(root.exists())
