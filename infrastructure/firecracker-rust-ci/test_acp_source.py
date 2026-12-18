"""ACP intake policy and optional offline materialization of the reviewed tree."""

import hashlib
import io
import os
from pathlib import Path
import stat
import subprocess
import sys
import tarfile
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

    def test_generation_accepts_only_existing_member_manifests_and_root_lock(self):
        for path in ("Cargo.toml", "Cargo.lock", "crates/protocol-core/Cargo.toml"):
            before = {path: ENTRY}
            updated = {path: ("100644", "d" * 40, 83)}
            source.compatible(before, updated, manifests=True)
            for old, new in (
                (before, {}),
                ({}, updated),
                (before, {path: ("100755", "a" * 40, 1)}),
            ):
                with self.assertRaises(ValueError):
                    source.compatible(old, new, manifests=True)
        for path in (
            ".cargo/config.toml",
            "crates/unknown/Cargo.toml",
            "crates/protocol-core/build.rs",
        ):
            with self.assertRaises(ValueError):
                source.compatible(
                    {path: ENTRY}, {path: ("100644", "a" * 40, 83)}, manifests=True
                )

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


class ManifestPolicy(unittest.TestCase):
    root = """[workspace]
members = ["crates/*"]
[workspace.dependencies]
serde = "1"
[profile.release]
opt-level = 3
"""
    member = """[package]
name = "engine"
version = "3.0.0"
[features]
default = []
tsify = ["dep:tsify", "dep:wasm-bindgen"]
[dependencies]
core = { path = "../core" }
serde = { workspace = true }
tsify = { version = "0.5", optional = true }
wasm-bindgen = { version = "0.2", optional = true }
"""
    lock = """version = 4
[[package]]
name = "engine"
version = "3.0.0"
dependencies = ["core", "serde", "tsify", "wasm-bindgen"]
[[package]]
name = "core"
version = "3.0.0"
""" + "".join(
        f'''[[package]]
name = "{name}"
version = "{version}"
source = "{source.REGISTRIES["crates-io"]}"
checksum = "{"a" * 64}"
'''
        for name, version in [
            ("serde", "1.0.5"),
            ("tsify", "0.5.1"),
            ("wasm-bindgen", "0.2.99"),
        ]
    )

    def policy(self, *, root=None, member=None, lock=None):
        with tempfile.TemporaryDirectory() as tmp:
            before, after = Path(tmp) / "src", Path(tmp) / "current"
            path = "crates/protocol-engine-events/Cargo.toml"
            changed = set()
            for name, old, new in [
                ("Cargo.toml", self.root, root),
                (path, self.member, member),
                ("Cargo.lock", self.lock, lock),
            ]:
                for dest in (before, after):
                    (dest / name).parent.mkdir(exist_ok=True, parents=True)
                    (dest / name).write_text(
                        old if dest == before or new is None else new
                    )
                if new is not None:
                    changed.add(name)
            source._manifest_policy(before, after, changed)

    def test_pilot_removes_only_optional_edge_and_feature(self):
        removed = self.member.split("wasm-bindgen =")[0].replace(
            ', "dep:wasm-bindgen"', ""
        )
        lock = self.lock.replace(', "wasm-bindgen"', "")
        self.policy(member=removed, lock=lock)
        with self.assertRaises(ValueError):
            self.policy(
                member=removed.replace("default = []", 'default = ["tsify"]'), lock=lock
            )
        with self.assertRaises(ValueError):
            self.policy(member=self.member.split("wasm-bindgen =")[0])

    def test_approved_registry_version_and_dependency_options(self):
        self.policy(root=self.root.replace('serde = "1"', 'serde = "=1.0.5"'))
        self.policy(
            member=self.member.replace(
                "workspace = true", 'version = "1", features = ["derive"]'
            )
        )
        self.policy(member=self.member + '[dev-dependencies]\nserde = "1"\n')

    def test_reject_structure_path_script_and_source_drift(self):
        for extra in (
            'build = "src/lib.rs"',
            'links = "ffi"',
            "autotests = false",
            "[lib]\nproc-macro = true",
            '[[bin]]\nname = "new"',
            '[build-dependencies]\nserde = "1"',
            "[target.'cfg(unix)'.dependencies]\nserde = '1'",
        ):
            with self.subTest(extra=extra), self.assertRaises(ValueError):
                self.policy(
                    member=self.member.replace("[features]", extra + "\n[features]")
                )
        for change in (
            'path = "../x"',
            'git = "https://example.invalid"',
            'version = "1", package = "serde"',
            'registry = "other", version = "1"',
            "workspace = 1",
            'version = "1", artifact = "bin"',
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.policy(member=self.member.replace("workspace = true", change))
        for member in (
            self.member.replace("../core", "../other"),
            self.member.replace("serde = { workspace = true }", ""),
            self.member + 'unapproved = "1"\n',
            self.member.replace("3.0.0", "4.0.0"),
        ):
            with self.assertRaises(ValueError):
                self.policy(member=member)
        for root in (
            self.root.replace("crates/*", "elsewhere"),
            self.root.replace("opt-level = 3", "opt-level = 0"),
            self.root + '[patch.crates-io]\nserde = {path="x"}\n',
            self.root + '[workspace.package]\nbuild = "x"\n',
        ):
            with self.assertRaises(ValueError):
                self.policy(root=root)

    def test_lock_pins_sources_checksums_versions_and_local_edges(self):
        for lock in (
            self.lock.replace("a" * 64, "b" * 64),
            self.lock.replace("registry+", "git+"),
            self.lock.replace("1.0.5", "1.0.6"),
            self.lock.replace('"core", ', ""),
            self.lock.replace('"core", ', '"unknown", '),
            self.lock.replace("version = 4", "version = 3"),
            self.lock + '[[package]]\nname="other"\nversion="1"\n',
        ):
            with self.assertRaises(ValueError):
                self.policy(lock=lock)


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
    def stage(self, root, revision):
        checkout = Path(REPO)
        self.assertTrue(checkout.is_absolute() and checkout.is_dir())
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

        # Read only local objects. All new refs and index files belong to the isolated bare repo.
        objects = local("rev-parse", source.BASE, source.BASE + "^{tree}")
        objects += local("ls-tree", "-rt", "--format=%(objectname)", source.BASE)
        if revision != source.BASE:
            objects += local(
                "rev-list",
                "--objects",
                "--no-object-names",
                source.BASE + ".." + revision,
            )
        subprocess.run(
            ["/usr/bin/git", "index-pack", "--stdin"],
            input=local("pack-objects", "--stdout", data=objects),
            cwd=bare,
            env=dict(git.env, GIT_ALLOW_PROTOCOL=""),
            stdout=subprocess.DEVNULL,
            timeout=20,
            check=True,
        )
        (bare / "shallow").write_text(source.BASE + "\n")
        git("update-ref", "refs/heads/intake", revision)
        return git, local, env

    def test_actual_pilot_with_pinned_installed_release(self):
        pilot = "5af0ed53837d587bf31c7c55c4f52705cf785f02"
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp).resolve()
            _, local, env = self.stage(root, pilot)
            with tarfile.open(
                fileobj=io.BytesIO(local("archive", "--format=tar", source.RELEASE))
            ) as archive:
                archive.extractall(root / "src", filter="data")
            # acp_trial.BASE is the live process cwd. Isolate it from this test runner.
            subprocess.run(
                [
                    sys.executable,
                    "-B",
                    "-s",
                    "-c",
                    'from pathlib import Path; import acp_source as s,sys; bare=Path("intake.git").resolve();s.materialize(s._Git(bare,bare),sys.argv[1],Path("incoming"))',
                    pilot,
                ],
                cwd=root,
                env=dict(env, PYTHONPATH=str(Path(source.__file__).parent)),
                timeout=30,
                check=True,
            )
            manifest = "crates/protocol-engine-events/Cargo.toml"
            self.assertIn("dep:wasm-bindgen", (root / "src" / manifest).read_text())
            self.assertNotIn("wasm-bindgen", (root / "incoming" / manifest).read_text())
            self.assertNotEqual(
                (root / "src/Cargo.lock").read_bytes(),
                (root / "incoming/Cargo.lock").read_bytes(),
            )

    def test_materialize_reviewed_base_from_isolated_objects(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp).resolve()
            git, local, _ = self.stage(root, source.BASE)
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
