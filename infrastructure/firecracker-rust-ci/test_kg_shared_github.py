"""Offline checks for the argument-free GitHub entry point."""

from contextlib import contextmanager, nullcontext
import json
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

from checkpoint_preflight import status_lock, write_status
import kg_shared_github as github


class GithubTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.pin = Path(tmp.name) / "pin.json"
        self.record = dict(
            repository="terraphim/terraphim-kg-agents",
            ref="refs/heads/main",
            sha="a" * 40,
        )

    def save(self, record):
        self.pin.write_text(json.dumps(record))
        self.pin.chmod(0o600)

    def test_lock_covers_pin_read_and_execution(self):
        lock = self.pin.with_name("status.json")
        with status_lock(lock) as file:
            write_status(file, {})
        report = dict(sha=self.record["sha"], tests=17, mode="binary")

        def execute(revision):
            self.assertEqual(revision, self.record["sha"])
            with self.assertRaises(BlockingIOError), status_lock(lock):
                self.fail("workload ran unlocked")
            return report

        @contextmanager
        def acquire():
            with status_lock(lock):
                self.save(self.record)
                yield

        self.assertEqual(github.run(self.pin, acquire, execute), report)
        with status_lock(lock):
            pass

    def test_wrong_workload_report_fails(self):
        self.save(self.record)
        with self.assertRaisesRegex(ValueError, "revision mismatch"):
            github.run(self.pin, nullcontext, lambda revision: dict(sha="b" * 40))

    def test_rejects_invalid_pins(self):
        for record in (
            {},
            dict(self.record, repository="terraphim/terraphim-ai"),
            dict(self.record, runner_id=0),
            dict(self.record, ref="main"),
            dict(self.record, sha="main"),
            dict(self.record, sha="F" * 40),
            dict(self.record, sha=None),
        ):
            with self.subTest(record=record), self.assertRaises(ValueError):
                self.save(record)
                github.load_pin(self.pin)

    def test_rejects_public_or_linked_pin(self):
        self.save(self.record)
        self.pin.chmod(0o644)
        with self.assertRaises(ValueError):
            github.load_pin(self.pin)
        self.pin.chmod(0o600)
        link = self.pin.with_name("link")
        link.symlink_to(self.pin)
        with self.assertRaises(ValueError):
            github.load_pin(link)

    def test_arguments_rejected_before_host_checks(self):
        result = subprocess.run(
            [sys.executable, "-B", github.__file__, "provision"], capture_output=True
        )
        self.assertEqual(result.returncode, 2)
        self.assertFalse(result.stdout)
        self.assertNotIn(b"provision", result.stderr)
