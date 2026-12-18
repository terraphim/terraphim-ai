"""Offline admission, real filesystem publication, and private transcript checks."""

import os
from pathlib import Path
import tempfile
import unittest

import core_native as c

EVIDENCE = (
    Path(__file__).resolve().parents[4]
    / "terraphim-ai/.docs/runner-checkpoints-core-r24"
)
PILOT = Path(os.environ.get("CORE_PILOT_NATIVE_LOG", EVIDENCE / "pilot-native.log"))


def records():
    run = dict(
        repository={"full_name": "terraphim/terraphim-core"},
        id=57706,
        run_attempt=1,
        event="push",
        head_sha=c.SHA,
        head_branch="task/fc-core-offline",
        path="native-ci.yml@refs/heads/task/fc-core-offline",
        status="completed",
        conclusion="success",
    )
    steps = [
        dict(name=name, number=i, status="queued", conclusion=None)
        for i, name in enumerate(c.NAMES)
    ]
    job = dict(
        id=104266,
        run_id=57706,
        runner_id=31,
        name="build",
        head_sha=c.SHA,
        labels=["terraphim-native"],
        status="completed",
        conclusion="success",
        steps=steps,
    )
    return run, dict(total_count=1, jobs=[job])


class Native(unittest.TestCase):
    def test_metadata(self):
        run, jobs = records()
        c.assignment(run, jobs)
        for step in jobs["jobs"][0]["steps"]:
            step.update(status="completed", conclusion="success")
        c.assignment(run, jobs)
        for field, value in dict(
            id=57705,
            event="workflow_dispatch",
            run_attempt=True,
            head_branch="main",
            head_sha="0" * 40,
            path="other.yml",
            repository={"full_name": "other/core"},
        ).items():
            with self.subTest(field=field), self.assertRaises(ValueError):
                c.assignment(dict(run, **{field: value}), jobs)
        job = jobs["jobs"][0]
        for field, value in dict(
            id=104221,
            runner_id=1,
            name="verify",
            labels=["other"],
            conclusion="failure",
            head_sha="0" * 40,
            steps=job["steps"][:-1],
        ).items():
            with self.subTest(field=field), self.assertRaises(ValueError):
                c.assignment(run, dict(jobs, jobs=[dict(job, **{field: value})]))
        for change in (
            dict(name="different"),
            dict(number=True),
            dict(status="queued", conclusion=""),
            dict(conclusion="failure"),
        ):
            steps = job["steps"].copy()
            steps[1] = dict(steps[1], **change)
            with self.assertRaises(ValueError):
                c.assignment(run, dict(jobs, jobs=[dict(job, steps=steps)]))

    def test_private_exclusive_file(self):
        with tempfile.TemporaryDirectory() as d:
            path = Path(d) / "pilot-native.log"
            c.publish(path, b"bytes\r\n")
            self.assertEqual(path.stat().st_mode & 0o777, 0o600)
            with self.assertRaises(FileExistsError):
                c.publish(path, b"new")
            link = path.with_suffix(".link")
            link.symlink_to(path)
            with self.assertRaises(FileExistsError):
                c.publish(link, b"new")
            self.assertEqual(path.read_bytes(), b"bytes\r\n")
            public = Path(d) / "public"
            public.mkdir()
            public.chmod(0o755)
            with self.assertRaises(ValueError):
                c.publish(public / "log", b"private")
            self.assertEqual(set(Path(d).iterdir()), {path, link, public})

    @unittest.skipUnless(
        (EVIDENCE / "native.log").is_file(), "old private reference not supplied"
    )
    def test_previous_run_rejected(self):
        with self.assertRaises(ValueError):
            c.verify_log((EVIDENCE / "native.log").read_bytes().decode())

    @unittest.skipUnless(PILOT.is_file(), "private pilot transcript not supplied")
    def test_saved_pilot(self):
        log = PILOT.read_bytes().decode()
        self.assertEqual(c.verify_log(log), c.core_trial.NATIVE)
        with self.assertRaises(ValueError):
            c.verify_log(log + "\n")
