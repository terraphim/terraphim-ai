"""Offline Meta metadata checks and replay of real native and warm guest transcripts."""

import hashlib
import json
import os
from pathlib import Path
import unittest

import meta_pair as pair

ROOT = Path(
    os.environ.get(
        "META_PAIR_FIXTURES",
        Path(__file__).resolve().parents[4]
        / "terraphim-ai/.docs/runner-checkpoints-r26",
    )
)


@unittest.skipUnless(
    (ROOT / "57721.json").exists(), "set META_PAIR_FIXTURES to private R26 evidence"
)
class Metadata(unittest.TestCase):
    def test_assignment(self):
        for shadow in (False, True):
            run, job = json.loads(
                (ROOT / ("57721.json" if shadow else "57722.json")).read_text()
            )

            def check(r, j):
                return pair.assignment(
                    r,
                    dict(total_count=1, jobs=[j]),
                    run["id"],
                    54 if shadow else 31,
                    shadow=shadow,
                )

            self.assertEqual(check(run, job)["job_seconds"], 2 if shadow else 1)
            for mutation in (
                dict(head_sha="426cb9f081bece059a878c3dbdff55c15b115078"),
                dict(event="pull_request"),
                dict(path="other.yml"),
                dict(head_branch="main"),
                dict(run_attempt=2),
            ):
                with self.subTest(change=mutation), self.assertRaises(ValueError):
                    check(run | mutation, job)
            for mutation in (
                dict(head_sha="0" * 40),
                dict(runner_id=0),
                dict(labels=["other"]),
                dict(steps=job["steps"][:-1]),
                dict(steps=[job["steps"][0] | {"name": "other"}, *job["steps"][1:]]),
            ):
                with self.subTest(change=mutation), self.assertRaises(ValueError):
                    check(run, job | mutation)


@unittest.skipUnless(
    (ROOT / "104282.log").exists(), "set META_PAIR_FIXTURES to private R26 evidence"
)
class Evidence(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = (ROOT / "104283.log").read_bytes().decode()
        cls.guest = (ROOT / "guest.log").read_text()
        cls.log = (ROOT / "104282.log").read_text()
        cls.prefix, marker = cls.log.split("META_RESULT ")
        cls.result = json.loads(marker)
        cls.job = dict(run=57721, job_seconds=2)

    def shadow(self, changes=None):
        if not changes:
            return self.log
        return self.prefix + "META_RESULT " + json.dumps(self.result | changes)

    def test_real_test_and_eval_evidence(self):
        report = pair.verify_logs(self.native, self.shadow(), self.guest, self.job)
        self.assertEqual(report["inventory"]["tests"], 28)
        self.assertEqual(report["guest"], self.result)
        self.assertEqual(
            report["native_log_sha256"],
            hashlib.sha256(self.native.encode()).hexdigest(),
        )
        for actual, old, new in [
            ("guest", '"pass_rate": 1.0', '"pass_rate": 0.8'),
            ("guest", '"alpha testing"', '"other query"'),
            ("guest", "SMALL_CLEAN", "SMALL_ABORT"),
            ("native", "exit Some(0)", "exit Some(1)"),
        ]:
            text = getattr(self, actual)
            self.assertIn(old, text)
            with self.subTest(change=old), self.assertRaises(ValueError):
                pair.verify_logs(
                    text.replace(old, new, 1) if actual == "native" else self.native,
                    self.shadow(),
                    text.replace(old, new, 1) if actual == "guest" else self.guest,
                    self.job,
                )

    def test_marker_must_bind_assignment_and_boot(self):
        for mutation in (
            dict(run="1"),
            dict(sha="0" * 40),
            dict(boot="00000000-0000-4000-8000-000000000000"),
            dict(tests=27),
            dict(ignored=False),
            dict(seconds=120),
            dict(benches=0),
        ):
            with self.subTest(change=mutation), self.assertRaises(ValueError):
                pair.verify_logs(
                    self.native, self.shadow(mutation), self.guest, self.job
                )
