"""Offline R12: dependency reuse boundaries, not an image or VM acceptance test."""

import json
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

import kg_baked as baked
import kg_workspace as w


class InvalidationTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.cache = Path(tmp.name).resolve()
        self.project = self.cache / "project"
        self.member = self.project / "crates" / w.MEMBERS[0]
        (self.member / "src").mkdir(parents=True)
        (self.project / "Cargo.toml").write_text(
            '[workspace]\nmembers = ["crates/*"]\n'
        )
        (self.member / "Cargo.toml").write_text(
            f'[package]\nname = "{self.member.name}"\nversion = "1.0.0"\n'
        )
        (self.member / "src/lib.rs").write_text("pub const N: u8 = 1;\n")

    def manifests(self):
        return {
            str(p.relative_to(self.project)): w.sha(p)
            for p in self.project.rglob("Cargo.toml")
        }

    def test_key_binds_pinned_inputs_but_not_source_edits(self):
        root = w.sha(w.HERE / "kg-full.sh")
        manifests = self.manifests()
        key = w.dependency_key(root, manifests)
        # Independent pin: changing the reviewed lock requires updating the test.
        lock = "7600e84d9de9df21b5b377f961bb2ee0d7a157ff64c29aaebbc1892d0d00b7b7"
        self.assertEqual(
            key,
            w.fingerprint(
                [w.KERNEL_SHA, root, lock, manifests, w.sha(w.HERE / "kg_vendor.py"), 1]
            ),
        )
        (self.member / "src/lib.rs").write_text("pub const N: u8 = 2;\n")
        self.assertEqual(key, w.dependency_key(root, self.manifests()))
        self.assertEqual(key, w.dependency_key(root, dict(reversed(manifests.items()))))
        self.assertNotEqual(
            key, w.dependency_key(w.sha(w.HERE / "kg-session.sh"), manifests)
        )
        for rel in manifests:
            with self.subTest(manifest=rel):
                path = self.project / rel
                original = path.read_bytes()
                path.write_bytes(original + b"# changed\n")
                self.assertNotEqual(key, w.dependency_key(root, self.manifests()))
                path.write_bytes(original)
        (self.member / "Cargo.toml").rename(self.member / "old.toml")
        self.assertNotEqual(key, w.dependency_key(root, self.manifests()))

    def test_staged_receipt_inputs(self):
        # kg_base derives HERE from __file__. Isolate it in a new interpreter;
        # no process-global patching. The driver is only hashed, never executed.
        for name in (
            "kg_base.py",
            "kg_vendor.py",
            "kg-session.sh",
            "kg-full.sh",
            "kg-workspace.sh",
        ):
            shutil.copyfile(w.HERE / name, self.cache / name)
        shutil.copyfile(sys.executable, self.cache / "kg_workspace")

        def keys():
            return json.loads(
                subprocess.check_output(
                    [
                        sys.executable,
                        "-I",
                        "-B",
                        "-c",
                        """
import json, sys
from pathlib import Path
sys.path[:0] = [str(Path.cwd()), sys.argv[1]]
import kg_workspace as w
project = Path('project')
manifests = {str(p.relative_to(project)): w.sha(p) for p in project.rglob('Cargo.toml')}
print(json.dumps([w.receipt_inputs(project, manifests, full) for full in (True, False)]))
""",
                        str(w.HERE),
                    ],
                    cwd=self.cache,
                    timeout=10,
                )
            )

        baseline = keys()
        self.assertNotEqual(*baseline)
        (self.member / "src/lib.rs").write_text("pub const N: u8 = 3;\n")
        self.assertEqual(keys(), baseline)
        for name, changed in (
            ("kg-full.sh", [True, False]),
            ("kg-workspace.sh", [False, True]),
            ("kg-session.sh", [True, True]),
            ("kg_workspace", [True, True]),
            ("kg_vendor.py", [True, True]),
        ):
            with self.subTest(name=name):
                path = self.cache / name
                original = path.read_bytes()
                path.write_bytes(original + b"\n# changed\n")
                self.assertEqual(
                    [a != b for a, b in zip(keys(), baseline, strict=True)], changed
                )
                path.write_bytes(original)
        (self.member / "src/main.rs").write_text("fn main() {}\n")
        self.assertTrue(all(a != b for a, b in zip(keys(), baseline, strict=True)))

    def test_receipt_and_audit_must_follow_disk_identity(self):
        manifests = self.manifests()
        root_sha = w.sha(w.HERE / "kg-full.sh")
        inputs = w.dependency_key("", manifests)
        receipt = dict(schema="kg-cache-v1", inputs=inputs, kernel=[1, 2, 3, 4])
        # Sparse files exercise production size, permission and inode checks.
        # Digest fields are opaque on the warm path, just as in test_kg_receipt.
        for name, key, size in (
            ("root", w.fingerprint(root_sha), w.ROOT_MB),
            ("deps", w.dependency_key(root_sha, manifests), w.WORK_MB),
        ):
            folder = self.cache / f"{name}-{key}"
            folder.mkdir(mode=0o700)
            disk = folder / "disk.ext4"
            with disk.open("xb") as stream:
                stream.truncate(size << 20)
            disk.chmod(0o400)
            manifest = folder / "manifest.json"
            manifest.write_text(
                json.dumps(dict(key=key, size_mib=size, sha256=root_sha))
            )
            manifest.chmod(0o600)
            receipt[name] = w.layer_proof(self.cache, name, key, size)

        path = self.cache / f"verified-{inputs}.json"
        path.write_text(json.dumps(receipt))
        path.chmod(0o600)
        binding = w.fingerprint([receipt, w.LOCK, w.sha(Path(baked.__file__))])
        audit = self.cache / f"baked-{binding}.json"
        doc = dict(
            binding=binding,
            registry=370,
            git=1,
            vendor_digest=baked.VENDOR_DIGEST,
            artifacts=baked.ARTIFACTS,
        )
        audit.write_text(json.dumps(doc))
        audit.chmod(0o600)
        self.assertEqual(
            baked.baked_proof(self.cache, w.load_receipt(path, inputs)), doc
        )
        before = path.read_bytes(), audit.read_bytes()
        (self.member / "Cargo.toml").write_text("[dependencies]\n")
        with self.assertRaisesRegex(ValueError, "invalid workspace receipt"):
            w.load_receipt(path, w.dependency_key("", self.manifests()))

        deps = receipt["deps"]["key"]
        disk = self.cache / f"deps-{deps}" / "disk.ext4"
        disk.chmod(0o600)
        with disk.open("r+b") as stream:
            stream.write(b"changed")
        disk.chmod(0o400)
        self.assertEqual(disk.stat().st_ino, receipt["deps"]["identity"][1])
        with self.assertRaisesRegex(ValueError, "cache changed"):
            w.load_receipt(path, inputs)
        renewed = {
            **receipt,
            "deps": w.layer_proof(self.cache, "deps", deps, w.WORK_MB),
        }
        with self.assertRaisesRegex(ValueError, "audit-full"):
            baked.baked_proof(self.cache, renewed)
        self.assertEqual(list(self.cache.glob("baked-*.json")), [audit])
        self.assertEqual((path.read_bytes(), audit.read_bytes()), before)
