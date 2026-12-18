"""Offline checks for ACP changed-package pre-test preparation."""

import io
import os
from pathlib import Path
import shutil
import subprocess
import tarfile
import tempfile
import unittest

import acp_prime as prime
import acp_source
from test_acp_suite import targets

CORE = "terraphim-protocol-core"
EXTRA = ("tests/dedup_conflict.rs", "dedup_conflict")
PLAN = prime.Plan(frozenset([CORE]), prime._REQUIRED | {EXTRA})


def transcript():
    harnesses = [
        part.splitlines()[0].replace("Running ", "Executable ", 1)
        for part in targets()
        if part.startswith("Running ")
    ]
    harnesses.append(
        "Executable tests/dedup_conflict.rs (/work/target/debug/deps/dedup_conflict-2ff1)"
    )
    return (
        "\n".join(
            [
                "     Removed 83 files, 43.1MiB total",
                "ACP_CLEANED " + CORE,
                "ACP_PHASE train 0.1",
                "     Running `/work/train/target/debug/train-check --train /work/train/release-train.toml --repo agent-communication-protocol --workspace . --release`",
                "ACP_PHASE fmt 0.2",
                "ACP_PHASE clippy 0.4",
                "    Checking terraphim-protocol-core v3.0.0 (/work/project/crates/protocol-core)",
                "    Checking protocol-runner v1.0.0 (/work/project/crates/protocol-runner)",
                "    Finished `dev` profile [optimized] target(s) in 1.24s",
                "ACP_PHASE prepare 2.1",
                "   Compiling terraphim-protocol-core v3.0.0 (/work/project/crates/protocol-core)",
                "   Compiling protocol-runner v1.0.0 (/work/project/crates/protocol-runner)",
                "    Finished `test` profile [optimized] target(s) in 4.33s",
                *harnesses,
                "ACP_PHASE done 6.8",
                "ACP_CLEAN",
            ]
        )
        + "\n"
    )


class PrimeEvidence(unittest.TestCase):
    def test_exact_changed_inventory_and_dependents(self):
        self.assertEqual(PLAN.executables, 16)
        self.assertEqual(
            prime.check(transcript(), PLAN),
            dict(workspace_builds=2, dependency_builds=0, executables=16),
        )
        with self.assertRaises(ValueError):
            prime.check(transcript(), prime.Plan(frozenset(), PLAN.targets))

    def test_missing_duplicate_substituted_or_extra_target(self):
        log = transcript()
        for line in log.splitlines(keepends=True):
            if line.startswith("Executable "):
                for replacement in ("", line * 2, line.replace("deps/", "deps/other_")):
                    with self.subTest(target=line), self.assertRaises(ValueError):
                        prime.check(log.replace(line, replacement), PLAN)
        for bad in (
            log.replace("tests/dedup_conflict.rs", "tests/other.rs"),
            log.replace(
                "ACP_PHASE done",
                "Executable tests/x.rs (target/debug/deps/x-aaa)\nACP_PHASE done",
            ),
        ):
            with self.assertRaises(ValueError):
                prime.check(bad, PLAN)

    def test_clean_build_profile_and_phase_evidence(self):
        log = transcript()
        for old, new in [
            ("ACP_CLEANED", "skipped"),
            ("Removed 83", "Removed 0"),
            ("Checking terraphim", "Fresh terraphim"),
            ("Compiling terraphim", "Fresh terraphim"),
            ("/crates/protocol-core", "/crates/not-local"),
            ("ACP_PHASE prepare", "ACP_PHASE test"),
            ("ACP_PHASE done", "ACP_PHASE prepare"),
            ("`test` profile [optimized]", "`test` profile [unoptimized]"),
            ("ACP_CLEAN\n", "ACP_ABORT\n"),
        ]:
            with self.subTest(old=old), self.assertRaises(ValueError):
                prime.check(log.replace(old, new), PLAN)

    def test_reject_execution_results_errors_and_external_builds(self):
        log = transcript()
        for row in (
            "Running unittests src/lib.rs (target/debug/deps/foo-aaa)",
            "running 1 test",
            "test smoke ... ok",
            "test result: ok. 1 passed",
            "Doc-tests protocol_runner",
            "error: build failed",
            "Compiling serde v1.0.0",
            "Checking tokio v1.0.0",
            "\x1b[32mCompiling\x1b[0m external v1.2",
        ):
            for phase in ("fmt", "prepare", "done"):
                marker = "ACP_PHASE " + phase
                with self.subTest(row=row, phase=phase), self.assertRaises(ValueError):
                    prime.check(log.replace(marker, row + "\n" + marker), PLAN)

    def test_script_is_prepare_only(self):
        body = prime.SCRIPT.read_text()
        subprocess.run(["/bin/bash", "-n", prime.SCRIPT], timeout=5, check=True)
        self.assertEqual(
            [line for line in body.splitlines() if line.startswith("cargo test ")],
            ["cargo test --workspace --locked --no-run"],
        )
        self.assertIn("phase prepare\n", body)
        self.assertNotIn("phase test\n", body)
        self.assertLess(
            body.index("cargo clean --locked"), body.index('rm -rf -- "$member"')
        )


@unittest.skipUnless(os.getenv("ACP_AUTO_REPO"), "requires local ACP worktree")
class LocalPrime(unittest.TestCase):
    def test_release_and_real_added_integration_target(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            release = root / "release"
            for dest, rev in [
                (release, acp_source.RELEASE),
                (root / "src", "19e901d4bd183bec32440ea371f3bd2f56e17b1d"),
            ]:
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
            self.assertEqual(prime.prepare(root, release), PLAN)
            self.assertEqual((root / "init").read_bytes(), prime.SCRIPT.read_bytes())
            self.assertEqual((root / "packages").read_text(), CORE + "\n")
            same = root / "same"
            shutil.copytree(release, same / "src")
            with self.assertRaisesRegex(ValueError, "nothing to prime"):
                prime.prepare(same, release)
            tests = root / "src/crates/protocol-core/tests"
            (tests / "helper").mkdir()
            (tests / "helper/mod.rs").touch()
            self.assertEqual(prime._targets(root / "src"), PLAN.targets)
            (tests / "helper/main.rs").touch()
            self.assertEqual(
                prime._targets(root / "src"),
                PLAN.targets | {("tests/helper/main.rs", "helper")},
            )
            (tests / "helper.rs").touch()
            with self.assertRaisesRegex(ValueError, "ambiguous"):
                prime._targets(root / "src")
