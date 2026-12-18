"""Offline Gitea evidence for KG shared and native jobs."""

import unittest

from kg_full import COMMANDS, REF, guest_steps
from kg_shadow import REPO
from kg_shared_verify import check_log, observe
from kg_suite import suite
from kg_workspace import fingerprint
from test_kg_shared_suite import transcript

SHA = "a" * 40
NATIVE = transcript().replace("KG_SERIAL ", "")
CASES = suite(NATIVE)["cases"]


def stamped(lines):
    return "".join("2026-12-18T10:00:00Z " + line + "\n" for line in lines)


def shared(cases=CASES):
    rows = []
    guest_steps(rows, [], len(COMMANDS))
    rows.append(
        f"KG shared sha={SHA} mode=cache tests={len(cases)} restores=0 hits=12 misses=2"
    )
    rows.extend("PASS " + case for case in cases)
    return stamped(rows)


def native_rows():
    # Runner 31 sends libtest stdout first, then Cargo's stderr headers.
    rows = []
    guest_steps(rows, [], len(COMMANDS))
    headers = []
    for line in NATIVE.splitlines():
        if line.strip().startswith(("Running ", "Doc-tests ")):
            headers.append(line)
        elif not line.startswith("Executable "):
            rows.append(line)
    return stamped(rows + headers + ["runner cleanup complete"])


def records():
    data = {f"commits/{SHA}/statuses": []}
    for run_id, runner, workflow, name, label, log in (
        (57638, 51, "kg-shared", "verify", "terraphim-kg-shared", shared()),
        (
            57637,
            31,
            "native-ci",
            "build",
            "terraphim-native",
            native_rows(),
        ),
    ):
        job_id = run_id + 50000
        path = f"actions/runs/{run_id}"
        passed = dict(status="completed", conclusion="success")
        data[path] = dict(
            id=run_id,
            repository=dict(full_name=REPO),
            head_sha=SHA,
            head_branch=REF.removeprefix("refs/heads/"),
            run_attempt=1,
            path=f"{workflow}.yml@{REF}",
            event="push",
            **passed,
        )
        step_state = dict(status="queued") if runner == 31 else passed
        steps = [
            dict(number=i, name="Run " + cmd, **step_state)
            for i, cmd in enumerate(COMMANDS)
        ]
        job = dict(
            id=job_id,
            run_id=run_id,
            runner_id=runner,
            head_sha=SHA,
            name=name,
            labels=[label],
            steps=steps,
            **passed,
        )
        data[path + "/jobs"] = dict(total_count=1, jobs=[job])
        data[f"actions/jobs/{job_id}/logs"] = log
        data[f"commits/{SHA}/statuses"].append(
            dict(
                context=f"{workflow} / {name} (push)",
                status="success",
                target_url=f"/{REPO}/{path}/jobs/{job_id}",
            )
        )
    return data


class Verification(unittest.TestCase):
    def setUp(self):
        self.data = records()

    def get(self, path, *, text=False):
        self.assertEqual(text, path.endswith("/logs"))
        return self.data[path]

    def verify(self):
        return observe(self.get, 57638, SHA, 51, native_run=57637)

    def test_compare_same_revision_native(self):
        result = self.verify()
        self.assertEqual(result["native"]["runner"], 31)
        self.assertEqual(result["native"]["case_digest"], result["case_digest"])
        self.assertEqual(result["native"]["tests"], len(CASES))

    def test_main_requires_opt_in_exact_branch_and_path(self):
        run = self.data["actions/runs/57638"]
        for field, value in (
            ("head_branch", "main"),
            ("path", "kg-shared.yml@refs/heads/main"),
        ):
            with self.assertRaises(ValueError):
                observe(self.get, 57638, SHA, 51, main=True)
            run[field] = value
            with self.assertRaises(ValueError):
                observe(self.get, 57638, SHA, 51)
        for event in ("push", "workflow_dispatch"):
            run["event"] = event
            result = observe(self.get, 57638, SHA, 51, main=True)
            self.assertEqual("status_target" in result, event == "push")
            self.assertEqual(result["cases"], CASES)

    def test_main_rejects_native_comparison_and_wrong_runner_before_get(self):
        with self.assertRaises(ValueError):
            observe(self.fail, 57638, SHA, 51, native_run=57637, main=True)
        with self.assertRaises(ValueError):
            observe(self.fail, 57638, SHA, 50, main=True)

    def test_exact_restore_counts(self):
        for count in (0, 1):
            result = check_log(shared().replace("restores=0", f"restores={count}"), SHA)
            self.assertEqual(
                (result["restores"], result["hits"], result["misses"]), (count, 12, 2)
            )

    def test_dispatch_without_comparison(self):
        self.data["actions/runs/57638"]["event"] = "workflow_dispatch"
        del self.data[f"commits/{SHA}/statuses"]
        result = observe(self.get, 57638, SHA, 51)
        self.assertNotIn("native", result)
        self.assertNotIn("status_target", result)

    def test_native_empty_successes_before_exact_target(self):
        statuses = self.data[f"commits/{SHA}/statuses"]
        shared_status, exact = statuses
        empty = dict(exact, target_url="")
        for count in (1, 2):
            statuses[:] = [empty] * count + [
                shared_status,
                exact,
                dict(exact, status="pending"),
            ]
            self.assertEqual(
                self.verify()["native"]["status_target"], exact["target_url"]
            )

    def test_native_cannot_skip_conflicts_or_omit_exact_target(self):
        statuses = self.data[f"commits/{SHA}/statuses"]
        shared_status, exact = statuses
        empty = dict(exact, target_url="")
        for history in (
            [empty],
            [empty, dict(empty, status="failure"), exact],
            [empty, dict(empty, status="pending"), exact],
            [empty, dict(exact, status="failure"), exact],
            [empty, dict(exact, status="pending"), exact],
            [empty, dict(exact, target_url="/stale"), exact],
            [dict(exact, target_url=None), exact],
            [dict(context=exact["context"], status="success"), exact],
        ):
            statuses[:] = [shared_status, *history]
            with self.subTest(history=history), self.assertRaises(ValueError):
                self.verify()

    def test_shared_empty_success_is_not_skipped(self):
        statuses = self.data[f"commits/{SHA}/statuses"]
        statuses.insert(0, dict(statuses[0], target_url=""))
        with self.assertRaises(ValueError):
            self.verify()

    def test_native_identity_and_current_status_required(self):
        run = self.data["actions/runs/57637"]
        job = self.data["actions/runs/57637/jobs"]["jobs"][0]
        status = self.data[f"commits/{SHA}/statuses"][1]
        for record, field, wrong in (
            (run, "head_sha", "b" * 40),
            (run, "run_attempt", 2),
            (run, "event", "workflow_dispatch"),
            (job, "head_sha", "b" * 40),
            (job, "runner_id", 50),
            (job, "labels", ["other"]),
            (job["steps"][0], "conclusion", "failure"),
            (status, "target_url", "/stale"),
        ):
            old = record.copy()
            record[field] = wrong
            with self.subTest(field=field), self.assertRaises(ValueError):
                self.verify()
            record.clear()
            record.update(old)

    def test_native_requires_complete_exits_and_target_headers(self):
        path = "actions/jobs/107637/logs"
        log = self.data[path]
        for bad in (
            log.replace("[Success]", "[Failure]", 1),
            log.replace("Running ", "Missing ", 1),
            log
            + next(line for line in log.splitlines() if "Doc-tests " in line)
            + "\n",
        ):
            self.data[path] = bad
            with self.assertRaises(ValueError):
                self.verify()

    def test_native_must_match_names_not_just_count(self):
        path = "actions/jobs/107637/logs"
        log = self.data[path]
        for before, after in (
            ("smoke::new_case", "smoke::other"),
            ("0 ignored", "1 ignored"),
            ("... ok", "... FAILED"),
        ):
            self.assertIn(before, log)
            self.data[path] = log.replace(before, after, 1)
            with self.subTest(before=before), self.assertRaises(ValueError):
                self.verify()

    def test_generation_has_no_mbx_counters(self):
        log = shared().replace("mode=cache", "mode=generation")
        with self.assertRaises(ValueError):
            check_log(log, SHA)
        self.assertEqual(
            check_log(log.replace("hits=12 misses=2", "hits=0 misses=0"), SHA)["mode"],
            "generation",
        )

    def test_dynamic_inventory(self):
        for cases in (CASES, sorted([*CASES, "lib:terraphim_kg_agents::tests::added"])):
            result = check_log(shared(cases), SHA)
            self.assertEqual(result["cases"], cases)
            self.assertEqual(result["case_digest"], fingerprint(cases))
            self.assertEqual(
                (result["tests"], result["hits"], result["misses"]), (len(cases), 12, 2)
            )

    def test_invalid_shared_evidence(self):
        log = shared()
        for bad in (
            log.replace(f"tests={len(CASES)}", "tests=17"),
            shared([]),
            shared(CASES[::-1]),
            shared([*CASES, CASES[-1]]),
            shared(["bad", *CASES]),
            log.replace(SHA, "b" * 40),
            log.replace("restores=0", "restores=2"),
            log.replace("restores=0", "restores=01"),
            log.replace("restores=0", "restores=-1"),
            log.replace("[Success]", "[Failure]", 1),
            log.replace("PASS ", "FAIL ", 1),
        ):
            with self.subTest(bad=bad), self.assertRaises(ValueError):
                check_log(bad, SHA)
