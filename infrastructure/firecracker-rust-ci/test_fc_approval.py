"""Exercise approvals against real, unreferenced objects in a temporary bare Git DB."""

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

from fc_approval import approved


SOURCE = b"// disk.rs\nfn disk() {}\n"


class ApprovalTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.repo = self.root / "revision"
        self.policy = self.root / "approvals.json"
        self.repo.mkdir()
        self.git("init", "--quiet", "--bare", "--object-format=sha1")
        self.revision = self.make_revision(SOURCE)
        self.allow(self.revision, SOURCE)

    def git(self, *args, data=b""):
        return (
            subprocess.check_output(
                ["/usr/bin/git", *args],
                input=data,
                cwd=self.repo,
                env={
                    "PATH": "/usr/bin",
                    "GIT_CONFIG_NOSYSTEM": "1",
                    "GIT_CONFIG_GLOBAL": os.devnull,
                },
                timeout=10,
            )
            .decode()
            .strip()
        )

    def make_revision(self, source, mode="100644", filename="disk.rs"):
        oid = self.git("hash-object", "-w", "--stdin", data=source)
        kind = "blob"
        for name in (filename, "snapshot", "src", "fcctl-core"):
            oid = self.git("mktree", data=f"{mode} {kind} {oid}\t{name}\n".encode())
            mode, kind = "040000", "tree"
        identity = "Test <test@example.invalid> 1700000000 +0000"
        obj = f"tree {oid}\nauthor {identity}\ncommitter {identity}\n\nfixture\n"
        return self.git(
            "hash-object", "-t", "commit", "-w", "--stdin", data=obj.encode()
        )

    def allow(self, revision, source):
        self.document = {
            "schema": "fc-disk-v1",
            "repository": "terraphim/firecracker-rust",
            "revisions": {revision: hashlib.sha256(source).hexdigest()},
        }
        self.policy.write_text(json.dumps(self.document), encoding="utf-8")
        self.policy.chmod(0o600)

    def test_exact_blob_and_size_limit(self):
        self.assertEqual(approved(self.root, self.revision), SOURCE)
        for size in (128 * 1024, 128 * 1024 + 1, 0):
            data = b"x" * size
            revision = self.make_revision(data)
            self.allow(revision, data)
            if size == 128 * 1024:
                self.assertEqual(approved(self.root, revision), data)
            else:
                with self.assertRaises(ValueError):
                    approved(self.root, revision)

    def test_private_regular_single_link_only(self):
        for mode in (0o400, 0o640, 0o700, 0o1600):
            self.policy.chmod(mode)
            with self.assertRaises(ValueError):
                approved(self.root, self.revision)
        self.policy.chmod(0o600)
        other = self.root / "other"
        os.link(self.policy, other)
        with self.assertRaises(ValueError):
            approved(self.root, self.revision)
        self.policy.unlink()
        self.policy.symlink_to(other)
        with self.assertRaises(ValueError):
            approved(self.root, self.revision)
        self.policy.unlink()
        with self.assertRaises(ValueError):
            approved(self.root, self.revision)
        os.mkfifo(self.policy, 0o600)
        with self.assertRaises(ValueError):
            approved(self.root, self.revision)

    def test_reject_entire_invalid_policy_and_duplicates(self):
        doc = self.document
        revisions = doc["revisions"]
        original = json.dumps(doc)
        entry = json.dumps(revisions)[1:-1]
        for bad in (
            "",
            "{",
            "[]",
            "{}",
            original + original,
            original.replace("{", '{"schema":"fc-disk-v1",', 1),
            original.replace(entry, f"{entry},{entry}"),
            json.dumps(dict(doc, schema="fc-disk-v2")),
            json.dumps(dict(doc, repository="other/firecracker-rust")),
            json.dumps(dict(doc, extra=False)),
            json.dumps(dict(doc, revisions={})),
            json.dumps(dict(doc, revisions=[])),
            json.dumps(dict(doc, revisions={**revisions, "A" * 40: "0" * 64})),
            json.dumps(dict(doc, revisions={**revisions, "a" * 40: "A" * 64})),
            json.dumps(dict(doc, revisions={**revisions, "a" * 40: None})),
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                self.policy.write_text(bad, encoding="utf-8")
                approved(self.root, self.revision)

    def test_revision_must_be_approved_exact_commit(self):
        for ref in (
            "HEAD",
            "--help",
            self.revision.upper(),
            self.revision[:-1],
            self.revision + "^{}",
            self.make_revision(b"other"),
        ):
            with self.assertRaises(ValueError):
                approved(self.root, ref)
        blob = self.git("hash-object", "--stdin", data=SOURCE)
        tag = self.git(
            "hash-object",
            "-t",
            "tag",
            "-w",
            "--stdin",
            data=(
                f"object {self.revision}\ntype commit\ntag fixture\n"
                "tagger Test <test@example.invalid> 1700000000 +0000\n\ntest\n"
            ).encode(),
        )
        for ref in (blob, tag, "0" * 40):
            self.allow(ref, SOURCE)
            with self.assertRaises(ValueError):
                approved(self.root, ref)

    def test_no_replacements_or_digest_substitution(self):
        replacement = self.make_revision(b"replacement")
        self.git("replace", self.revision, replacement)
        self.assertEqual(approved(self.root, self.revision), SOURCE)
        self.allow(self.revision, b"replacement")
        with self.assertRaises(ValueError):
            approved(self.root, self.revision)

    def test_local_bare_store_only(self):
        self.git("config", "core.bare", "false")
        with self.assertRaises(ValueError):
            approved(self.root, self.revision)
        self.git("config", "core.bare", "true")
        objects = self.repo / "objects"
        external = self.root / "external"
        objects.rename(external)
        (objects / "info").mkdir(parents=True)
        (objects / "info/alternates").write_text(f"{external}\n", encoding="utf-8")
        with self.assertRaises(ValueError):
            approved(self.root, self.revision)

    def test_fixed_path_and_mode(self):
        for revision in (
            self.make_revision(SOURCE, "100755"),
            self.make_revision(SOURCE, "120000"),
            self.make_revision(SOURCE, filename="other.rs"),
        ):
            self.allow(revision, SOURCE)
            with self.assertRaises(ValueError):
                approved(self.root, revision)
