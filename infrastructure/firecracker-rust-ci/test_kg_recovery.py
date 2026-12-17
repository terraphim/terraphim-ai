import unittest
from kg_recovery import check_step, summary, validate_restore


class RestorePolicyTests(unittest.TestCase):
    def test_exactly_one_verified_failure(self):
        build = dict(phase="build", exit=0)
        failure = dict(phase="inject", exit=101)
        validate_restore([build, failure], "abc", "def")
        for steps in (
            [],
            [failure],
            [build, dict(phase="inject", exit=1)],
            [dict(phase="build", exit=1), failure],
            [build, failure, failure],
            [build, failure, dict(phase="test", exit=101)],
        ):
            with self.subTest(steps=steps), self.assertRaises(ValueError):
                validate_restore(steps, "abc", "def")
        for changed in (None, "", "abc"):
            with self.assertRaises(ValueError):
                validate_restore([build, failure], "abc", changed)


class RecoveryTests(unittest.TestCase):
    def test_no_false_positive_on_clean_vmm_exit(self):
        for msg in (
            "Firecracker exiting successfully. exit_code=0",
            "test result: ok. 11 passed; 0 failed",
            "test result: ok. 11 passed; 0 failed\nKG_CLEAN phase=test rc=101",
            "Compiling serde\ntest result: ok. 11 passed; 0 failed\nKG_CLEAN phase=test rc=0",
        ):
            with self.subTest(msg=msg), self.assertRaises(ValueError):
                check_step("test", msg)

    def test_requires_specific_failure(self):
        marker = "KG_CLEAN phase=inject rc=101"
        failure = "test result: FAILED. 10 passed; 1 failed\n" + marker
        with self.assertRaises(ValueError):
            check_step("inject", failure)
        self.assertEqual(
            check_step("inject", "manifest::tests::load_fixture_toml\n" + failure)[0],
            101,
        )
        self.assertEqual(
            check_step(
                "test", "test result: ok. 11 passed; 0 failed\nKG_CLEAN phase=test rc=0"
            )[0],
            0,
        )

    def test_negative_savings_are_not_clipped(self):
        trials = [
            dict(
                mode=mode,
                initial_s=a,
                retry_s=b,
                active_s=a + b,
                elapsed_s=a + b + 3,
                capture_s=0,
                reset_s=0,
            )
            for mode, a, b in [("replay", 2, 4), ("restore", 3, 1)]
        ]
        self.assertEqual(
            summary(trials)["savings_percent"],
            dict(initial_s=-50.0, retry_s=75.0, active_s=33.3, elapsed_s=22.2),
        )
