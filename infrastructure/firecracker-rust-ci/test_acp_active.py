"""R19 offline tests: actual private handoff files and an independent writer."""

import json
from pathlib import Path
import subprocess
import sys
import tempfile
import time
import unittest
from unittest.mock import patch
from contextlib import contextmanager

import acp_active as a
from acp_suite import inventory
import kg_handoff as handoff
from test_acp_suite import targets

JOB = ("54123", "a" * 40, 77123)


class ActiveTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.state = Path(temp.name).resolve()
        run, revision, tid = JOB
        a.records._save(self.state / run, dict(run=run, sha=revision, task=tid))
        handoff.start(self.state, *JOB)
        self.folder, self.binding = a._assignment(self.state, *JOB)
        self.attempt = a.records._reserve(self.folder, self.binding)
        self.report = inventory("".join(targets()))

    def start(self):
        a.records._start(self.folder, self.binding, self.attempt)

    def verify(self, report, run, revision):
        self.assertEqual((run, revision), JOB[:2])
        self.assertEqual(report, inventory("".join(targets())))

    def read(self, seconds=0):
        return a._wait(
            self.folder, self.binding, time.monotonic() + seconds, self.verify
        )

    def test_wait_for_another_process_and_reopen_until_delivery(self):
        self.start()
        with subprocess.Popen(
            [
                sys.executable,
                "-B",
                "-c",
                "import acp_active as a,json,sys; from pathlib import Path; root,*args=json.load(sys.stdin);a._publish(Path(root),*args)",
            ],
            cwd=Path(a.__file__).parent,
            stdin=subprocess.PIPE,
        ) as writer:
            writer.stdin.write(
                json.dumps(
                    [str(self.folder), self.binding, self.attempt, self.report]
                ).encode()
            )
            writer.stdin.close()
            self.assertEqual(self.read(5), self.report)
            self.assertEqual(writer.wait(timeout=5), 0)
        self.assertEqual(self.read(), self.report)
        handoff.claim_delivery(self.state, *JOB)
        with self.assertRaises(ValueError):
            self.read()

    def test_no_replay_after_unknown_completion(self):
        self.start()
        with self.assertRaises(a.Uncertain):
            self.read()
        with self.assertRaises(FileExistsError):
            self.start()
        with self.assertRaises(FileExistsError):
            a.records._reserve(self.folder, self.binding)
        self.assertFalse((self.folder / "complete.json").exists())

    def test_refused_admission_is_terminal_without_execution(self):
        with (
            patch.object(a, "STATE", self.state),
            patch.object(a, "replay_lock", side_effect=BlockingIOError),
            patch("acp_job.execute") as execute,
        ):
            with self.assertRaises(a.WorkerFailed):
                a._worker(*JOB, self.attempt)
            execute.assert_not_called()
        with self.assertRaises(a.WorkerFailed):
            self.read()

    def test_failed_postflight_cannot_publish_success(self):
        @contextmanager
        def failed(**kwargs):
            yield
            raise ValueError("postflight")

        with (
            patch.object(a, "STATE", self.state),
            patch.object(a, "replay_lock", failed),
            patch("acp_job.execute", return_value=self.report),
            patch("acp_job.validate"),
        ):
            with self.assertRaisesRegex(ValueError, "postflight"):
                a._worker(*JOB, self.attempt)
        with self.assertRaises(a.Uncertain):
            self.read()

    def test_known_failure_is_terminal(self):
        self.start()
        a._publish(self.folder, self.binding, self.attempt, None)
        with self.assertRaises(a.WorkerFailed):
            self.read()
        with self.assertRaises(FileExistsError):
            self.start()

    def test_wrong_receipt_or_worker_identity(self):
        for job in [("7", JOB[1], JOB[2]), (JOB[0], "b" * 40, JOB[2]), (*JOB[:2], 5)]:
            with self.assertRaises(ValueError):
                a._assignment(self.state, *job)
        with self.assertRaises(ValueError):
            a.records._start(self.folder, self.binding, "x")
        self.start()
        a._publish(self.folder, self.binding, "b" * 32, self.report)
        with self.assertRaises(ValueError):
            self.read()

    def test_corrupt_completion_is_not_failure_or_success(self):
        self.start()
        a._publish(self.folder, self.binding, self.attempt, self.report)
        path = self.folder / "complete.json"
        data = a.records._load(path)
        data["report"] = None
        path.write_text(json.dumps(data, sort_keys=True))
        with self.assertRaisesRegex(ValueError, "damaged"):
            self.read()
        path.chmod(0o644)
        with self.assertRaisesRegex(ValueError, "unsafe"):
            self.read()

    def test_validate_rejects_inventory_drift_even_with_valid_checksum(self):
        self.start()
        a._publish(self.folder, self.binding, self.attempt, dict(self.report, tests=0))
        with self.assertRaises(AssertionError):
            self.read()

    def test_bounded_sibling_and_explicit_kg_imports(self):
        cmd = a._command(self.binding, self.attempt)
        self.assertEqual(cmd[:2], ["/usr/bin/systemd-run", "--user"])
        for arg in ("--scope", "--pipe", "-E"):
            self.assertNotIn(arg, cmd)
        for prop in (
            "KillMode=control-group",
            "RuntimeMaxSec=540",
            "Restart=no",
            "LimitFSIZE=4G",
            "StandardOutput=null",
            "StandardError=null",
        ):
            self.assertIn("--property=" + prop, cmd)
        self.assertIn(f"--working-directory={a.HERE}", cmd)
        self.assertIn(f"PYTHONPATH={a.KG}", cmd)
        self.assertEqual(
            cmd[-5:], ["_worker", JOB[0], JOB[1], str(JOB[2]), self.attempt]
        )
