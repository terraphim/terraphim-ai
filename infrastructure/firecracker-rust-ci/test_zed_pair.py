"""Replay actual Gitea Zed push and dispatch receipts. No registration or network."""

import json
import os
from pathlib import Path
import unittest

import zed_job as job
import zed_pair as pair
from test_zed_suite import ROOT as BAKE

ROOT = Path(
    os.getenv(
        "ZED_PAIR_FIXTURES",
        Path(__file__).resolve().parents[4]
        / "terraphim-ai/.docs/runner-checkpoints-r30",
    )
)


class Pinned(unittest.TestCase):
    def test_no_extra_routes(self):
        for options in ((True, None), (False, pair.REVISION)):
            with self.assertRaises(ValueError):
                pair.PAIR.select(*options)
        for run, rev in (("1", job.trial.REVISION), ("../run", pair.REVISION)):
            with self.assertRaises(ValueError):
                job._folder(run, rev)


@unittest.skipUnless(
    (ROOT / "push/pair.json").is_file(), "requires private R30 evidence"
)
class Live(unittest.TestCase):
    def replay(self, event):
        root = ROOT / event
        expected = json.loads((root / "pair.json").read_bytes())
        data = {}
        for kind in ("native", "shadow"):
            run, record = json.loads((root / f"{kind}.json").read_bytes())
            path = f"actions/runs/{run['id']}"
            data[path] = run
            data[path + "/jobs"] = dict(total_count=1, jobs=[record])
            data[f"actions/jobs/{record['id']}/logs"] = (
                (root / f"{kind}.log").read_bytes().decode()
            )

        def read(path, *, text=False):
            self.assertIs(text, isinstance(data[path], str))
            return data[path]

        raw = (root / "guest.log").read_bytes()
        shadow = expected["shadow"]
        args = (
            read,
            expected["native"]["run"],
            shadow["run"],
            shadow["runner"],
            raw.decode(),
        )
        self.assertEqual(pair.observe(*args), expected)
        self.assertEqual(shadow["event"], event)
        report = json.loads((root / "report.json").read_bytes())
        self.assertEqual(job.public(report), expected["guest"])
        native = (BAKE / "policy.log").read_bytes()
        checks = (str(shadow["run"]), pair.REVISION, job.RECEIPT, raw, native)
        job._check(report, *checks)
        for changes in (
            dict(tests=74),
            dict(build_events=False),
            dict(sha=job.trial.REVISION),
            dict(wasm_sha256="0" * 64),
            dict(binding="0" * 64),
            dict(seconds=0.0),
            dict(extra=True),
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                job._check(report | changes, *checks)
        with self.assertRaises(ValueError):
            job._check(report, *checks[:3], raw + b"\n", native)
        with self.assertRaises(ValueError):
            pair.observe(*args, native_runner=shadow["runner"])
        with self.assertRaises(ValueError):
            pair.observe(*args[:-1], args[-1].replace(job.trial.WASM, "0" * 64))
        run["head_branch"] = "main"
        with self.assertRaises(ValueError):
            pair.observe(*args)
        return report["boot"]

    def test_fresh_boot_for_dispatch(self):
        self.assertNotEqual(self.replay("push"), self.replay("workflow_dispatch"))
