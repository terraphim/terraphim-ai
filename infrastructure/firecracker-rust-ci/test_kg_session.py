import tempfile
import unittest
from pathlib import Path

from kg_barrier import capture_paused

from kg_session import check_state, plan, summary


class SessionTests(unittest.TestCase):
    def test_state_must_prove_same_shell(self):
        boot = "f9c299bb-a36a-4198-915b-0698d93e9396"
        first = f"KG_STATE phase=build boot={boot} previous=none\r\n"
        second = f"KG_STATE phase=test boot={boot} previous=build\r\n"
        self.assertEqual(check_state(first, "build", None), boot)
        self.assertEqual(check_state(second, "test", boot), boot)
        for bad in [
            "",
            second + second,
            second.replace("=build", "=none"),
            first,
            second.replace("f9c2", "0001"),
            "echo " + second,
        ]:
            with self.assertRaises(ValueError):
                check_state(bad, "test", boot)
        with self.assertRaises(ValueError):
            check_state(second, "test", None)

    def test_mount_barrier_state_is_ordered(self):
        boot = "f9c299bb-a36a-4198-915b-0698d93e9396"
        for phase, previous in [
            ("quiesce", "build"),
            ("resume", "quiesce"),
            ("inject", "resume"),
        ]:
            line = f"KG_STATE phase={phase} boot={boot} previous={previous}"
            self.assertEqual(check_state(line, phase, boot, previous), boot)
            with self.assertRaises(ValueError):
                check_state(line, phase, boot, "none")

    def test_reject_unsafe_or_stale_checkpoint_before_cloning(self):
        with tempfile.TemporaryDirectory() as tmp:
            live = Path(tmp) / "live"
            saved = Path(tmp) / "checkpoint"
            live.write_bytes(b"original")
            live.chmod(0o644)
            with self.assertRaisesRegex(ValueError, "unsafe live disk"):
                capture_paused(live, saved, "unused")
            self.assertFalse(saved.exists())
            live.chmod(0o600)
            saved.write_bytes(b"existing")
            with self.assertRaisesRegex(ValueError, "stale destination"):
                capture_paused(live, saved, "unused")
            self.assertEqual(saved.read_bytes(), b"existing")
            self.assertEqual(live.read_bytes(), b"original")

    def test_failure_is_not_a_timing_sample(self):
        trials = plan()
        self.assertEqual(
            [t["mode"] for t in trials],
            [
                "fresh",
                "persistent",
                "persistent",
                "fresh",
                "fresh",
                "persistent",
                "failure",
            ],
        )
        for row in trials:
            row.update(
                build_s=1,
                test_s=2,
                task_s={"fresh": 4, "persistent": 5, "failure": 300}[row["mode"]],
            )
        self.assertEqual(summary(trials)["savings_percent"]["task_s"], -25.0)
