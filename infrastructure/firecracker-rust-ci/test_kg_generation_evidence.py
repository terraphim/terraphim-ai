"""Offline acknowledgement checks for promoted KG generation evidence."""

import unittest

from kg_generation import _record_run
from kg_shared_runner import generation_evidence
from kg_workspace import fingerprint
from test_kg_generation import A, B, reports


class GenerationEvidenceTests(unittest.TestCase):
    def setUp(self):
        run = reports()[-1]
        self.pointer = dict(
            revision=A,
            root_key=run["root_key"],
            dependency_key=run["dependency_key"],
            tests=run["tests"],
            cases_sha256=fingerprint(run["cases"]),
        )
        rows, steps = [], []
        self.assertTrue(_record_run(A, self.pointer, run, rows, steps))
        self.report = dict(pointer=self.pointer.copy(), rows=rows, steps=steps)

    def test_accepts_complete_promoted_run(self):
        expected = (self.report["rows"].copy(), self.report["steps"].copy())
        self.assertEqual(generation_evidence(self.report, self.pointer, A), expected)

    def test_rejects_replaced_pointer_or_wrong_assignment(self):
        changed = dict(self.pointer, dependency_key="c" * 64)
        for pointer, revision in ((changed, A), (self.pointer, B)):
            with self.subTest(revision=revision), self.assertRaises(ValueError):
                generation_evidence(self.report, pointer, revision)

    def test_rejects_mismatched_count_or_case_digest_even_when_pointers_agree(self):
        for change in (
            {"tests": self.pointer["tests"] - 1},
            {"cases_sha256": "f" * 64},
        ):
            pointer = dict(self.pointer, **change)
            report = dict(self.report, pointer=pointer.copy())
            with self.subTest(change=change), self.assertRaises(ValueError):
                generation_evidence(report, pointer, A)

    def test_rejects_forged_command_exit_despite_passing_cases(self):
        rows = self.report["rows"]
        rows[2] = "[Success] cargo build --workspace (exit Some(101))"
        with self.assertRaises(ValueError):
            generation_evidence(self.report, self.pointer, A)

    def test_rejects_failed_step_despite_success_log(self):
        self.report["steps"][-1]["result"] = 2
        with self.assertRaises(ValueError):
            generation_evidence(self.report, self.pointer, A)
