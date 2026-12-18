"""Offline supervisor contract plus opt-in real user-manager CLI checks."""

import json
import os
import secrets
import subprocess
import sys
import unittest

import kg_supervise as s

BASE, REV = "1" * 40, "a" * 40


def evidence(**changes):
    pointer = dict(schema=s.SCHEMA, lock=s.LOCK, baseline=BASE, revision=REV)
    pointer.update(changes)
    pointer["checksum"] = s.fingerprint(pointer)
    return dict(pointer=pointer, rows=["passed"], steps=[{"result": 1}])


class Supervision(unittest.TestCase):
    def test_fixed_command_and_sibling_limits(self):
        command = s._command("test.service", BASE, REV)
        self.assertEqual(command[:2], ["/usr/bin/systemd-run", "--user"])
        for arg in (
            "--wait",
            "--collect",
            "--pipe",
            "--quiet",
            "--service-type=exec",
            "--unit=test.service",
        ):
            self.assertIn(arg, command)
        self.assertNotIn("--scope", command)
        self.assertNotIn("--no-block", command)
        for setting in (
            "RuntimeMaxSec=360",
            "KillMode=control-group",
            "Restart=no",
            "MemoryMax=7G",
            "CPUQuota=400%",
            "TasksMax=192",
            "TimeoutStopSec=15",
            "NoNewPrivileges=yes",
            "UMask=0077",
        ):
            self.assertIn("--property=" + setting, command)
        self.assertEqual(
            command[command.index("--") + 1 :],
            [
                "/usr/bin/python3",
                "-B",
                "-s",
                "-E",
                str(s.HERE / "kg_generation.py"),
                "--provider",
                BASE,
                REV,
            ],
        )

    def test_reject_noncanonical_arguments(self):
        for bad in (None, REV.upper(), REV + "\n", "--help", REV[:-1]):
            for pair in ((BASE, bad), (bad, REV)):
                with self.assertRaises(ValueError):
                    s._command("test.service", *pair)

    def test_return_intact_provider_evidence(self):
        report = evidence()
        self.assertEqual(
            s._report(json.dumps(report).encode() + b"\n", BASE, REV), report
        )

    def test_wrong_identity_even_with_valid_checksum(self):
        for change in (
            dict(baseline=REV),
            dict(revision=BASE),
            dict(schema="old"),
            dict(lock="changed"),
        ):
            with self.assertRaises(ValueError):
                s._report(json.dumps(evidence(**change)).encode(), BASE, REV)

    def test_missing_ambiguous_or_corrupt_output(self):
        report = evidence()
        bad = evidence()
        bad["pointer"]["checksum"] = "0" * 64
        data = json.dumps(report).encode()
        for invalid in (
            b"",
            b"null",
            data * 2,
            data + b" " * s.MAX_REPORT,
            b'{"rows": [],' + data[1:],
            json.dumps(bad).encode(),
            json.dumps(report["pointer"]).encode(),
            json.dumps(dict(report, extra=True)).encode(),
            json.dumps(dict(report, steps={})).encode(),
            json.dumps(dict(report, rows=None)).encode(),
        ):
            with self.assertRaises(ValueError):
                s._report(invalid, BASE, REV)

    @unittest.skipIf(sys.platform == "linux", "non-Linux platform gate")
    def test_no_local_fallback(self):
        with self.assertRaisesRegex(ValueError, "Linux"):
            s.supervise(BASE, REV)

    @unittest.skipUnless(
        sys.platform == "linux" and os.getenv("KG_SUPERVISE_SYSTEMD") == "1",
        "requires opt-in Linux user systemd",
    )
    def test_real_manager_waits_and_propagates_cli_failure(self):
        # argparse terminates before acquiring the real lock or touching the cache.
        for flag in ("--help", "--invalid-argument"):
            unit = "terraphim-kg-test-" + secrets.token_hex(16) + ".service"
            command = s._command(unit, BASE, REV)[:-3] + [flag]
            if flag == "--help":
                self.assertIn(b"--provider", s._wait(unit, command))
            else:
                with self.assertRaises(subprocess.CalledProcessError):
                    s._wait(unit, command)
