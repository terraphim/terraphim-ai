"""Regression checks using selected public fields and log excerpts from 19040."""

import json
from pathlib import Path
import unittest

from kg_shadow import compare


def sample():
    return json.loads(Path(__file__).with_name("kg_shadow_19040.json").read_bytes())


class ShadowTests(unittest.TestCase):
    def test_historical_never_counts_as_cutover(self):
        result = compare(19040, **sample())
        self.assertIs(result["cutover_credit"], False)
        self.assertEqual(sum(result["native_counts"]), 14)

    def test_stale_green_and_duplicate_assignment(self):
        data = sample()
        data["statuses"].insert(0, dict(data["statuses"][0], target_url="/other"))
        with self.assertRaises(ValueError):
            compare(19040, **data)
        data = sample()
        data["jobs"]["jobs"] *= 2
        with self.assertRaises(ValueError):
            compare(19040, **data)

    def test_missing_or_failed_commands_and_tests(self):
        data = sample()
        for old, new in [
            ("Some(0)", "Some(1)"),
            ("Success", "Failure"),
            ("11 passed", "10 passed"),
            ("test result:", "missing:"),
        ]:
            with self.subTest(old=old), self.assertRaises(ValueError):
                compare(19040, **{**data, "log": data["log"].replace(old, new, 1)})

    def test_ineligible_guest(self):
        for key, value in dict(
            sha="0" * 40,
            tests=13,
            restores=False,
            root_hit=False,
            deps_hit=False,
            compiled=[],
            phases=[],
            cleanup=False,
        ).items():
            data = sample()
            data["guest"][key] = value
            with self.subTest(key=key), self.assertRaises(ValueError):
                compare(19040, **data)
