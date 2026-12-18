"""ACP intake policy and optional offline materialization of the reviewed tree."""

import hashlib
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest

import acp_source as source
from kg_shared_source import _Git

OID = "a" * 40
ENTRY = ("100644", OID, 1)
LIB = "crates/protocol-core/src/lib.rs"
REPO = os.environ.get("ACP_AUTO_REPO")


def row(path, *, mode="100644", kind="blob", oid=OID, size=1):
    return f"{mode} {kind} {oid} {size:7}\t{path}\0".encode()


class SourcePolicy(unittest.TestCase):
    def test_revision_is_a_full_nonzero_lowercase_sha(self):
        self.assertTrue(source.valid(source.BASE))
        for value in (
            None,
            42,
            OID.encode(),
            "",
            "0" * 40,
            OID.upper(),
            OID[:-1],
            OID + "0",
            OID + "\n",
            "g" * 40,
        ):
            with self.subTest(value=value):
                self.assertFalse(source.valid(value))

    def test_parse_regular_and_executable_blobs(self):
        raw = row(LIB) + row("scripts/train-check.sh", mode="100755", size=0)
        self.assertEqual(
            source.files(raw),
            {LIB: ENTRY, "scripts/train-check.sh": ("100755", OID, 0)},
        )

    def test_reject_unsafe_or_malformed_entries(self):
        for path in (
            "",
            "/file",
            "./file",
            "x/../file",
            "x//file",
            "x/.git/config",
            "x/./file",
            "x/",
            "café",
            "a\tb",
        ):
            with self.subTest(path=path), self.assertRaises(ValueError):
                source.files(row(path))
        for raw in (
            b"",
            b"broken\0",
            row(LIB) * 2,
            row(LIB, mode="120000"),
            row(LIB, mode="160000", kind="commit"),
            row(LIB, kind="tree"),
            row(LIB, oid="0" * 40),
            row(LIB, size=-1),
            row(LIB, size="-"),
        ):
            with self.subTest(raw=raw), self.assertRaises(ValueError):
                source.files(raw)

    def test_inclusive_file_count_blob_and_total_limits(self):
        mib = 1 << 20
        count = b"".join(row(f"f{i}") for i in range(512))
        total = b"".join(row(f"f{i}", size=mib) for i in range(8))
        self.assertEqual(len(source.files(count)), 512)
        self.assertEqual(len(source.files(total)), 8)
        for raw in (count + row("extra"), total + row("extra"), row(LIB, size=mib + 1)):
            with self.assertRaises(ValueError):
                source.files(raw)

    def test_compatible_rust_add_edit_delete_and_unchanged_metadata(self):
        fixed = {"Cargo.lock": ENTRY, "scripts/train-check.sh": ("100755", OID, 1)}
        for member in (
            "adapters",
            "core",
            "decision-trace",
            "demo",
            "engine-events",
            "knowledge",
            "raptorq",
            "runner",
        ):
            for tail in ("src/module/file_2.rs", "tests/dedup_conflict.rs"):
                name = f"crates/protocol-{member}/{tail}"
                before = {**fixed, name: ENTRY}
                after = {**fixed, name: ("100644", "b" * 40, 2)}
                with self.subTest(name=name):
                    source.compatible(fixed, before)
                    source.compatible(before, after)
                    source.compatible(after, fixed)

    def test_non_source_changes_and_executable_rust_are_forbidden(self):
        for path in (
            "Cargo.toml",
            "Cargo.lock",
            ".cargo/config.toml",
            ".gitea/workflows/acp-shadow.yml",
            "scripts/train-check.sh",
            "crates/protocol-core/build.rs",
            "crates/protocol-core/Cargo.toml",
            "crates/protocol-extra/src/lib.rs",
            "crates/protocol-core/src/../lib.rs",
            "crates/protocol-core/tests/fixture.json",
            "crates/protocol-core/examples/demo.rs",
        ):
            for old, new in (
                ({}, {path: ENTRY}),
                ({path: ENTRY}, {}),
                ({path: ENTRY}, {path: ("100644", "c" * 40, 1)}),
            ):
                with self.subTest(path=path), self.assertRaises(ValueError):
                    source.compatible(old, new)
        for old in ({}, {LIB: ENTRY}):
            with self.assertRaises(ValueError):
                source.compatible(old, {LIB: ("100755", OID, 1)})


class MainPolicy(unittest.TestCase):
    def test_only_both_reviewed_workflows_and_member_source(self):
        release = {"Cargo.lock": ENTRY, ".gitea/workflows/ci.yml": ENTRY}
        reviewed = {k: ("100644", v, 1) for k, v in source.MAIN_WORKFLOWS.items()}
        current = {**release, **reviewed, LIB: ENTRY}
        source.main_policy(release, current)
        for path in reviewed:
            for value in [None, ENTRY, ("100755", reviewed[path][1], 1)]:
                changed = current.copy()
                if value is None:
                    del changed[path]
                else:
                    changed[path] = value
                with (
                    self.subTest(path=path, value=value),
                    self.assertRaises(ValueError),
                ):
                    source.main_policy(release, changed)
        with self.assertRaises(ValueError):
            source.main_policy(release, {**current, "Cargo.toml": ENTRY})
        with self.assertRaises(ValueError):
            source.compatible(release, current)


@unittest.skipUnless(REPO, "set ACP_AUTO_REPO to an absolute local acp-auto worktree")
class LocalGit(unittest.TestCase):
    def test_materialize_reviewed_base_from_isolated_objects(self):
        checkout = Path(REPO)
        self.assertTrue(checkout.is_absolute() and checkout.is_dir())
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            bare = root / "intake.git"
            (bare / "objects").mkdir(parents=True)
            git = _Git(bare, bare)
            env = dict(git.env, GIT_ALLOW_PROTOCOL="", GIT_OPTIONAL_LOCKS="0")
            del env["GIT_DIR"], env["GIT_OBJECT_DIRECTORY"]

            def local(*args, data=b""):
                return subprocess.check_output(
                    ["/usr/bin/git", "-c", "core.hooksPath=/dev/null", *args],
                    cwd=checkout,
                    env=env,
                    input=data,
                    timeout=20,
                )

            # Transfer just BASE, its root tree and recursive tree/blob objects.
            # No clone, fetch, alternate store, index or ref writes in the checkout.
            objects = local("rev-parse", source.BASE, source.BASE + "^{tree}")
            objects += local("ls-tree", "-rt", "--format=%(objectname)", source.BASE)
            pack = local("pack-objects", "--stdout", data=objects)
            subprocess.run(
                ["/usr/bin/git", "index-pack", "--stdin"],
                input=pack,
                cwd=bare,
                env=dict(git.env, GIT_ALLOW_PROTOCOL=""),
                stdout=subprocess.DEVNULL,
                timeout=20,
                check=True,
            )
            (bare / "shallow").write_text(source.BASE + "\n")
            git("update-ref", "refs/heads/intake", source.BASE)
            dest = root / "src"
            with self.assertRaisesRegex(ValueError, "stale ACP assignment"):
                source.materialize(git, OID, dest)
            self.assertFalse(dest.exists())
            source.materialize(git, source.BASE, dest)
            expected = source.files(local("ls-tree", "-rlz", source.BASE))
            actual = {
                p.relative_to(dest).as_posix(): p
                for p in dest.rglob("*")
                if p.is_file()
            }
            self.assertIn(LIB, actual)
            self.assertEqual(actual.keys(), expected.keys())
            for name, path in actual.items():
                mode, oid, size = expected[name]
                data = path.read_bytes()
                self.assertEqual(len(data), size, name)
                self.assertEqual(
                    stat.S_IMODE(path.stat().st_mode), int(mode, 8) & 0o777, name
                )
                blob = f"blob {size}\0".encode() + data
                self.assertEqual(
                    hashlib.sha1(blob, usedforsecurity=False).hexdigest(), oid, name
                )
            with self.assertRaises(FileExistsError):
                source.materialize(git, source.BASE, dest)
