import unittest
from dataclasses import replace

from acp_capacity import check, source_check
from checkpoint_preflight import Usage, GiB, admit


class Capacity(unittest.TestCase):
    def test_replay_floor_does_not_change_general_budget(self):
        boundary = Usage(132 * GiB, 8 * GiB, 16 * GiB, 13 * GiB, 0)
        check(boundary, boundary)
        with self.assertRaises(ValueError):
            source_check(boundary, boundary)
        source_check(boundary, replace(boundary, free=136 * GiB))
        with self.assertRaises(ValueError):
            admit(boundary, 8 * GiB)
        for change in (
            dict(free=132 * GiB - 1),
            dict(unallocated=8 * GiB - 1),
            dict(metadata_used=13 * GiB + 1),
            dict(reserve_used=1),
        ):
            with self.subTest(change=change), self.assertRaises(ValueError):
                check(boundary, replace(boundary, **change))

    def test_growth_is_cumulative(self):
        baseline = Usage(150 * GiB, 12 * GiB, 16 * GiB, 10 * GiB, 0)
        for change in (
            dict(free=146 * GiB - 1),
            dict(metadata_used=10 * GiB + (256 << 20)),
        ):
            with self.assertRaises(ValueError):
                check(baseline, replace(baseline, **change))
