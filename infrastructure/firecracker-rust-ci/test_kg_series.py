"""Offline tests for the verified KG series reducer."""

import json
import subprocess
import sys
import unittest
from pathlib import Path

from kg_series import summarize

A, B = "a" * 40, "b" * 40


def series():
    records = []
    for i in range(20):
        pair = i // 2 + 1
        native = i % 4 in (0, 3)
        queue = pair if native else 0
        duration = 2 * pair if native else 12
        minute = f"2026-12-17T09:{i:02d}:"
        cases = ["one", "two"] if pair <= 5 else ["three"]
        records.append(
            dict(
                run=i + 1,
                job=i + 101,
                runner=50,
                sha=A if pair <= 5 else B,
                lock="c" * 64,
                backend="native" if native else "firecracker",
                control="clean",
                conclusion="success",
                tests=len(cases),
                cases=cases,
                created_at=minute + "00Z",
                started_at=minute + f"{queue:02d}Z",
                completed_at=minute + f"{queue + duration:02d}.500Z",
                elapsed_ms=pair if native else 1000 + pair,
                pair=pair,
            )
        )
    return records


def cli(data, *args):
    return subprocess.run(
        [
            sys.executable,
            "-B",
            str(Path(__file__).with_name("kg_series.py")),
            "/dev/stdin",
            *args,
        ],
        input=data,
        capture_output=True,
        text=True,
    )


class SeriesTests(unittest.TestCase):
    def test_cli_median_and_nearest_rank_p95(self):
        result = cli(json.dumps(series()), A, B)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(
            json.loads(result.stdout),
            {
                "native": {
                    "queue_seconds": dict(median=5.5, p95=10),
                    "provider_job_seconds": dict(median=11.5, p95=20.5),
                    "end_to_end_seconds": dict(median=17, p95=30.5),
                    "elapsed_ms": dict(median=5.5, p95=10),
                },
                "firecracker": {
                    "queue_seconds": dict(median=0, p95=0),
                    "provider_job_seconds": dict(median=12.5, p95=12.5),
                    "end_to_end_seconds": dict(median=12.5, p95=12.5),
                    "elapsed_ms": dict(median=1005.5, p95=1010),
                },
            },
        )

    def test_cli_rejects_malformed_or_unapproved_input_without_output(self):
        data = json.dumps(series())
        for text, args in [
            ("[", (A, B)),
            (data, (A,)),
            (data, (B, A)),
            (data.replace('{"run":', '{"run": 0, "run":'), (A, B)),
        ]:
            result = cli(text, *args)
            self.assertNotEqual(result.returncode, 0)
            self.assertEqual(result.stdout, "")
            self.assertNotIn("Traceback", result.stderr)

    def test_requires_distinct_full_approved_revisions(self):
        for sha in (A, "short", "z" * 40):
            records = series()
            for row in records[10:]:
                row["sha"] = sha
            with self.assertRaises(ValueError):
                summarize(records, A, sha)

    def test_touching_windows_and_matching_cases_across_pairs(self):
        rows = series()
        rows[1]["created_at"] = rows[0]["completed_at"]
        self.assertEqual(
            summarize(rows, A, B)["firecracker"]["queue_seconds"]["p95"], 56.5
        )
        for row in rows[2:4]:
            row["cases"] = ["one", "three"]
        with self.assertRaises(ValueError):
            summarize(rows, A, B)

    def test_exact_shape(self):
        rows = series()
        for bad in (None, {}, [], rows[:-1], rows + rows, [None] + rows[1:]):
            with self.assertRaises(ValueError):
                summarize(bad, A, B)
        for key in rows[0]:
            records = series()
            del records[0][key]
            with self.assertRaises(ValueError):
                summarize(records, A, B)

    def test_invalid_observations(self):
        for changes in (
            dict(extra=True),
            dict(run=2),
            dict(job=102),
            dict(job=0),
            dict(run=True),
            dict(runner=49),
            dict(runner=50.0),
            dict(pair=True),
            dict(pair=2),
            dict(sha=B),
            dict(lock="d" * 64),
            dict(backend="firecracker"),
            dict(control="compile"),
            dict(conclusion="failure"),
            dict(tests=1),
            dict(tests=2.0),
            dict(cases=["one", "z"]),
            dict(created_at="2026-12-17T09:00:02Z"),
            dict(completed_at="2026-12-17T09:00:00Z"),
            dict(completed_at="2026-12-17T09:01:00.001Z"),
            dict(started_at=None),
            dict(started_at="2026-12-17T09:00:01+00:00"),
            dict(elapsed_ms=4501),
            dict(elapsed_ms=0),
            dict(elapsed_ms=-1),
            dict(elapsed_ms=True),
            dict(elapsed_ms=1.5),
        ):
            with self.subTest(changes=changes), self.assertRaises(ValueError):
                rows = series()
                rows[0].update(changes)
                summarize(rows, A, B)

    def test_invalid_even_pair_order_or_revision_boundary(self):
        for index, field, value in [(2, "backend", "native"), (8, "sha", B)]:
            rows = series()
            rows[index][field] = value
            rows[index + 1][field] = "firecracker" if field == "backend" else value
            with self.assertRaises(ValueError):
                summarize(rows, A, B)

    def test_consistently_malformed_cases_or_lock(self):
        for cases in ([], ["two", "one"], ["one", "one"], [None], [""], "one"):
            rows = series()
            for row in rows:
                row.update(tests=len(cases), cases=cases)
            with self.assertRaises(ValueError):
                summarize(rows, A, B)
        rows = series()
        for row in rows:
            row["lock"] = "invalid"
        with self.assertRaises(ValueError):
            summarize(rows, A, B)
