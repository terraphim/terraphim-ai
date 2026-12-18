"""Offline policy checks plus an explicitly selected, non-publishing Linux VM test."""

import json
import os
from pathlib import Path
import subprocess
import sys
import unittest

from kg_binary_trial import pretest_script
from kg_shared_recover import _interrupt_script, verify
from kg_workspace import evidence
from kg_shared_suite import validate
from test_kg_shared_suite import transcript

A = "a1234567-1234-1234-1234-123456789abc"
B = "b1234567-1234-1234-1234-123456789abc"
RESTORE = "KG_RESTORE test transport_loss\n"
HOOK = "KG_SERIAL KG_R15_RESTORED\n"
HERE = Path(__file__).resolve().parent


def replay():
    suite = transcript()
    before, sep, after = suite.partition("KG_SERIAL Running ")
    return (
        f"KG_SERIAL KG_STATE phase=build boot={A} previous=none\n"
        "KG_SERIAL rustdoc 1.100.1\nKG_SERIAL ripgrep 16.0.0\n"
        "KG_SERIAL KG_CHECK_OK 0\nKG_SERIAL KG_CHECK_OK 1\nKG_SERIAL KG_CHECK_OK 2\n"
        + before
        + "KG_DONE build 0\n"
        f"KG_SERIAL KG_STATE phase=quiesce boot={A} previous=build\n"
        "KG_DONE quiesce 0\n"
        f"KG_SERIAL KG_STATE phase=resume boot={A} previous=quiesce\n"
        "KG_DONE resume 0\nKG_METRICS resume 100\n"
        + RESTORE
        + f"KG_SERIAL KG_STATE phase=test boot={B} previous=none\n"
        + HOOK
        + sep
        + after
        + "KG_SERIAL KG_CHECK_OK 3\nKG_DONE test 0\nKG_DONE stop 0\n"
    )


class RecoveryTests(unittest.TestCase):
    def test_same_task_fresh_boot_and_full_evidence(self):
        log = replay()
        self.assertTrue(verify(log, interrupt=True))
        report = evidence(log, False, full=True, precompiled=True)
        self.assertEqual(report["restores"], 1)
        validate(log, report)
        self.assertTrue(verify(log.replace(HOOK, "")))

    def test_clean_run_is_not_a_forced_interruption(self):
        log = (
            replay()
            .replace(RESTORE, "")
            .replace(HOOK, "")
            .replace(f"boot={B} previous=none", f"boot={A} previous=resume")
        )
        self.assertFalse(verify(log))
        with self.assertRaises(ValueError):
            verify(log, interrupt=True)

    def test_ambiguous_or_failed_runs_are_never_accepted(self):
        log = replay()
        for old, new in (
            (RESTORE, "KG_SERIAL " + RESTORE),
            (RESTORE, RESTORE * 2),
            (RESTORE, "KG_RESTORE test unknown\n"),
            (RESTORE, "KG_DONE test 101\n" + RESTORE),
            ("KG_DONE resume 0", "KG_DONE resume 1"),
            ("KG_DONE quiesce 0", ""),
            ("KG_DONE test 0", "KG_DONE test 101"),
            ("KG_DONE stop 0", ""),
            (B, A),
            (f"boot={B} previous=none", f"boot={B} previous=resume"),
            (HOOK, ""),
        ):
            with self.subTest(old=old, new=new), self.assertRaises(ValueError):
                verify(log.replace(old, new), interrupt=True)
        with self.assertRaises(ValueError):
            verify(log.partition(RESTORE)[0])
        with self.assertRaises(ValueError):
            evidence(
                log.replace(" ... ok", " ... FAILED", 1),
                False,
                full=True,
                precompiled=True,
            )

    def test_hook_only_before_test_not_build_or_no_run(self):
        script = pretest_script((HERE / "kg-full.sh").read_text())
        trial = _interrupt_script(script)
        prefix = script.partition("        test)\n")[0]
        self.assertTrue(trial.startswith(prefix))
        self.assertLess(
            trial.index("/proc/sysrq-trigger"),
            trial.index("cargo test --workspace --no-fail-fast"),
        )
        # Syntax only: never run the guest reboot command on the host.
        subprocess.run(
            ["/bin/bash", "-n"], input=trial, text=True, timeout=5, check=True
        )
        for bad in (script + script, trial, script.replace("/work/marker", "/other")):
            with self.assertRaises(ValueError):
                _interrupt_script(bad)


@unittest.skipUnless(
    sys.platform == "linux" and os.environ.get("KG_R15_INTERRUPT"),
    "requires operator-selected cached SHA and Firecracker host",
)
class LiveInterruption(unittest.TestCase):
    def test_test_phase_guest_loss(self):
        revision = os.environ["KG_R15_INTERRUPT"]
        raw = subprocess.check_output(
            [sys.executable, "-B", "-s", HERE / "kg_shared_recover.py", revision],
            env={"HOME": str(Path.home()), "PATH": "/usr/bin"},
        )
        report = json.loads(raw)
        self.assertEqual(report["sha"], revision)
        self.assertEqual(report["mode"], "binary")
        self.assertEqual(report["restores"], 1)
        self.assertGreaterEqual(report["tests"], 16)
        self.assertTrue(report["cleanup"])
