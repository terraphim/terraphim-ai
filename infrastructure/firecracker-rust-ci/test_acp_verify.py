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


def native_rows():
    groups = targets()
    groups[0] = section(groups[0].splitlines()[0], *(f"case_{i}" for i in range(117)))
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


class ObserverTests(unittest.TestCase):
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
            workflow, name, label, runner = (
                ("ci", "build", "terraphim-native", 31)
                if native
                else ("acp-shadow", "verify", "terraphim-acp-shadow", 53)
            )
            success = dict(status="completed", conclusion="success")
            run = dict(
                id=123,
                run_attempt=1,
                event="push" if native else "workflow_dispatch",
                head_sha=SHA,
                head_branch="task/acp-fc-shadow",
                path=f"{workflow}.yml@refs/heads/task/acp-fc-shadow",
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
                id=456,
                run_id=123,
                runner_id=runner,
                head_sha=SHA,
                labels=[label],
                name=name,
                steps=steps,
                **success,
            )
            data = {
                "actions/runs/123": run,
                "actions/runs/123/jobs": dict(total_count=1, jobs=[job]),
            }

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
