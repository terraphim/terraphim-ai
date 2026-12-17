"""Native comparison admission and fail-closed delivery."""

import base64
import gzip
import json
import tempfile
from pathlib import Path
import unittest
from unittest.mock import patch

import kg_compare as kg


def assignment(run="57551", extra=None):
    branch, sha = kg.PINS[run]
    ctx = dict(
        repository=kg.REPO,
        ref="refs/heads/" + branch,
        sha=sha,
        job="build",
        event_name="push",
        run_id=run,
        run_attempt="1",
        workflow="native-ci.yml",
    )
    steps = [dict(run=cmd) for cmd in kg.COMMANDS]
    steps[0].update(extra or {})
    data = json.dumps(
        {"jobs": {"build": {"runs-on": [kg.LABEL], "steps": steps}}}
    ).encode()
    return dict(
        id="123",
        context=ctx,
        workflowPayload=base64.b64encode(gzip.compress(data)).decode(),
    )


class NativeTests(unittest.TestCase):
    def setUp(self):
        d = tempfile.TemporaryDirectory()
        self.addCleanup(d.cleanup)
        self.receipts = Path(d.name)

    def test_reverse_order_and_no_replay(self):
        with patch.object(kg, "execute", return_value=True) as execute:
            kg.handle(assignment(), set(kg.PINS), self.send, self.receipts)
            with self.assertRaises(ValueError):
                kg.handle(assignment(), set(kg.PINS), self.send, self.receipts)
            execute.assert_called_once()

    def test_pins_are_distinct(self):
        for run in kg.PINS:
            kg.validate(assignment(run), run)
        with self.assertRaises(ValueError):
            kg.validate(assignment(), "57509")

    def test_native_yaml_and_unsafe_tag(self):
        task = assignment()
        source = (
            "name: native-ci\non:\n  push:\n  workflow_dispatch:\njobs:\n  build:\n    runs-on: terraphim-native\n    steps:\n"
            + "".join("      - run: " + cmd + "\n" for cmd in kg.COMMANDS)
        )
        task["workflowPayload"] = base64.b64encode(source.encode()).decode()
        kg.validate(task, "57551")
        task["workflowPayload"] = base64.b64encode(b"!!python/tuple []").decode()
        with self.assertRaises(kg.yaml.YAMLError):
            kg.validate(task, "57551")

    def test_wrong_context(self):
        for key in assignment()["context"]:
            task = assignment()
            task["context"][key] = "different"
            with self.subTest(key=key), self.assertRaises(ValueError):
                kg.validate(task, "57551")

    def test_no_extra_directives(self):
        for extra in [
            dict(run="true"),
            dict(uses="action"),
            dict(env={}),
            dict(shell="bash"),
        ]:
            with self.assertRaises(ValueError):
                kg.validate(assignment(extra=extra), "57551")

    def test_no_work_on_rejection(self):
        with patch.object(kg, "execute") as execute, self.assertRaises(ValueError):
            kg.handle(assignment(), {"57509"}, self.send, self.receipts)
        execute.assert_not_called()
        self.assertEqual(self.result, 2)

    def send(self, method, body):
        if method == "UpdateLog":
            return dict(ackIndex=getattr(self, "ack", len(body["rows"])))
        self.result = body["state"]["result"]
        return dict(state=body["state"])

    def test_short_ack_fails_job_without_replay(self):
        self.ack = 0
        with (
            patch.object(
                kg,
                "execute",
                side_effect=lambda run, rows, steps: rows.append("line") or True,
            ) as execute,
            self.assertRaises(ValueError),
        ):
            kg.handle(assignment(), {"57551"}, self.send, self.receipts)
        execute.assert_called_once()
        self.assertEqual(self.result, 2)

    def test_confirmed_success(self):
        with patch.object(kg, "execute", return_value=True):
            kg.handle(assignment(), {"57551"}, self.send, self.receipts)
        self.assertEqual(self.result, 1)
