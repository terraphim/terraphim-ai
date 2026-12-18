"""Offline Catalog workflow admission, real local handoff and public result checks."""

import base64
import gzip
import json
import os
from pathlib import Path
import tempfile
import unittest

import catalog_listener as listener
import kg_handoff

WORKFLOW = """name: Catalog Firecracker shadow
on:
  push:
    branches: [task/catalog-fc-shadow]
  workflow_dispatch:
jobs:
  verify:
    runs-on: terraphim-catalog-shadow
    timeout-minutes: 10
    steps:
      - name: Verify pinned source and run offline Catalog CI
        run: python3 -B -s small_trial.py catalog
"""
SHA = "7dffdcb96d83b248aaa834c857dac0a7d2656f8a"
JOB = ("57707", SHA, 104267)


def task(workflow=WORKFLOW, /, **changes):
    ctx = dict(
        repository="terraphim/grok-build-model-catalog",
        ref="refs/heads/task/catalog-fc-shadow",
        workflow="catalog-shadow.yml",
        actor="root",
        job="verify",
        run_id=JOB[0],
        run_attempt="1",
        sha=SHA,
        event_name="push",
        event={"after": SHA},
    )
    ctx.update(changes)
    return dict(
        id=str(JOB[2]),
        context=ctx,
        workflowPayload=base64.b64encode(gzip.compress(workflow.encode())).decode(),
    )


class CatalogListener(unittest.TestCase):
    def test_pinned_push_and_dispatch(self):
        self.assertEqual(listener.authorize(task()), JOB)
        normalized = WORKFLOW.replace("    timeout-minutes: 10\n", "").replace(
            "runs-on: terraphim-catalog-shadow", "runs-on: [terraphim-catalog-shadow]"
        )
        self.assertEqual(
            listener.authorize(
                task(normalized, event_name="workflow_dispatch", event={"inputs": {}})
            ),
            JOB,
        )

    def test_reject_untrusted_assignment(self):
        for field, value in (
            ("repository", "other/grok-build-model-catalog"),
            ("ref", "refs/heads/main"),
            ("workflow", "native-ci.yml"),
            ("actor", "other"),
            ("job", "build"),
            ("run_attempt", "2"),
            ("run_id", "../run"),
            ("sha", "a" * 40),
            ("event_name", "pull_request"),
            ("inputs", {"cmd": "test"}),
            ("event", {"inputs": {"mode": "bake"}}),
            ("event", {"after": "a" * 40}),
            ("event", {"ref": "refs/heads/main"}),
            ("event", {"deleted": True}),
        ):
            with self.subTest(field=field), self.assertRaises(ValueError):
                listener.authorize(task(**{field: value}))
        with self.assertRaises(ValueError):
            listener.authorize(dict(task(), id=True))
        with self.assertRaises(ValueError):
            listener.authorize(
                task(event={"repository": {"full_name": "other/catalog"}})
            )
        with self.assertRaises(ValueError):
            listener.authorize(
                task(event_name="workflow_dispatch", event={"ref": "main"})
            )

    def test_layer_cannot_use_old_ref_plan_or_pin(self):
        rev = listener.small_layer.PINS["catalog"]["workflow"]
        ctx = dict(
            sha=rev, ref="refs/heads/task/catalog-fc-layer", event={"after": rev}
        )
        plan = WORKFLOW.replace("fc-shadow", "fc-layer").replace(
            "small_trial.py", "small_layer.py"
        )
        self.assertEqual(listener.authorize(task(plan, **ctx)), (JOB[0], rev, JOB[2]))
        for invalid in (
            task(WORKFLOW, **ctx),
            task(plan, **(ctx | dict(ref=listener.REF))),
            task(plan, **(ctx | dict(sha=SHA))),
        ):
            with self.assertRaises(ValueError):
                listener.authorize(invalid)
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp).resolve()
            runner = dict(
                id="53",
                uuid="runner-id",
                token=os.urandom(16).hex(),
                name=listener.NAME,
                labels=[listener.LABEL],
            )
            with listener.exclusive(state) as directory:
                pin = state / "pin.json"
                listener.reserve(pin, dict(runner_id=53, sha=SHA), directory)
                with self.assertRaises(FileNotFoundError):
                    listener.check_pin(pin, runner, rev)
                listener.reserve(
                    state / "layer.json", dict(runner_id=53, sha=rev), directory
                )
                listener.check_pin(pin, runner, rev)
                with self.assertRaises(ValueError):
                    listener.check_pin(pin, runner, "a" * 40)

                listener.reserve(
                    state / "auto.json",
                    dict(runner_id=53, ref=listener.AUTO_REF),
                    directory,
                )
                listener.check_pin(pin, runner, "a" * 40)
                for invalid in ("0" * 40, "HEAD", "../rev"):
                    with self.assertRaises(ValueError):
                        listener.check_pin(pin, runner, invalid)

    def test_automatic_ref_is_not_a_wildcard(self):
        rev = "33240e99c86a55b579da84b8465887b2446ac200"
        plan = WORKFLOW.replace("fc-shadow", "fc-auto").replace(
            "small_trial.py", "small_auto.py"
        )
        ctx = dict(
            sha=rev,
            ref=listener.AUTO_REF,
            event={"after": rev, "ref": listener.AUTO_REF},
        )
        self.assertEqual(listener.authorize(task(plan, **ctx)), (JOB[0], rev, JOB[2]))
        for mutation in (
            dict(sha=SHA),
            dict(sha=listener.LAYER_SHA),
            dict(sha="0" * 40),
            dict(ref=listener.REF),
            dict(ref="refs/heads/main"),
            dict(event={"after": SHA}),
            dict(actor="other"),
        ):
            with self.assertRaises(ValueError):
                listener.authorize(task(plan, **(ctx | mutation)))
        with self.assertRaises(ValueError):
            listener.authorize(task(WORKFLOW, **ctx))

    def test_exact_plan(self):
        for old, new in (
            ("small_trial.py catalog", "small_trial.py catalog --bake"),
            ("verify:", "build:"),
            ("terraphim-catalog-shadow", "terraphim-native"),
            ("minutes: 10", "minutes: 60"),
            ("        run:", "        uses: actions/checkout\n        run:"),
            ("    steps:", "    steps:\n      - run: extra"),
        ):
            with self.subTest(old=old), self.assertRaises(ValueError):
                listener.authorize(task(WORKFLOW.replace(old, new)))

    def test_claim_recovery_revocation_and_delivery_barriers(self):
        with tempfile.TemporaryDirectory() as tmp:
            state = Path(tmp).resolve()
            pin = state / "pin.json"
            runner = dict(
                id="17",
                uuid="runner-id",
                token=os.urandom(16).hex(),
                name=listener.NAME,
                labels=[listener.LABEL],
            )
            with listener.exclusive(state) as directory:
                listener.reserve(pin, dict(runner_id=17, sha=SHA), directory)
                self.assertEqual(listener.load_pin(pin, runner), SHA)
                for change in (
                    dict(id=18),
                    dict(labels=["terraphim-native"]),
                    dict(ephemeral=True),
                    dict(token=""),
                ):
                    with self.assertRaises(ValueError):
                        listener.load_pin(pin, dict(runner, **change))
                listener.reserve(state / listener.CLAIM, dict(runner_id=17), directory)
                listener.reserve(
                    state / JOB[0], dict(run=JOB[0], sha=SHA, task=JOB[2]), directory
                )
                kg_handoff.start(state, *JOB)
                with self.assertRaises(ValueError):
                    listener.pending(state)
                listener.clear_claim(state, directory)
            with listener.exclusive(state) as directory:
                self.assertEqual(listener.pending(state), JOB)
                listener.recheck(state, pin, runner, JOB)
                with self.assertRaises(FileExistsError):
                    listener.reserve(state / JOB[0], {}, directory)
                pin.chmod(0o644)
                with self.assertRaises(ValueError):
                    listener.recheck(state, pin, runner, JOB)
                kg_handoff.claim_delivery(state, *JOB)
                with self.assertRaises(ValueError):
                    listener.pending(state)

    def test_sanitized_success_and_failure(self):
        report = dict(
            tests=22,
            ignored=0,
            digest="5eed529c79df4453760cdfc70ab3d3060e69b0364fc0096bf86bae57efdfa295",
            sha=SHA,
            run=JOB[0],
            boot="75340647-ba34-4b6b-a33c-88a2a9881492",
            seconds=37.1,
            build_events=0,
            binding="private",
            guest_log="private",
        )
        code, rows, steps = listener.result_rows(report)
        self.assertEqual((code, len(rows), steps[0]["logLength"]), (1, 2, 2))
        self.assertEqual(
            rows[0], "[Success] python3 -B -s small_trial.py catalog (exit Some(0))"
        )
        self.assertTrue(rows[1].startswith("CATALOG_RESULT "))
        self.assertEqual(
            set(json.loads(rows[1].split(" ", 1)[1])),
            {
                "run",
                "sha",
                "boot",
                "tests",
                "ignored",
                "digest",
                "seconds",
                "build_events",
            },
        )
        self.assertNotIn("private", str(rows))
        code, rows, steps = listener.result_rows(None)
        self.assertEqual((code, len(rows), steps[0]["result"]), (2, 1, 0))
        self.assertNotIn("exit Some", rows[0])
