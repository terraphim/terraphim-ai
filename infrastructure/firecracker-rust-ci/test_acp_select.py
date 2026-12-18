"""Offline ACP source selection and Cargo transcript checks."""

import io
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest

import acp_select as s
import acp_source
from test_acp_suite import section, targets

CORE = "terraphim-protocol-core"
ENGINE = "terraphim-protocol-engine-events"


class Selection(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.tree = Path(temp.name)
        self.release = self.tree / "release"
        self.src = self.tree / "src"
        self.release.mkdir()
        self.src.mkdir()

    def test_member_add_modify_delete_and_workflows(self):
        def write(root, name, content):
            path = root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(content)

        write(self.release, ".gitea/workflows/ci.yml", "old")
        write(self.src, ".gitea/workflows/ci.yml", "new")
        write(self.src, ".gitea/workflows/acp-shadow.yml", "shadow")
        self.assertFalse(s._plan(self.release, self.src))
        write(self.release, "crates/protocol-core/tests/deleted.rs", "old")
        write(self.src, "crates/protocol-engine-events/src/nested/new.rs", "new")
        for root, content in ((self.release, "a"), (self.src, "b")):
            write(root, "crates/protocol-runner/src/lib.rs", content)
        self.assertEqual(
            s._plan(self.release, self.src), {CORE, ENGINE, "protocol-runner"}
        )
        with self.assertRaisesRegex(ValueError, "release"):
            s.prepare(self.tree, self.release)
        self.assertFalse((self.tree / "init").exists())

    def test_reject_non_rust_change_links_and_executables(self):
        for name in [
            "Cargo.toml",
            "Cargo.lock",
            "build.rs",
            ".gitea/workflows/other.yml",
            "crates/protocol-extra/src/lib.rs",
        ]:
            path = self.src / name
            path.parent.mkdir(exist_ok=True, parents=True)
            path.touch()
            with self.subTest(name=name), self.assertRaises(ValueError):
                s._plan(self.release, self.src)
            path.unlink()
        path = self.src / "crates/protocol-core/src/lib.rs"
        path.parent.mkdir(exist_ok=True, parents=True)
        path.touch(mode=0o755)
        with self.assertRaises(ValueError):
            s._plan(self.release, self.src)
        path.unlink()
        path.symlink_to(self.release)
        with self.assertRaises(ValueError):
            s._plan(self.release, self.src)

    @unittest.skipUnless(os.getenv("ACP_AUTO_REPO"), "requires local ACP worktree")
    def test_real_sealed_release_and_pilot_tree(self):
        for dest, rev in (
            (self.release, acp_source.RELEASE),
            (self.src, acp_source.BASE),
        ):
            raw = subprocess.check_output(
                ["/usr/bin/git", "archive", "--format=tar", rev],
                cwd=os.environ["ACP_AUTO_REPO"],
                env=dict(
                    PATH="/usr/bin",
                    GIT_NO_LAZY_FETCH="1",
                    GIT_ALLOW_PROTOCOL="",
                    GIT_NO_REPLACE_OBJECTS="1",
                    GIT_CONFIG_NOSYSTEM="1",
                    GIT_CONFIG_GLOBAL=os.devnull,
                ),
                timeout=15,
            )
            with tarfile.open(fileobj=io.BytesIO(raw)) as archive:
                archive.extractall(dest, filter="data")
        self.assertFalse(s.prepare(self.tree, self.release))
        self.assertEqual((self.tree / "init").read_bytes(), s.SCRIPT.read_bytes())
        self.assertEqual((self.tree / "packages").read_bytes(), b"")
        other = self.tree / "changed"
        shutil.copytree(self.src, other / "src")
        (other / "src/crates/protocol-core/src/util.rs").unlink()
        self.assertEqual(s.prepare(other, self.release), {CORE})
        self.assertEqual((other / "packages").read_text(), CORE + "\n")


def log(packages, dependents=()):
    def builds(verb):
        return "".join(
            f"   {verb} {pkg} v3.0.0 (/work/project/crates/{s.DIRECTORIES[pkg]})\n"
            for pkg in (*packages, *dependents)
        )

    parts = targets()
    parts[0] = section(
        parts[0].splitlines()[0], *(f"tests::case_{i}" for i in range(117))
    )
    return (
        "".join(f"ACP_CLEANED {pkg}\n" for pkg in sorted(packages))
        + "ACP_PHASE train 0.1\nACP_PHASE fmt 0.2\nACP_PHASE clippy 0.3\n"
        + builds("Checking")
        + "ACP_PHASE test 0.4\n"
        + builds("Compiling")
        + "".join(parts)
        + "ACP_PHASE done 1.2\nACP_CLEAN\n"
    )


class Evidence(unittest.TestCase):
    def test_no_changes_and_cargo_selected_dependents(self):
        baseline = s.check(log([]), frozenset())
        self.assertEqual(baseline["tests"], 137)
        self.assertEqual(baseline["workspace_builds"], 0)
        changed = s.check(log([CORE], [ENGINE, "protocol-adapters"]), {CORE})
        self.assertEqual(changed, dict(baseline, workspace_builds=3))
        self.assertEqual(
            s.check(log([ENGINE, CORE]), {ENGINE, CORE})["workspace_builds"], 2
        )

    def test_missing_rebuild_or_external_build_or_bad_suite(self):
        valid = log([CORE])
        for bad in (
            valid.replace("ACP_CLEANED", "skipped"),
            valid.replace("Checking", "Fresh"),
            valid.replace("Compiling", "Fresh"),
            valid.replace("/crates/protocol-core", "/crates/protocol-runner"),
            " Compiling serde v1.0\n" + valid,
            valid.replace("ACP_PHASE test", "  Checking serde v1.0\nACP_PHASE test"),
            valid.replace("Compiling", "Compiling serde v1.0\n   Compiling"),
            valid.replace(" ... ok", " ... FAILED", 1),
            valid.replace("ACP_PHASE done", "incomplete"),
            valid.replace("ACP_PHASE test", "ACP_PHASE clippy"),
            valid.replace(
                "Compiling", "\x1b[32mCompiling\x1b[0m serde v1.0\nCompiling"
            ),
        ):
            with self.subTest(prefix=bad[:200]), self.assertRaises(ValueError):
                s.check(bad, {CORE})
        with self.assertRaises(ValueError):
            s.check(log([], ["protocol-runner"]), frozenset())
