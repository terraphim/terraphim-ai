"""Offline ACP admission and durable listener boundary tests; no provider traffic."""

import base64
import gzip
import json
import os
from pathlib import Path
import tempfile
import unittest

import acp_listener as listener
import kg_handoff as handoff


# Checked against .gitea/workflows/acp-shadow.yml at the R19 operator pin.
WORKFLOW = """name: ACP Firecracker shadow
on:
  workflow_dispatch:
jobs:
  verify:
    runs-on: terraphim-acp-shadow
    timeout-minutes: 10
    steps:
      - name: Release-train check (pinned offline checker)
        run: bash scripts/train-check.sh --release
      - name: Format check
        run: cargo fmt --all -- --check
      - name: Clippy (pedantic + nursery)
        run: cargo clippy --workspace --all-targets --locked -- -W clippy::pedantic -W clippy::nursery
      - name: Workspace tests
        run: cargo test --workspace --locked
"""
RUN = "12345"
SHA = listener.REVISION
JOB = (RUN, SHA, 8765)


def assignment(workflow=WORKFLOW):
    return dict(
        id=str(JOB[2]),
        workflowPayload=base64.b64encode(gzip.compress(workflow.encode())).decode(),
        context=dict(
            repository="terraphim/agent-communication-protocol",
            ref="refs/heads/task/acp-fc-shadow",
            workflow="acp-shadow.yml",
            event_name="workflow_dispatch",
            actor="root",
            job="verify",
            run_id=RUN,
            run_attempt="1",
            sha=SHA,
            event={"inputs": {}},
        ),
    )


class AdmissionTests(unittest.TestCase):
    def test_exact_and_normalized_payload(self):
        for wf in [
            WORKFLOW,
            WORKFLOW.replace("    timeout-minutes: 10\n", "").replace(
                "runs-on: terraphim-acp-shadow", "runs-on: [terraphim-acp-shadow]"
            ),
        ]:
            self.assertEqual(listener.authorize(assignment(wf), RUN, SHA), SHA)

    def test_reject_identity_or_inputs(self):
        for key, value in [
            ("repository", "terraphim/terraphim-kg-agents"),
            ("ref", "refs/heads/main"),
            ("event_name", "push"),
            ("actor", "other"),
            ("sha", "0" * 40),
            ("workflow", "ci.yml"),
            ("job", "build"),
            ("run_id", "54321"),
            ("run_attempt", "2"),
            ("inputs", {"command": "fmt"}),
            ("event", {"inputs": {"mode": "prepare"}}),
        ]:
            task = assignment()
            task["context"][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                listener.authorize(task, RUN, SHA)
        with self.assertRaises(ValueError):
            listener.authorize(assignment(), "../run", SHA)

    def test_require_four_exact_steps(self):
        for old, new in [
            (
                "      - name: Workspace tests",
                "      - run: cargo test\n      - name: Workspace tests",
            ),
            ("timeout-minutes: 10", "timeout-minutes: 11"),
            ("runs-on: terraphim-acp-shadow", "runs-on: terraphim-native"),
            ("cargo test --workspace --locked", "cargo test --lib"),
            ("run: cargo fmt", "uses: actions/checkout\n        run: cargo fmt"),
            (
                "      - name: Workspace tests\n        run: cargo test --workspace --locked\n",
                "",
            ),
        ]:
            wf = WORKFLOW.replace(old, new)
            with self.subTest(old=old), self.assertRaises(ValueError):
                listener.authorize(assignment(wf), RUN, SHA)

    def test_pin_is_bound_to_registered_identity(self):
        with (
            tempfile.TemporaryDirectory() as tmp,
            listener.exclusive(Path(tmp).resolve()) as directory,
        ):
            pin = Path(tmp) / "pin.json"
            listener.reserve(pin, dict(runner_id=17, sha=SHA), directory)
            runner = dict(
                id="17",
                name=listener.NAME,
                labels=[listener.LABEL],
                uuid="example-uuid",
                token=os.urandom(16).hex(),
            )
            self.assertEqual(listener.load_pin(pin, runner), SHA)
            for field, val in [
                ("id", 18),
                ("name", "other"),
                ("labels", ["terraphim-native"]),
                ("ephemeral", True),
                ("uuid", ""),
            ]:
                with self.subTest(field=field), self.assertRaises(ValueError):
                    listener.load_pin(pin, dict(runner, **{field: val}))
            pin.chmod(0o644)
            with self.assertRaises(ValueError):
                listener.load_pin(pin, runner)


class AutoTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.home = Path(tmp.name).resolve()
        self.state = self.home / "state"
        self.state.mkdir(mode=0o700)
        self.runner = dict(
            id="52",
            name=listener.NAME,
            labels=[listener.LABEL],
            uuid="test",
            token=os.urandom(16).hex(),
        )
        self.write(self.home / "pin.json", dict(runner_id=52, sha=SHA))
        self.auto = self.home / "auto.json"
        self.config = dict(runner_id=52, branch="task/acp-fc-auto")

    @staticmethod
    def write(path, doc):
        path.write_text(json.dumps(doc))
        path.chmod(0o600)

    def push(self, sha, workflow=None, *, branch="task/acp-fc-auto"):
        wf = WORKFLOW.replace(
            "  workflow_dispatch:", f"  push:\n    branches: [{branch}]"
        )
        task = assignment(wf if workflow is None else workflow)
        ref = "refs/heads/" + branch
        task["context"].update(
            event_name="push", ref=ref, sha=sha, event=dict(ref=ref, after=sha)
        )
        return task

    def test_main_is_independently_armed_and_durably_distinct(self):
        sha = "b" * 40
        main = self.home / "main.json"
        config = dict(runner_id=52, branch="main")

        def admit(task):
            return listener.admit_task(self.home, self.runner, task, RUN, SHA)

        task = self.push(sha, branch="main")
        self.write(self.auto, self.config)
        with self.assertRaises(FileNotFoundError):
            admit(task)
        self.assertEqual(admit(self.push(sha)), ("push", sha))
        self.auto.unlink()
        self.write(main, config)
        event, revision = admit(task)
        self.assertEqual((event, revision), ("main", sha))
        with self.assertRaises(FileNotFoundError):
            admit(self.push(sha))
        self.assertEqual(admit(assignment()), ("workflow_dispatch", SHA))
        job = (RUN, sha, JOB[2])
        self.write(
            listener.route_path(self.state, job),
            dict(run=RUN, sha=sha, task=job[2], event=event),
        )
        listener.recheck(self.state, self.home, self.runner, job)
        self.write(self.auto, self.config)
        main.unlink()
        with self.assertRaises(FileNotFoundError):
            listener.recheck(self.state, self.home, self.runner, job)
        for bad in [
            dict(config, branch=listener.AUTO_BRANCH),
            dict(config, runner_id="52"),
            dict(config, extra=True),
        ]:
            self.write(main, bad)
            with self.assertRaises(ValueError):
                admit(task)
        self.write(main, config)
        main.chmod(0o644)
        with self.assertRaises(ValueError):
            admit(task)
        main.chmod(0o600)
        self.write(self.home / "pin.json", dict(runner_id=52, sha=sha))
        with self.assertRaises(ValueError):
            admit(task)

    def test_main_context_sha_and_plan(self):
        self.write(self.home / "main.json", dict(runner_id=52, branch="main"))

        def admit(task):
            return listener.admit_task(self.home, self.runner, task, RUN, SHA)

        for sha in [SHA, "0" * 40, "not-a-sha"]:
            with self.assertRaises(ValueError):
                admit(self.push(sha, branch="main"))
        sha = "a" * 40
        for key, val in [
            ("actor", "other"),
            ("event_name", "main"),
            ("event_name", "pull_request"),
            ("ref", "refs/tags/main"),
            ("job", "build"),
            ("workflow", "ci.yml"),
            ("inputs", {"a": 1}),
            ("event", {"ref": "refs/heads/other"}),
        ]:
            task = self.push(sha, branch="main")
            task["context"][key] = val
            with self.subTest(key=key), self.assertRaises(ValueError):
                admit(task)
        for token in ["terraphim-acp-shadow", "cargo test --workspace --locked"]:
            with self.assertRaises(ValueError):
                admit(
                    self.push(sha, WORKFLOW.replace(token, "different"), branch="main")
                )

    def test_exact_auto_push_and_dispatch_separation(self):
        sha = "b" * 40
        self.assertEqual(
            listener.authorize(self.push(sha), RUN, sha, automatic=True), sha
        )
        with self.assertRaises(ValueError):
            listener.authorize(self.push(SHA), RUN, SHA)
        with self.assertRaises(ValueError):
            listener.authorize(assignment(), RUN, SHA, automatic=True)
        for key, value in [
            ("actor", "other"),
            ("ref", listener.DISPATCH_REF),
            ("workflow", "ci.yml"),
            ("job", "build"),
            ("inputs", {"sha": sha}),
            ("run_attempt", "2"),
            ("event", {"inputs": {"a": 1}}),
            ("event", {"ref": listener.DISPATCH_REF}),
            ("event", {"after": SHA}),
            ("event", {"deleted": True}),
        ]:
            task = self.push(sha)
            task["context"][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                listener.authorize(task, RUN, sha, automatic=True)
        for wrong in ["0" * 40, "A" * 40, "deadbeef", "", None, "a" * 41]:
            with self.subTest(wrong=wrong), self.assertRaises(ValueError):
                listener.authorize(self.push(wrong), RUN, wrong, automatic=True)
        for old, new in [
            ("cargo test --workspace --locked", "cargo test --lib"),
            ("runs-on: terraphim-acp-shadow", "runs-on: terraphim-native"),
        ]:
            with self.assertRaises(ValueError):
                listener.authorize(
                    self.push(sha, WORKFLOW.replace(old, new)), RUN, sha, automatic=True
                )

    def test_opt_in_is_private_and_additional(self):
        def check():
            listener.check_policy(self.home, self.runner, "push", "b" * 40)

        listener.check_policy(self.home, self.runner, "workflow_dispatch", SHA)
        with self.assertRaises(FileNotFoundError):
            check()
        for bad in [
            dict(self.config, runner_id="52"),
            dict(self.config, runner_id=1),
            dict(self.config, branch="main"),
            dict(self.config, other=1),
        ]:
            self.write(self.auto, bad)
            with self.assertRaises(ValueError):
                check()
        self.write(self.auto, self.config)
        check()
        self.auto.chmod(0o644)
        with self.assertRaises(ValueError):
            check()
        self.auto.unlink()
        self.auto.symlink_to(self.home / "pin.json")
        with self.assertRaises(ValueError):
            check()
        self.auto.unlink()
        self.write(self.auto, self.config)
        self.write(self.home / "pin.json", dict(runner_id=52, sha="b" * 40))
        with self.assertRaises(ValueError):
            check()

    def test_recovery_rejects_push_using_dispatch_sha_and_revoked_policy(self):
        job = (RUN, SHA, JOB[2])
        record = dict(run=RUN, sha=SHA, task=JOB[2], event="push")
        path = listener.route_path(self.state, job)

        def recheck():
            listener.recheck(self.state, self.home, self.runner, job)

        with self.assertRaises(FileNotFoundError):
            recheck()
        self.write(path, record)
        self.write(self.auto, self.config)
        with self.assertRaises(ValueError):
            recheck()
        job = (RUN, "c" * 40, JOB[2])
        self.write(path, dict(record, sha=job[1]))
        recheck()
        self.auto.unlink()
        with self.assertRaises(FileNotFoundError):
            recheck()
        job = (RUN, SHA, JOB[2])
        self.write(path, dict(record, event="workflow_dispatch"))
        recheck()
        for bad in [
            dict(record, event="unknown"),
            dict(record, sha="b" * 40),
            dict(record, task=1),
        ]:
            self.write(path, bad)
            with self.assertRaises(ValueError):
                recheck()


class HandoffTests(unittest.TestCase):
    def test_crash_boundaries_single_instance_and_receipt(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp).resolve()
            with listener.exclusive(state) as directory:
                with self.assertRaises(BlockingIOError), listener.exclusive(state):
                    self.fail("second listener acquired state")
                listener.reserve(state / listener.CLAIM, {}, directory)
                with self.assertRaises(FileExistsError):
                    listener.reserve(state / listener.CLAIM, {}, directory)
                record = dict(run=RUN, sha=SHA, task=JOB[2])
                listener.reserve(state / RUN, record, directory)
                handoff.start(state, *JOB)
                listener.clear_claim(state, directory)
            with listener.exclusive(state) as directory:
                self.assertEqual(handoff.pending(state), JOB)
                handoff.claim_delivery(state, *JOB)
            with listener.exclusive(state) as directory:
                with self.assertRaisesRegex(ValueError, "uncertain"):
                    handoff.pending(state)
                handoff.finish(state, *JOB)
                with self.assertRaises(FileExistsError):
                    listener.reserve(state / RUN, record, directory)
                self.assertIsNone(handoff.pending(state))
                self.assertEqual(os.listdir(state), [RUN])

    def test_definite_failure_has_four_unverified_steps_unknown_is_not_failure(self):
        class Failed(ValueError):
            pass

        def failed(*job):
            raise Failed()

        def ambiguous(*job):
            raise TimeoutError()

        code, rows, steps = listener.outcome(JOB, failed, Failed, None)
        self.assertEqual(code, 2)
        self.assertEqual([r.split(": ", 1)[1] for r in rows], list(listener.STEPS))
        self.assertEqual(
            [(s["id"], s["result"]) for s in steps], [(i, 0) for i in range(4)]
        )
        with self.assertRaises(TimeoutError):
            listener.outcome(JOB, ambiguous, Failed, None)


if __name__ == "__main__":
    unittest.main()
