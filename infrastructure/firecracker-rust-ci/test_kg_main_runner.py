"""Offline admission checks for the opt-in KG main route."""

import unittest

from kg_shared_runner import assignment_revision
from test_kg_shared_runner import REVISION, RUN, WORKFLOW, assignment

MAIN = "refs/heads/main"
HEAD = "b" * 40
MAIN_PLAN = WORKFLOW.replace("branches: [task/kg-full-ci]", "branches: [main]")


def main_push(workflow=MAIN_PLAN):
    task = assignment("push", workflow)
    ctx = task["context"]
    ctx.update(actor="root", ref=MAIN, sha=HEAD)
    ctx["event"].update(ref=MAIN, after=HEAD)
    return task


class MainAdmissionTests(unittest.TestCase):
    def test_main_requires_explicit_automatic_opt_in(self):
        task = main_push()
        self.assertEqual(
            assignment_revision(task, RUN, REVISION, True, main_enabled=True), HEAD
        )
        with self.assertRaises(ValueError):
            assignment_revision(task, RUN, REVISION, True)
        # Even an exact SHA match must not open main in pinned mode.
        with self.assertRaises(ValueError):
            assignment_revision(task, RUN, HEAD, False, main_enabled=True)

    def test_main_rejects_other_refs(self):
        for ref in ("refs/heads/main-extra", "refs/tags/main"):
            with self.subTest(ref=ref):
                task = main_push()
                ctx = task["context"]
                ctx["ref"] = ctx["event"]["ref"] = ref
                with self.assertRaises(ValueError):
                    assignment_revision(task, RUN, REVISION, True, main_enabled=True)

    def test_main_rejects_non_operator(self):
        task = main_push()
        task["context"]["actor"] = "other"
        with self.assertRaises(ValueError):
            assignment_revision(task, RUN, REVISION, True, main_enabled=True)

    def test_main_rejects_library_only_plan(self):
        altered = MAIN_PLAN.replace("--no-fail-fast", "--lib --no-fail-fast")
        self.assertNotEqual(altered, MAIN_PLAN)
        with self.assertRaises(ValueError):
            assignment_revision(
                main_push(altered), RUN, REVISION, True, main_enabled=True
            )

    def test_pilot_keeps_exact_and_automatic_modes(self):
        task = assignment("push")
        self.assertEqual(assignment_revision(task, RUN, REVISION, False), REVISION)
        ctx = task["context"]
        ctx["actor"] = "root"
        ctx["sha"] = ctx["event"]["after"] = HEAD
        self.assertEqual(assignment_revision(task, RUN, REVISION, True), HEAD)
        with self.assertRaises(ValueError):
            assignment_revision(task, RUN, REVISION, False)
