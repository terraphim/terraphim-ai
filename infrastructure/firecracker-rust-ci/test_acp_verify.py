"""Offline checks of ACP Gitea log parsing and pinned provider identity."""

import json
import unittest

from acp_suite import inventory
import acp_verify as v
from test_acp_suite import targets, section

SHA = "b" * 40
BOOT = "7817fd79-e417-4e82-b55a-15e1d16ab3bc"


def log(rows):
    return "".join(f"2026-12-18T10:12:37.01Z {line}\n" for line in rows)


def native_rows(*, dedup=False, extra=0):
    groups = targets()
    groups[0] = section(
        groups[0].splitlines()[0], *(f"case_{i}" for i in range(117 + extra))
    )
    if dedup:
        groups.append(
            section(
                "Running tests/dedup_conflict.rs (target/debug/deps/dedup_conflict-1ea)",
                *(f"dedup_{i}" for i in range(13)),
            )
        )
    rows = [f"[Success] {name} (exit Some(0))" for name in v.NAMES]
    rows += [line for group in groups for line in group.splitlines()[1:]]
    rows += [group.splitlines()[0] for group in groups]
    return groups, rows


def shadow_rows():
    rows = [f"[Success] {cmd} (exit Some(0))" for cmd in v.COMMANDS]
    report = dict(
        sha=SHA,
        run="123",
        tests=137,
        ignored=0,
        digest=v.DIGEST,
        boot=BOOT,
        workspace_builds=0,
        dependency_builds=0,
        mode="same",
        total_s=12.35,
    )
    return rows, report


def assignment_records(native, run_id=123, job_id=456, *, push=False):
    branch = "task/acp-fc-auto" if push else "task/acp-fc-shadow"
    workflow, name, label, runner = (
        ("ci", "build", "terraphim-native", 31)
        if native
        else ("acp-shadow", "verify", "terraphim-acp-shadow", 53)
    )
    success = dict(status="completed", conclusion="success")
    run = dict(
        id=run_id,
        run_attempt=1,
        event="push" if native or push else "workflow_dispatch",
        head_sha=SHA,
        head_branch=branch,
        path=f"{workflow}.yml@refs/heads/{branch}",
        repository=dict(full_name=v.REPO),
        **success,
    )
    steps = [
        dict(
            number=i,
            name=step,
            **(dict(status="queued") if native else success),
        )
        for i, step in enumerate(v.NAMES if native else v.SHADOW_NAMES)
    ]
    job = dict(
        id=job_id,
        run_id=run_id,
        runner_id=runner,
        head_sha=SHA,
        labels=[label],
        name=name,
        steps=steps,
        **success,
    )
    return {
        f"actions/runs/{run_id}": run,
        f"actions/runs/{run_id}/jobs": dict(total_count=1, jobs=[job]),
    }


def push_pair(*, dedup=False, extra=0):
    records = assignment_records(True, 122, 455, push=True) | assignment_records(
        False, push=True
    )
    groups, rows = native_rows(dedup=dedup, extra=extra)
    records["actions/jobs/455/logs"] = log(rows)
    commands, report = shadow_rows()
    report.update(
        inventory("".join(groups), dedup=dedup), mode="source", workspace_builds=8
    )
    records["actions/jobs/456/logs"] = log(
        commands + ["ACP_RESULT " + json.dumps(report)]
    )
    return records, report


class ObserverTests(unittest.TestCase):
    def verify_pair(self, records, *, push=True):
        def get(path, *, text=False):
            self.assertEqual(text, path.endswith("/logs"))
            return records[path]

        return v.observe(get, 122, 123, SHA, 53, push=push)

    def test_source_push_baseline_dedup_and_growth(self):
        for dedup, extra in ((False, 0), (True, 0), (True, 2), (False, 1)):
            with self.subTest(dedup=dedup, extra=extra):
                records, report = push_pair(dedup=dedup, extra=extra)
                result = self.verify_pair(records)
                self.assertEqual(result["tests"], (150 if dedup else 137) + extra)
                self.assertEqual({k: result[k] for k in report}, report)
                self.assertEqual(
                    (result["native_job"], result["shadow_job"]), (455, 456)
                )

    def test_push_rejects_dispatch_and_mismatched_refs(self):
        records, _ = push_pair()
        with self.assertRaises(ValueError):
            self.verify_pair(records, push=False)
        for run_id in (122, 123):
            path = f"actions/runs/{run_id}"
            for change in (
                dict(event="workflow_dispatch"),
                dict(head_branch="task/acp-fc-shadow"),
                dict(path=records[path]["path"].replace("fc-auto", "fc-shadow")),
                dict(head_sha="c" * 40),
            ):
                with (
                    self.subTest(run=run_id, change=change),
                    self.assertRaises(ValueError),
                ):
                    self.verify_pair(records | {path: records[path] | change})

    def test_push_requires_exact_native_inventory_and_build_policy(self):
        records, report = push_pair(dedup=True)
        for change in (
            dict(tests=137),
            dict(digest=v.DIGEST),
            dict(ignored=1),
            dict(mode="same"),
            dict(workspace_builds=0),
            dict(dependency_builds=1),
        ):
            records["actions/jobs/456/logs"] = log(
                shadow_rows()[0] + ["ACP_RESULT " + json.dumps(report | change)]
            )
            with self.subTest(change=change), self.assertRaises(ValueError):
                self.verify_pair(records)
        records, _ = push_pair(dedup=True)
        records["actions/jobs/455/logs"] = records["actions/jobs/455/logs"].replace(
            "test dedup_0 ...", "test replacement ..."
        )
        with self.assertRaises(ValueError):
            self.verify_pair(records)

    def test_native_split_streams_include_doctest(self):
        groups, rows = native_rows()
        result = v.native_log(log(rows).replace("Running ", "\x1b[32mRunning\x1b[0m "))
        self.assertEqual(result, inventory("".join(groups)))
        self.assertEqual(result["tests"], 137)
        for bad in (
            rows[1:],
            rows[:-1],
            rows + rows[-1:],
            [*rows[:3], rows[2], *rows[4:]],
            [line.replace("... ok", "... FAILED") for line in rows],
        ):
            with self.assertRaises(ValueError):
                v.native_log(log(bad))

    def test_exact_shadow_record(self):
        commands, report = shadow_rows()
        line = "ACP_RESULT " + json.dumps(report)
        self.assertEqual(v.shadow_log(log(commands + [line]), 123, SHA), report)
        for rows in (
            commands,
            commands + [line, line],
            commands[1:] + [line],
            commands + [line.replace("{", '{"tests":137,', 1)],
            commands + [line, "unexpected"],
        ):
            with self.assertRaises(ValueError):
                v.shadow_log(log(rows), 123, SHA)

    def test_malformed_or_mismatched_shadow(self):
        commands, report = shadow_rows()
        for change in (
            dict(run=123),
            dict(run="124"),
            dict(sha="c" * 40),
            dict(tests=136),
            dict(ignored=False),
            dict(digest="0" * 64),
            dict(mode="changed"),
            dict(extra=True),
            dict(boot="not-a-boot"),
            dict(workspace_builds=1),
            dict(dependency_builds=1),
            dict(total_s=True),
            dict(total_s=0),
            dict(total_s=float("nan")),
            dict(total_s=float("inf")),
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                v.shadow_log(
                    log(commands + ["ACP_RESULT " + json.dumps(report | change)]),
                    123,
                    SHA,
                )

    def test_provider_assignment(self):
        for native in (False, True):
            data = assignment_records(native)
            run = data["actions/runs/123"]
            job = data["actions/runs/123/jobs"]["jobs"][0]
            steps = job["steps"]
            runner = job["runner_id"]

            def verify():
                return v.assignment(data.__getitem__, 123, SHA, runner, native=native)

            self.assertEqual(verify(), 456)
            for record, key, value in (
                (job, "runner_id", 52),
                (job, "head_sha", "a" * 40),
                (job, "labels", ["other"]),
                (run, "run_attempt", 2),
                (run, "event", "pull_request"),
                (run, "path", "ci.yml@refs/heads/main"),
                (run, "head_sha", "c" * 40),
                (steps[0], "name", "other"),
                (steps[0], "status", "failed"),
            ):
                old = record[key]
                record[key] = value
                with self.subTest(key=key), self.assertRaises(ValueError):
                    verify()
                record[key] = old

    def test_invalid_pair_before_read(self):
        for args in (
            (123, 123, SHA, 53),
            (1, 2, "main", 53),
            (1, 2, SHA, 31),
            (1, 2, SHA, 0),
        ):
            with self.assertRaises(ValueError):
                v.observe(self.fail, *args)
