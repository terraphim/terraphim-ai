"""Selected fields of KG push 57551 and shadow 57557, plus rejection cases."""

import unittest

from kg_pair import COMMANDS, assignment, check_status, timing, timestamp


def queued():
    run = dict(
        id=57551,
        repository=dict(full_name="terraphim/terraphim-kg-agents"),
        run_attempt=1,
        event="push",
        status="queued",
        head_sha="d6b33982d683186916a601bf6dc13aa34939b350",
        head_branch="task/kg-workspace-shadow",
        path="native-ci.yml@refs/heads/task/kg-workspace-shadow",
        created_at="2026-12-17T17:09:42Z",
    )
    job = dict(
        id=104037,
        run_id=57551,
        head_sha=run["head_sha"],
        labels=["terraphim-native"],
        name="build",
        runner_id=0,
        status="queued",
        started_at="1970-01-01T00:00:00Z",
    )
    return run, dict(jobs=[job], total_count=1)


class PairTests(unittest.TestCase):
    def test_unassigned_ignores_epoch_placeholder(self):
        run, jobs = queued()
        job = assignment(run, jobs, shadow=False)
        self.assertEqual(
            timing(run, job, timestamp("2026-12-17T17:10:42Z")), {"waiting_seconds": 60}
        )
        with self.assertRaises(ValueError):
            assignment(run, jobs, shadow=True)

    def test_only_dedicated_native_identity(self):
        run, jobs = queued()
        job = jobs["jobs"][0]
        run["status"] = job["status"] = "in_progress"
        job["runner_id"] = 50
        self.assertIs(assignment(run, jobs, shadow=False), job)
        for other in (0, 31, 38, 49, 51):
            job["runner_id"] = other
            with self.assertRaises(ValueError):
                assignment(run, jobs, shadow=False)

    def test_native_step_failure_invalidates_green_job(self):
        run, jobs = queued()
        job = jobs["jobs"][0]
        for record in (run, job):
            record.update(status="completed", conclusion="success")
        job.update(
            runner_id=50,
            steps=[
                dict(
                    name="Run " + cmd,
                    number=i,
                    status="completed",
                    conclusion="success",
                )
                for i, cmd in enumerate(COMMANDS)
            ],
        )
        assignment(run, jobs, shadow=False)
        job["steps"][2]["conclusion"] = "failure"
        with self.assertRaises(ValueError):
            assignment(run, jobs, shadow=False)

    def test_wrong_attempt_job_or_status(self):
        for field, value in [
            ("run_attempt", 2),
            ("head_sha", "0" * 40),
            ("event", "workflow_dispatch"),
            ("status", "completed"),
        ]:
            run, jobs = queued()
            run[field] = value
            with self.subTest(field=field), self.assertRaises(ValueError):
                assignment(run, jobs, shadow=False)
        run, jobs = queued()
        jobs["jobs"] *= 2
        with self.assertRaises(ValueError):
            assignment(run, jobs, shadow=False)

    def test_status_must_point_to_exact_native_job(self):
        status = dict(
            context="native-ci / build (push)",
            status="pending",
            target_url="/terraphim/terraphim-kg-agents/actions/runs/57551/jobs/104037",
        )
        check_status([status], "queued")
        with self.assertRaises(ValueError):
            check_status([status], "completed")
        stale = dict(
            status,
            status="success",
            target_url="/terraphim/terraphim-kg-agents/actions/runs/57557/jobs/104043",
        )
        with self.assertRaises(ValueError):
            check_status([stale, dict(status, status="success")], "completed")

    def test_provider_clock_is_not_guest_duration(self):
        run = dict(created_at="2026-12-17T17:35:26Z")
        job = dict(
            status="completed",
            started_at="2026-12-17T17:35:27Z",
            completed_at="2026-12-17T17:35:51Z",
        )
        self.assertEqual(
            timing(run, job, 0), dict(queue_seconds=1, job_seconds=24, total_seconds=25)
        )
        for value in [
            "1970-01-01T00:00:00Z",
            "2026-12-17T17:35:26Z",
            "2026-12-17T17:35:51",
        ]:
            with self.assertRaises(ValueError):
                timing(run, dict(job, completed_at=value), 0)
