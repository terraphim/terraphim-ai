"""Offline Catalog supervisor checks using real private handoffs and process isolation."""

from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

import catalog_active as catalog
import kg_handoff

JOB = ("57706", "a" * 40, 104266)


class CatalogActive(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.state = self.home / ".local/state/terraphim-catalog-shadow"
        self.state.mkdir(mode=0o700, parents=True)
        run, sha, task = JOB
        catalog.records._save(self.state / run, dict(run=run, sha=sha, task=task))
        kg_handoff.start(self.state, *JOB)
        self.folder, self.binding = catalog.active._assignment(self.state, *JOB)
        self.attempt = catalog.records._reserve(self.folder, self.binding)

    def recover(self, expected):
        # Run the public recovery path against a disposable HOME. No service,
        # RPC, job implementation or production identity is needed for failure.
        code = """
import catalog_active as c, sys
from pathlib import Path
assert c.STATE == Path(sys.argv[1])
try:
    c.recover(sys.argv[2], sys.argv[3], int(sys.argv[4]))
except (c.Uncertain, c.WorkerFailed) as e:
    print(type(e).__name__)
"""
        before = set(self.state.rglob("*"))
        result = subprocess.run(
            [sys.executable, "-B", "-s", "-c", code, self.state, *map(str, JOB)],
            env={"HOME": str(self.home), "PATH": "/usr/bin", "LC_ALL": "C"},
            cwd=Path(catalog.__file__).parent,
            check=True,
            capture_output=True,
            text=True,
            timeout=10,
        )
        self.assertEqual(result.stdout.strip(), expected.__name__)
        self.assertEqual(set(self.state.rglob("*")), before)

    def test_only_verified_failure_is_terminal(self):
        catalog.records._start(self.folder, self.binding, self.attempt)
        catalog.active._publish(self.folder, self.binding, self.attempt, None)
        self.recover(catalog.WorkerFailed)
        self.recover(catalog.WorkerFailed)
        with self.assertRaises(FileExistsError):
            catalog.records._reserve(self.folder, self.binding)
        kg_handoff.claim_delivery(self.state, *JOB)
        self.recover(catalog.Uncertain)

    def test_failure_without_start_or_with_wrong_attempt_is_uncertain(self):
        wrong = ("0" if self.attempt[0] != "0" else "1") + self.attempt[1:]
        catalog.active._publish(self.folder, self.binding, wrong, None)
        self.recover(catalog.Uncertain)
        catalog.records._start(self.folder, self.binding, self.attempt)
        self.recover(catalog.Uncertain)

    def test_checksummed_report_without_catalog_evidence_is_uncertain(self):
        catalog.records._start(self.folder, self.binding, self.attempt)
        catalog.active._publish(self.folder, self.binding, self.attempt, {"tests": 0})
        self.recover(catalog.Uncertain)

    def test_damaged_record_is_not_execution_failure(self):
        catalog.records._start(self.folder, self.binding, self.attempt)
        catalog.active._publish(self.folder, self.binding, self.attempt, None)
        (self.folder / "complete.json").write_text("{}")
        self.recover(catalog.Uncertain)

    def test_isolated_catalog_service(self):
        args = catalog._command(self.binding, self.attempt)
        self.assertEqual(args[:2], ["/usr/bin/systemd-run", "--user"])
        self.assertIn(f"--unit=terraphim-catalog-shadow-{JOB[0]}.service", args)
        self.assertEqual(catalog.HERE, catalog.HOME / ".local/share/fc-r25/pilot")
        self.assertIn(f"--working-directory={catalog.HERE}", args)
        for prop in (
            "KillMode=control-group",
            "Restart=no",
            "RuntimeMaxSec=540",
            "StandardOutput=null",
            "StandardError=null",
        ):
            self.assertIn("--property=" + prop, args)
        self.assertEqual(
            args[args.index("--") + 1 :],
            [
                "/usr/bin/env",
                "-i",
                f"HOME={catalog.HOME}",
                "PATH=/usr/bin",
                "LC_ALL=C",
                f"PYTHONPATH={catalog.ACP}:{catalog.KG}",
                "/usr/bin/python3",
                "-B",
                "-s",
                str(catalog.HERE / "catalog_active.py"),
                "_worker",
                *map(str, JOB),
                self.attempt,
            ],
        )
