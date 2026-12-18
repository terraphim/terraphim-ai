"""Separate idle connection refusal from verified active-job recovery."""

from configparser import ConfigParser
from contextlib import redirect_stderr
import errno
from io import StringIO
from pathlib import Path
import unittest
from urllib.error import HTTPError, URLError

from kg_shared_runner import restart_on_refusal


class SharedRestartTests(unittest.TestCase):
    def test_explicit_poll_connection_refusal_exits_75_without_reason(self):
        for method in ("Declare", "FetchTask"):
            output = StringIO()
            with self.subTest(method=method), redirect_stderr(output):
                with self.assertRaises(SystemExit) as stopped:
                    with restart_on_refusal(method):
                        raise URLError(
                            ConnectionRefusedError(errno.ECONNREFUSED, "private")
                        )
                self.assertEqual(stopped.exception.code, 75)
                self.assertIn(method, output.getvalue())
                self.assertNotIn("private", output.getvalue())

    def test_ambiguous_failures_propagate_without_restart(self):
        for error in (
            URLError("Connection refused"),
            URLError(ConnectionRefusedError()),
            URLError(ConnectionRefusedError(errno.ECONNRESET, "reset")),
            URLError(TimeoutError()),
            URLError(ConnectionResetError()),
            HTTPError("https://example.invalid", 503, "unavailable", {}, None),
            ConnectionRefusedError(errno.ECONNREFUSED, "not wrapped by urllib"),
            TimeoutError(),
            EOFError(),
            ValueError("malformed response"),
        ):
            if isinstance(error, HTTPError):
                self.addCleanup(error.close)
            with self.subTest(error=error), self.assertRaises(type(error)) as caught:
                with restart_on_refusal("FetchTask"):
                    raise error
            self.assertIs(caught.exception, error)

    def test_never_wrap_registration_or_delivery(self):
        for method in ("Register", "UpdateLog", "UpdateTask"):
            with self.subTest(method=method), self.assertRaises(ValueError):
                with restart_on_refusal(method):
                    self.fail("entered non-polling RPC")

    def test_direct_restart_only_for_exit_75(self):
        unit = ConfigParser(interpolation=None)
        unit.read(Path(__file__).with_name("terraphim-kg-shared.service"))
        self.assertEqual(unit["Service"]["Restart"], "no")
        self.assertEqual(unit["Service"]["RestartForceExitStatus"], "75")
        self.assertEqual(unit["Service"]["RestartSec"], "35")
        self.assertEqual(unit["Unit"]["StartLimitIntervalSec"], "600")
        self.assertEqual(unit["Unit"]["StartLimitBurst"], "10")

    def test_recovery_requires_handoff_gate_and_limits_restarts(self):
        shared = ConfigParser(interpolation=None)
        shared.read(Path(__file__).with_name("terraphim-kg-shared.service"))
        name = shared["Unit"]["OnFailure"]
        self.assertEqual(name, "terraphim-kg-recover.service")
        recovery = ConfigParser(interpolation=None)
        recovery.read(Path(__file__).with_name(name))
        self.assertEqual(recovery["Unit"]["StartLimitBurst"], "1")
        self.assertEqual(recovery["Service"]["Type"], "oneshot")
        self.assertEqual(
            recovery["Service"]["ExecCondition"],
            "/usr/bin/python3 -B -s -E %h/.local/share/terraphim-kg-shared/kg_shared_runner.py recovery-ready",
        )
        self.assertEqual(
            recovery["Service"]["ExecStart"],
            "/usr/bin/systemctl --user --no-block start terraphim-kg-shared.service",
        )
