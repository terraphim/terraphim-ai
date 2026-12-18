"""Real private files and process interruption, no provider or VM required."""

import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import time
import unittest

import kg_active as a
from kg_shared_verify import check_log
from kg_suite import suite
from test_kg_shared_suite import transcript

RUN, SHA = "12345", "a" * 40


class ActiveTests(unittest.TestCase):
    def setUp(self):
        temp = tempfile.TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.state = Path(temp.name).resolve()
        self.pin = self.state / "pin.json"
        a._save(self.pin, dict(sha=SHA, runner_id=10))
        a._save(self.state / RUN, dict(run=RUN, sha=SHA, task=1))
        self.folder, self.binding = self.bind()
        self.attempt = a._reserve(self.folder, self.binding)
        self.report = dict(
            suite(transcript()),
            sha=SHA,
            mode="binary",
            hits=0,
            misses=0,
            bypasses=0,
            unconsulted=0,
            restores=0,
            compiled=[],
            phases=["build", "quiesce", "resume", "test", "stop"],
        )

    def bind(self, run=RUN, sha=SHA, exercise=False):
        return a._binding(self.state, self.pin, run, sha, exercise)

    def start(self):
        a._start(self.folder, self.binding, self.attempt)

    def complete(self):
        self.start()
        a._finish(self.folder, self.binding, self.attempt, self.report)

    def test_client_kill_recovery_and_provider_parity(self):
        self.start()
        with subprocess.Popen(
            [sys.executable, "-B", "-c", "import signal; signal.pause()"]
        ) as client:
            a._interrupt(client, self.folder)
            self.assertEqual(client.returncode, -9)
        # An independent writer publishes after the waiting client has exited.
        with subprocess.Popen(
            [
                sys.executable,
                "-B",
                "-c",
                "import json,sys,kg_active as a; from pathlib import Path; folder,binding,attempt,report=json.load(sys.stdin);a._finish(Path(folder),binding,attempt,report)",
            ],
            cwd=a.HERE,
            stdin=subprocess.PIPE,
        ) as writer:
            writer.stdin.write(
                json.dumps(
                    [str(self.folder), self.binding, self.attempt, self.report]
                ).encode()
            )
            writer.stdin.close()
            report = a._await(self.folder, self.binding, time.monotonic() + 5)
            self.assertEqual(writer.wait(timeout=5), 0)
        self.assertEqual(report, self.report)
        self.assertEqual(a._read(*self.bind()), report)
        rows, steps = [], []
        self.assertTrue(a.append(report, rows, steps))
        self.assertEqual(len(steps), 4)
        log = "\n".join("2026-01-01T00:00:00Z " + row for row in rows)
        self.assertEqual(check_log(log, SHA)["cases"], report["cases"])

    def test_restart_reads_public_api_without_submission(self):
        self.complete()
        # kg_base derives HERE from its own resolved path. Use a private installed
        # copy and a real HOME so the reader cannot see the operator's pin/receipt.
        shutil.copyfile(a.HERE / "kg_base.py", self.state / "kg_base.py")
        state = self.state / ".local/state/terraphim-kg-shared"
        state.mkdir(mode=0o700, parents=True)
        shutil.copy(self.state / RUN, state / RUN)
        shutil.copytree(self.folder, state / self.folder.name)
        raw = subprocess.check_output(
            [
                sys.executable,
                "-B",
                "-s",
                "-E",
                "-c",
                "import json,sys;sys.path.insert(1,sys.argv[1]);import kg_active as a;print(json.dumps(a.recover(*sys.argv[2:])))",
                str(a.HERE),
                RUN,
                SHA,
            ],
            cwd=self.state,
            env=dict(HOME=str(self.state), PATH="/usr/bin"),
            timeout=5,
        )
        self.assertEqual(json.loads(raw), self.report)
        self.assertEqual(
            sorted(p.name for p in state.iterdir()), [RUN, self.folder.name]
        )

    def test_single_submission_and_single_worker_even_when_ambiguous(self):
        with self.assertRaises(ValueError):
            a._start(self.folder, self.binding, "1" * 32)
        self.start()
        with self.assertRaises(a.Uncertain):
            a._await(self.folder, self.binding, time.monotonic())
        with self.assertRaises(FileExistsError):
            self.start()
        with self.assertRaises(FileExistsError):
            a._reserve(self.folder, dict(self.binding, sha="b" * 40))
        self.assertFalse((self.folder / "complete.json").exists())

    def test_failure_is_terminal_not_recoverable_success(self):
        self.start()
        a._save(self.folder / "failed", dict(self.binding, attempt=self.attempt))
        with self.assertRaises(a.WorkerFailed):
            a._await(self.folder, self.binding, time.monotonic() + 1)
        with self.assertRaises(FileExistsError):
            self.start()

    def test_claim_pin_and_exercise_isolation(self):
        self.complete()
        for run, sha in (
            ("../1", SHA),
            ("0", SHA),
            ("01", SHA),
            (RUN, SHA.upper()),
            (RUN, "b" * 40),
        ):
            with self.assertRaises(ValueError):
                self.bind(run, sha)
        with self.assertRaises(ValueError):
            self.bind(sha="b" * 40, exercise=True)
        exercise, other = self.bind(exercise=True)
        self.assertNotEqual(exercise, self.folder)
        with self.assertRaises(ValueError):
            a._read(self.folder, other)
        for path in (self.pin, self.state / RUN):
            raw = path.read_bytes()
            path.write_bytes(raw + b"\n")
            with self.assertRaises(ValueError):
                a._read(*self.bind())
            path.write_bytes(raw)

    def test_damaged_and_rebound_completion(self):
        self.complete()
        path = self.folder / "complete.json"
        doc = a._load(path)
        for key, value in (
            ("run", "23456"),
            ("attempt", "2" * 32),
            ("sha", "b" * 40),
            ("checksum", "0" * 64),
        ):
            bad = dict(doc)
            bad.pop("checksum")
            bad[key] = value
            if key != "checksum":
                bad["checksum"] = a.fingerprint(bad)
            path.write_text(json.dumps(bad, sort_keys=True))
            with self.assertRaises(ValueError):
                a._read(*self.bind())

    def test_unsafe_record_rejected(self):
        self.complete()
        path = self.folder / "complete.json"
        alias = self.folder / "alias"
        os.link(path, alias)
        with self.assertRaises(ValueError):
            a._read(*self.bind())
        alias.unlink()
        path.chmod(0o644)
        with self.assertRaises(ValueError):
            a._read(*self.bind())
        path.rename(alias)
        path.symlink_to(alias)
        with self.assertRaises(OSError):
            a._read(*self.bind())

    def test_wrong_suite_and_metrics(self):
        for changes in (
            dict(tests=0),
            dict(cases=[]),
            dict(restores=2),
            dict(hits=True),
            dict(misses=-1),
            dict(compiled=["other"]),
            dict(phases=["stop"]),
            dict(mode="generation"),
            dict(sha="b" * 40),
        ):
            with self.assertRaises(ValueError):
                a._validate(dict(self.report, **changes), SHA)
        for mode in ("cache", "seed"):
            a._validate(dict(self.report, mode=mode, compiled=sorted(a.MEMBERS)), SHA)

    def test_service_independent_of_client(self):
        cmd = a._command(self.binding, self.attempt)
        self.assertEqual(cmd[:2], ["/usr/bin/systemd-run", "--user"])
        self.assertNotIn("--pipe", cmd)
        self.assertNotIn("--scope", cmd)
        self.assertIn("--wait", cmd)
        for prop in (
            "RuntimeMaxSec=360",
            "KillMode=control-group",
            "Restart=no",
            "StandardOutput=null",
            "StandardError=null",
        ):
            self.assertIn("--property=" + prop, cmd)
        self.assertEqual(
            cmd[-5:], [str(a.HERE / "kg_active.py"), "_worker", RUN, SHA, self.attempt]
        )
