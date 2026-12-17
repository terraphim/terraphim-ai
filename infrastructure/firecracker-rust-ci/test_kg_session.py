import unittest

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
