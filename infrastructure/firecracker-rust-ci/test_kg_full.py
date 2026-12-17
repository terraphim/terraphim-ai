import base64
import json
import unittest
from kg_full import PINS, admit_push, NATIVE
from pathlib import Path
import tempfile
from kg_full import COMMANDS, SHA, LABEL, admit_dispatch, failure, guest_steps, prepare
from kg_shadow import REPO
from kg_workspace import evidence, MEMBERS
from test_kg_suite import LOG


class FullTests(unittest.TestCase):
    def test_full_root_and_suite_required(self):
        log = (
            "KG_SERIAL rustdoc 1.100.1\nKG_SERIAL ripgrep 16.0.0\n"
            + "".join(f"KG_SERIAL KG_CHECK_OK {i}\n" for i in range(4))
            + "".join(f"KG_SERIAL Compiling {name} v1\n" for name in MEMBERS)
        )
        log += (
            "KG_DONE build 0\nKG_DONE quiesce 0\nKG_DONE resume 0\n"
            + "".join("KG_SERIAL " + line + "\n" for line in LOG.splitlines())
            + "KG_DONE test 0\nKG_DONE stop 0\n"
        )
        self.assertEqual(evidence(log, False, full=True)["tests"], 4)
        for changed in [
            log.replace("rustdoc", "other"),
            log.replace("ripgrep", "other"),
            log.replace("KG_CHECK_OK 1", "KG_CHECK_OK 2"),
            log.replace("test 0", "test 101"),
            log.replace("parses_and_lints_minimal_schema", "other"),
        ]:
            with self.assertRaises(ValueError):
                evidence(changed, False, full=True)

    def test_only_second_push(self):
        ref, sha = PINS["b"]
        plan = {
            "jobs": {
                "build": {
                    "runs-on": NATIVE,
                    "steps": [{"run": cmd} for cmd in COMMANDS],
                }
            }
        }
        ctx = dict(
            repository=REPO,
            ref=ref,
            sha=sha,
            event_name="push",
            workflow="native-ci.yml",
            job="build",
            run_id="57583",
            run_attempt="1",
        )
        task = dict(
            context=ctx,
            workflowPayload=base64.b64encode(json.dumps(plan).encode()).decode(),
        )
        self.assertEqual(admit_push(task, "57583"), sha)
        with self.assertRaises(ValueError):
            admit_push(task, "57561")
        ctx["sha"] = SHA
        with self.assertRaises(ValueError):
            admit_push(task, "57583")

    def test_only_pinned_plan(self):
        plan = {
            "jobs": {
                "validate": {
                    "runs-on": LABEL,
                    "steps": [{"run": cmd} for cmd in COMMANDS],
                }
            }
        }
        ctx = dict(
            repository=REPO,
            ref="refs/heads/task/kg-full-ci",
            sha=SHA,
            event_name="workflow_dispatch",
            workflow="kg-full-suite.yml",
            job="validate",
            run_id="123",
            run_attempt="1",
            event={"inputs": {"backend": "native", "control": "clean"}},
        )

        def check(pin="a"):
            return admit_dispatch(
                dict(
                    context=ctx,
                    workflowPayload=base64.b64encode(
                        json.dumps(plan).encode()
                    ).decode(),
                ),
                "123",
                "native",
                "clean",
                pin=pin,
            )

        self.assertEqual(check(), SHA)
        with self.assertRaises(ValueError):
            check("b")
        ctx["sha"] = PINS["b"][1]
        self.assertEqual(check("b"), PINS["b"][1])
        with self.assertRaises(ValueError):
            check()
        ctx["sha"] = SHA
        for key in ctx:
            v = ctx[key]
            ctx[key] = {} if key == "event" else "bad"
            with self.assertRaises((KeyError, ValueError)):
                check()
            ctx[key] = v
        plan["jobs"]["validate"]["steps"][-1]["run"] = (
            "cargo test --workspace --lib --no-fail-fast"
        )
        with self.assertRaises(ValueError):
            check()

    def test_red_alone_is_not_proof(self):
        for reason in ("compile", "assertion"):
            for code in [1, 101]:
                with self.assertRaises(ValueError):
                    failure(reason, code, "unrelated failure")

    def test_guest_only_credits_completed_steps(self):
        for count, expected in ((2, [1, 1, 2]), (3, [1, 1, 1, 2]), (4, [1, 1, 1, 1])):
            rows = ["header"]
            steps = []
            guest_steps(rows, steps, count)
            self.assertEqual([s["result"] for s in steps], expected)
            self.assertEqual([s["logIndex"] for s in steps], list(range(1, len(rows))))

    def test_control_only_changes_the_intended_source(self):
        with tempfile.TemporaryDirectory() as temp:
            root = Path(temp)
            file = root / "crates/terraphim_kg_linter/tests/basic.rs"
            file.parent.mkdir(parents=True)
            file.write_text("assert!(report.scanned_files >= 1);")
            prepare("clean", root)
            self.assertNotIn("999", file.read_text())
            prepare("assertion", root)
            self.assertIn("999", file.read_text())
            with self.assertRaises(ValueError):
                prepare("assertion", root)
            with self.assertRaises(ValueError):
                prepare("invalid", root)

    def test_guest_commands_agree_with_admission(self):
        script = (
            Path(__file__)
            .with_name("kg-full.sh")
            .read_text()
            .split("        build)")[1]
        )
        self.assertEqual(
            [
                line.strip()
                for line in script.splitlines()
                if line.strip().startswith("cargo ")
            ],
            COMMANDS,
        )
        self.assertIn("rustdoc --version", script)
        self.assertIn("rg --version", script)
