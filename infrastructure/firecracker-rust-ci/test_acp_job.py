"""Recheck the shape and timings of Gitea run 57670 with a local binding."""

import json
import unittest
from unittest.mock import patch

import acp_job as job


class JobTests(unittest.TestCase):
    def setUp(self):
        self.report = dict(
            run="57670",
            sha=job.REVISION,
            boot="f28578df-87a1-4295-8769-dafe22e99a50",
            mode="same",
            tests=137,
            ignored=0,
            digest=job.p.SUITES["same"],
            workspace_builds=0,
            dependency_builds=0,
            cleanup=True,
            seconds=3.122,
            total_s=3.278,
            validation_ms=7.601,
            binding="local",
            phases=[
                ["train", "0.36"],
                ["fmt", "0.72"],
                ["clippy", "0.83"],
                ["test", "1.33"],
                ["done", "2.98"],
            ],
        )

    def test_only_verified_public_fields_reach_provider(self):
        rows, steps = [], []
        with patch.object(job, "binding", return_value="local"):
            self.assertTrue(job.append(self.report, rows, steps))
        self.assertEqual([s["logLength"] for s in steps], [1, 1, 1, 2])
        self.assertEqual(
            set(json.loads(rows[-1].removeprefix("ACP_RESULT "))), set(job.PUBLIC)
        )

    def test_generation_binding_is_verified_but_not_published(self):
        import acp_generation as gen

        key, other_key = "1" * 64, "2" * 64
        proofs = {key: "3" * 64, other_key: "4" * 64}
        report = dict(
            self.report,
            sha="a" * 40,
            mode="generation",
            workspace_builds=8,
            generation=key,
            generation_proof=proofs[key],
            binding=job.fingerprint(dict(base="local", generation=proofs[key])),
        )
        with (
            patch.object(job, "source_route", return_value=False),
            patch.object(job, "binding", return_value="local"),
            patch.object(gen, "proof", side_effect=proofs.__getitem__) as lookup,
        ):
            rows, steps = [], []
            self.assertTrue(job.append(report, rows, steps))
            lookup.assert_called_once_with(key)
            public = json.loads(rows[-1].removeprefix("ACP_RESULT "))
            self.assertEqual(public, {k: report[k] for k in job.PUBLIC})
            self.assertTrue(
                {"generation", "generation_proof", "binding"}.isdisjoint(public)
            )
            self.assertEqual(len(steps), 4)

            for change in (
                dict(generation=other_key),
                dict(generation_proof=proofs[other_key]),
                dict(binding="local"),
            ):
                rows, steps = [], []
                with self.subTest(change=change), self.assertRaises(ValueError):
                    job.append(report | change, rows, steps)
                self.assertEqual((rows, steps), ([], []))

    def test_workspace_receipts_are_private_and_domain_separated(self):
        for mode in ("workspace", "primed"):
            report = dict(mode=mode, workspace_proof="1" * 64)
            self.assertEqual(
                job.evidence_binding("base", report),
                job.fingerprint(dict(base="base", workspace="1" * 64)),
            )
            self.assertNotEqual(
                job.evidence_binding("base", report),
                job.evidence_binding(
                    "base", dict(mode="generation", generation_proof="1" * 64)
                ),
            )
        self.assertTrue(
            {"workspace", "workspace_proof", "binding"}.isdisjoint(job.PUBLIC)
        )

    def test_reject_drift_before_reporting_any_step(self):
        with patch.object(job, "binding", return_value="local"):
            for key, value in dict(
                binding="old",
                tests=136,
                ignored=False,
                cleanup=False,
                workspace_builds=1,
                dependency_builds=1,
                total_s=float("nan"),
                phases=self.report["phases"][:-1],
                extra="unexpected",
            ).items():
                rows, steps = [], []
                with self.subTest(key=key), self.assertRaises(ValueError):
                    job.append(dict(self.report, **{key: value}), rows, steps)
                self.assertEqual((rows, steps), ([], []))

    def test_profile_required_before_disk_access(self):
        with (
            patch.object(job.p.a, "MATCHED", False),
            self.assertRaisesRegex(ValueError, "profile"),
        ):
            job.binding()
