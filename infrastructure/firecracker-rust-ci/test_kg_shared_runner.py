"""Offline admission regressions; do not register, declare, or claim a task."""

import base64
import gzip
import unittest

from kg_shared_runner import authorize, assignment_revision


# Exact kg-shared.yml blob contents at the first shared-workflow commit.
REVISION = "de3f8a14910b49631fed8dbba5852847e8ed04e9"
REF = "refs/heads/task/kg-full-ci"
RUN = "57601"
WORKFLOW = """name: kg-shared
on:
  push:
    branches: [task/kg-full-ci]
  workflow_dispatch:
jobs:
  verify:
    runs-on: terraphim-kg-shared
    timeout-minutes: 15
    steps:
      - run: cargo fmt --all -- --check
      - run: cargo clippy --workspace --all-targets -- -D warnings
      - run: cargo build --workspace
      - run: cargo test --workspace --no-fail-fast
"""


def assignment(kind, workflow=WORKFLOW):
    event = (
        {"ref": REF, "after": REVISION}
        if kind == "push"
        else {"inputs": {}, "ref": REF}
    )
    return {
        "id": "81001",
        "workflowPayload": base64.b64encode(workflow.encode()).decode(),
        "context": {
            "repository": "terraphim/terraphim-kg-agents",
            "workflow": "kg-shared.yml",
            "job": "verify",
            "ref": REF,
            "sha": REVISION,
            "event_name": kind,
            "event": event,
            "run_id": RUN,
            "run_attempt": "1",
        },
    }


class SharedAdmissionTests(unittest.TestCase):
    def test_push_and_inputless_dispatch_return_the_operator_revision(self):
        for kind in ("push", "workflow_dispatch"):
            with self.subTest(kind=kind):
                self.assertEqual(authorize(assignment(kind), RUN, REVISION), REVISION)

    def test_tracking_requires_operator_and_preserves_exact_mode(self):
        task = assignment("push")
        ctx = task["context"]
        ctx["sha"] = ctx["event"]["after"] = "b" * 40
        for actor in (None, "other"):
            ctx["actor"] = actor
            with self.assertRaises(ValueError):
                assignment_revision(task, RUN, REVISION, True)
        ctx["actor"] = "root"
        self.assertEqual(assignment_revision(task, RUN, REVISION, True), ctx["sha"])
        with self.assertRaises(ValueError):
            assignment_revision(task, RUN, REVISION, False)
        ctx["ref"] = "refs/heads/main"
        with self.assertRaises(ValueError):
            assignment_revision(task, RUN, REVISION, True)

    def test_compressed_plan_with_normalized_label(self):
        task = assignment("push")
        raw = WORKFLOW.replace(
            "runs-on: terraphim-kg-shared", "runs-on: [terraphim-kg-shared]"
        )
        task["workflowPayload"] = base64.b64encode(gzip.compress(raw.encode())).decode()
        self.assertEqual(authorize(task, RUN, REVISION), REVISION)

    def test_invalid_run_id_even_if_context_agrees(self):
        for run in ("0", "01", "../1", "9" * 17):
            with self.subTest(run=run):
                task = assignment("push")
                task["context"]["run_id"] = run
                with self.assertRaises(ValueError):
                    authorize(task, run, REVISION)

    def test_context_must_match_assignment_and_operator_pin(self):
        for kind in ("push", "workflow_dispatch"):
            for key, wrong in (
                ("repository", "someone/terraphim-kg-agents"),
                ("workflow", "native-ci.yml"),
                ("job", "build"),
                ("ref", "refs/heads/main"),
                ("ref", "refs/tags/task/kg-full-ci"),
                ("sha", "a" * 40),
                ("run_id", "57602"),
                ("run_attempt", "2"),
                ("event_name", "pull_request"),
                ("event_name", None),
            ):
                with self.subTest(kind=kind, key=key, wrong=wrong):
                    task = assignment(kind)
                    if wrong is None:
                        del task["context"][key]
                    else:
                        task["context"][key] = wrong
                    with self.assertRaises((ValueError, KeyError)):
                        authorize(task, RUN, REVISION)

    def test_neither_event_accepts_inputs_in_either_location(self):
        for kind in ("push", "workflow_dispatch"):
            for location in ("context", "event"):
                with self.subTest(kind=kind, location=location):
                    task = assignment(kind)
                    ctx = task["context"]
                    (ctx if location == "context" else ctx["event"])["inputs"] = {
                        "backend": "native"
                    }
                    with self.assertRaises(ValueError):
                        authorize(task, RUN, REVISION)

    def test_exact_job_and_ordered_steps_only(self):
        for old, new in (
            ("  verify:", "  unexpected:"),
            ("terraphim-kg-shared", "terraphim-native"),
            ("terraphim-kg-shared", "[terraphim-kg-shared, terraphim-native]"),
            ("timeout-minutes: 15", "timeout-minutes: 30"),
            ("    steps:", "    container: untrusted\n    steps:"),
            (
                "      - run: cargo fmt",
                "      - uses: actions/checkout@v4\n      - run: cargo fmt",
            ),
            (
                "cargo build --workspace",
                "cargo build --workspace\n        working-directory: elsewhere",
            ),
            ("      - run: cargo build --workspace\n", ""),
            (
                "cargo test --workspace --no-fail-fast",
                "cargo test --workspace --lib --no-fail-fast",
            ),
            (
                "cargo build --workspace\n      - run: cargo test --workspace --no-fail-fast",
                "cargo test --workspace --no-fail-fast\n      - run: cargo build --workspace",
            ),
        ):
            self.assertEqual(WORKFLOW.count(old), 1)
            for kind in ("push", "workflow_dispatch"):
                with self.subTest(kind=kind, change=new):
                    task = assignment(kind, WORKFLOW.replace(old, new))
                    with self.assertRaises((ValueError, KeyError)):
                        authorize(task, RUN, REVISION)
