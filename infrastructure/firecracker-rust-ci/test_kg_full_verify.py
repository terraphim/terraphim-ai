"""Offline provider records for the full KG suite observer."""

import unittest

from kg_full import COMMANDS, LOCK, PINS, REF, SHA
from kg_full_verify import observe
from kg_shadow import REPO

STAMP = "2026-12-17T17:09:42.1234567Z "
CASES = [
    "doc:terraphim_codebase_eval::crates/terraphim_codebase_eval/src/lib.rs - (line 9) - compile",
    "integration:tests/basic.rs::parses_and_lints_minimal_schema",
    "lib:terraphim_codebase_eval::manifest::tests::load_fixture_toml",
]


class Records:
    def __init__(self, run=57562, backend="native", control="clean"):
        self.args = run, backend, control
        push = run in (57561, 57583)
        job_id = {57561: 104048, 57583: 104071}.get(run, 104050)
        outcome = "success" if control == "clean" else "failure"
        workflow = "native-ci.yml" if push else "kg-full-suite.yml"
        self.run = dict(
            id=run,
            repository=dict(full_name=REPO),
            run_attempt=1,
            event="push" if push else "workflow_dispatch",
            head_sha=SHA,
            head_branch="task/kg-full-ci",
            path=f"{workflow}@{REF}",
            status="completed",
            conclusion=outcome,
        )
        self.job = dict(
            id=job_id,
            run_id=run,
            head_sha=SHA,
            runner_id=50,
            labels=["terraphim-native" if push else "terraphim-kg-suite"],
            name="build" if push else "validate",
            status="completed",
            conclusion=outcome,
            steps=[],
        )
        self.jobs = dict(total_count=1, jobs=[self.job])
        for i, command in enumerate(COMMANDS):
            self.job["steps"].append(
                dict(
                    number=i,
                    name="Run " + command,
                    status="completed",
                    conclusion="success",
                )
            )
        self.rows = [f"KG full {run} {backend} {control} sha={SHA} lock={LOCK}"]
        passed = {"compile": 2, "assertion": 3, "clean": 4}[control]
        self.rows.extend(f"[Success] {cmd} (exit Some(0))" for cmd in COMMANDS[:passed])
        if control == "clean":
            if backend == "native":
                self.rows.extend(
                    [
                        "test result: ok. 3 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
                        "Native offline; members=3; dependency builds=0; seconds=3.243",
                    ]
                )
            else:
                self.rows.append(
                    f"Guest root={'a' * 64} deps={'b' * 64} rustdoc verified; restores=0"
                )
            self.rows.append(
                "Compiled: terraphim_codebase_eval, terraphim_kg_agents, terraphim_kg_linter"
            )
            self.rows.extend("PASS " + case for case in CASES)
            self.rows.append("Full suite: 3 passed; cleanup=true")
        else:
            if control == "compile":
                self.job["steps"][-1].update(status="queued", conclusion="")
                self.job["steps"][2]["conclusion"] = "failure"
                reason = "compile_error: KG disposable compile control"
            else:
                self.job["steps"][3]["conclusion"] = "failure"
                reason = "assertion: parses_and_lints_minimal_schema"
            self.rows.append(f"[Failure] {COMMANDS[passed]} (exit 101)")
            self.rows.append(f"Verified negative control: {reason}; exit=101")
        self.statuses = [
            dict(
                context="native-ci / build (push)",
                status="success",
                target_url=f"/{REPO}/actions/runs/{run}/jobs/{job_id}",
            )
        ]

    def get(self, path, *, text=False):
        prefix = f"actions/runs/{self.args[0]}"
        if path == f"actions/jobs/{self.job['id']}/logs" and text:
            return "".join(STAMP + row + "\n" for row in self.rows)
        if path == f"commits/{self.run['head_sha']}/statuses" and self.args[0] in (
            57561,
            57583,
        ):
            return self.statuses
        return {prefix: self.run, prefix + "/jobs": self.jobs}[path]

    def verify(self, *, pin="a"):
        return observe(self.get, *self.args, pin=pin)


def timed(backend="native", pin="a", run=57580):
    records = Records(run, backend)
    sha = PINS[pin][1]
    records.run.update(head_sha=sha, created_at="2026-12-17T17:09:25Z")
    records.job.update(
        head_sha=sha,
        started_at="2026-12-17T17:09:30Z",
        completed_at="2026-12-17T17:09:43Z",
    )
    records.rows[0] = records.rows[0].replace(SHA, sha)
    if backend == "firecracker":
        records.rows[5] = (
            "Guest root=ceee64830b3206ae2c239c4cc9c1cc69fb060d3272015dcb0bb65dc312cb7ee9 "
            "deps=7e0920d63f051c3ae998d139d3e839a6842135cf9dfd4670805f2bdcc0bdc6d6 "
            "rustdoc verified; restores=0"
        )
    records.rows.insert(-1, "Workload elapsed_ms=12345")
    return records


class FullVerifyTests(unittest.TestCase):
    def test_b_push_requires_native_clean_timing_and_current_status(self):
        records = timed(pin="b", run=57583)
        result = records.verify(pin="b")
        self.assertEqual((result["job"], result["elapsed_ms"]), (104071, 12345))
        with self.assertRaises(ValueError):
            timed(pin="a", run=57583).verify()
        with self.assertRaises(ValueError):
            timed("firecracker", "b", 57583).verify(pin="b")
        for field, value in [
            ("status", "pending"),
            ("target_url", "/stale"),
            ("context", "other"),
        ]:
            records = timed(pin="b", run=57583)
            records.statuses[0][field] = value
            with self.assertRaises(ValueError):
                records.verify(pin="b")
        records = timed(pin="b", run=57583)
        records.rows.pop(-2)
        with self.assertRaises(ValueError):
            records.verify(pin="b")

    def test_push_job_must_match_even_if_status_points_to_wrong_job(self):
        for records, pin in [(Records(57561), "a"), (timed(pin="b", run=57583), "b")]:
            records.job["id"] = 104050
            records.statuses[0]["target_url"] = (
                f"/{REPO}/actions/runs/{records.run['id']}/jobs/104050"
            )
            with self.assertRaises(ValueError):
                records.verify(pin=pin)

    def test_timed_clean_dispatch_binds_both_backends_to_operator_pin(self):
        for pin in ("a", "b"):
            for backend in ("native", "firecracker"):
                records = timed(backend, pin)
                result = records.verify(pin=pin)
                self.assertEqual(result["sha"], PINS[pin][1])
                self.assertEqual(result["elapsed_ms"], 12345)
                self.assertEqual(result["created_at"], records.run["created_at"])
                for field in ("started_at", "completed_at"):
                    self.assertEqual(result[field], records.job[field])
                self.assertEqual(result["cases"], CASES)
                with self.assertRaises(ValueError):
                    records.verify(pin="b" if pin == "a" else "a")

    def test_wrong_pin_or_mixed_evidence(self):
        for pin in ("b", "unknown"):
            with self.assertRaises(ValueError):
                Records(57561).verify(pin=pin)
        records = timed(pin="b")
        records.job["head_sha"] = SHA
        with self.assertRaises(ValueError):
            records.verify(pin="b")
        records = timed(pin="b")
        records.rows[0] = records.rows[0].replace(PINS["b"][1], SHA)
        with self.assertRaises(ValueError):
            records.verify(pin="b")

    def test_timed_guest_rejects_either_layer_changing(self):
        for field in ("root", "deps"):
            records = timed("firecracker")
            before, after = records.rows[5].split(f"{field}=")
            records.rows[5] = before + f"{field}=0" + after[1:]
            with self.assertRaises(ValueError):
                records.verify()

    def test_elapsed_must_be_positive_unique_and_fit_job(self):
        for value in ("0", "-1", "01", "1.5", "15001"):
            records = timed()
            records.rows[-2] = f"Workload elapsed_ms={value}"
            with self.subTest(value=value), self.assertRaises(ValueError):
                records.verify()
        records = timed()
        records.rows[-2] = "Workload elapsed_ms=15000"
        self.assertEqual(records.verify()["elapsed_ms"], 15000)
        records.rows.insert(-1, records.rows[-2])
        with self.assertRaises(ValueError):
            records.verify()
        records = timed()
        records.rows.insert(-3, records.rows.pop(-2))
        with self.assertRaises(ValueError):
            records.verify()

    def test_timing_needs_valid_provider_window_and_every_log_timestamp(self):
        for key, value in [
            ("created_at", "2026-12-17T17:09:31Z"),
            ("started_at", "2026-12-17T17:09:44Z"),
            ("completed_at", "2026-12-17T17:09:43"),
            ("completed_at", "2026-12-17T17:09:41Z"),
        ]:
            records = timed()
            (records.run if key == "created_at" else records.job)[key] = value
            with self.subTest(key=key, value=value), self.assertRaises(ValueError):
                records.verify()
        for stamp in ("2026-12-17T17:09:29Z ", "2026-12-17T17:09:44Z "):
            records = timed()

            def get(path, *, text=False):
                data = records.get(path, text=text)
                return (
                    data.replace(STAMP + "Compiled:", stamp + "Compiled:")
                    if text
                    else data
                )

            with self.assertRaises(ValueError):
                observe(get, *records.args)

    def test_log_precision_matches_the_provider_job_boundary(self):
        records = timed()
        records.job["completed_at"] = "2026-12-17T17:09:42Z"
        self.assertEqual(records.verify()["elapsed_ms"], 12345)
        records.job["completed_at"] = "2026-12-17T17:09:42.100Z"
        with self.assertRaises(ValueError):
            records.verify()

    def test_clean_both_backends_and_push(self):
        for run, backend in [
            (57561, "native"),
            (57562, "native"),
            (57563, "firecracker"),
        ]:
            records = Records(run, backend)
            result = records.verify()
            self.assertEqual(
                (result["run"], result["job"], result["runner"]),
                (run, 104048 if run == 57561 else 104050, 50),
            )
            self.assertEqual(result["cases"], CASES)
            self.assertEqual(result["tests"], 3)
            self.assertNotIn("elapsed_ms", result)
            self.assertNotIn("[Success]", str(result))

    def test_push_must_be_native_clean_and_status_current(self):
        for backend, control in [("firecracker", "clean"), ("native", "compile")]:
            with self.assertRaises(ValueError):
                Records(57561, backend, control).verify()
        for key, value in [
            ("status", "pending"),
            ("target_url", "/stale"),
            ("context", "other"),
        ]:
            records = Records(57561)
            records.statuses.insert(0, {**records.statuses[0], key: value})
            if key == "context":
                records.statuses.pop()
            with self.assertRaises(ValueError):
                records.verify()

    def test_reject_assignment_drift(self):
        for part, fields in [
            (
                "run",
                dict(
                    id=1,
                    run_attempt=2,
                    head_sha="0" * 40,
                    head_branch="main",
                    event="push",
                    path="other",
                    repository={"full_name": "other"},
                    status="queued",
                    conclusion="failure",
                ),
            ),
            (
                "job",
                dict(
                    id=True,
                    run_id=2,
                    runner_id=49,
                    labels=["terraphim-native"],
                    name="build",
                    head_sha="0" * 40,
                    status="queued",
                    conclusion="failure",
                ),
            ),
            ("jobs", dict(total_count=2)),
        ]:
            for field, value in fields.items():
                records = Records()
                getattr(records, part)[field] = value
                with (
                    self.subTest(part=part, field=field),
                    self.assertRaises(ValueError),
                ):
                    records.verify()
        records = Records()
        records.jobs["jobs"] *= 2
        with self.assertRaises(ValueError):
            records.verify()

    def test_command_order_execution_and_result(self):
        for field, value in [
            ("number", 3),
            ("name", "Run other"),
            ("conclusion", "failure"),
            ("status", "queued"),
        ]:
            records = Records()
            records.job["steps"][1][field] = value
            with self.assertRaises(ValueError):
                records.verify()
        records = Records(control="compile")
        records.job["steps"][-1].update(status="completed", conclusion="success")
        with self.assertRaises(ValueError):
            records.verify()

    def test_requires_command_exits_backend_and_compiled_members(self):
        for backend in ("native", "firecracker"):
            for index in (1, 2, 3, 4, -6, -5):
                records = Records(backend=backend)
                del records.rows[index]
                with (
                    self.subTest(backend=backend, index=index),
                    self.assertRaises(ValueError),
                ):
                    records.verify()

    def test_extra_integration_case(self):
        records = Records(backend="firecracker")
        extra = "integration:tests/second.rs::another_case"
        records.rows.insert(-2, "PASS " + extra)
        records.rows[-1] = "Full suite: 4 passed; cleanup=true"
        self.assertEqual(records.verify()["cases"], sorted(CASES + [extra]))

    def test_header_and_complete_sorted_distinct_cases_required(self):
        header, *details, doc, integration, unit, summary = Records().rows
        for rows in [
            [header.replace(LOCK, "wrong"), doc, integration, unit, summary],
            [header, header, doc, integration, unit, summary],
            [header, integration, doc, unit, summary],
            [header, doc, integration, integration, summary],
            [header, doc.replace("compile", "other"), integration, unit, summary],
            [
                header,
                doc,
                integration.replace("minimal_schema", "other"),
                unit,
                summary,
            ],
            [header, doc, integration, "PASS secret text", summary],
            [header, doc, integration, unit, summary.replace("3", "4")],
            [header, doc, integration, unit, summary.replace("true", "false")],
            [header, "[Failure] cargo build", doc, integration, unit, summary],
        ]:
            records = Records()
            records.rows = rows[:1] + details + rows[1:]
            with self.subTest(rows=rows), self.assertRaises(ValueError):
                records.verify()

    def test_negative_needs_specific_proof_and_no_green(self):
        for backend in ("native", "firecracker"):
            for control in ("compile", "assertion"):
                records = Records(57564, backend, control)
                self.assertEqual(records.verify()["cases"], [])
                header, *exits, reason = records.rows
                self.assertEqual(records.verify()["conclusion"], "failure")
                for rows in [
                    [
                        header,
                        "[Success] cargo build --workspace (exit Some(0))",
                        reason,
                    ],
                    [header],
                    [header, reason.replace("101", "1")],
                    [header, reason, reason],
                    [header, "PASS " + CASES[0], reason],
                    [header, "Full suite: 3 passed; cleanup=true", reason],
                ]:
                    records.rows = rows[:1] + exits + rows[1:]
                    with self.assertRaises(ValueError):
                        records.verify()
