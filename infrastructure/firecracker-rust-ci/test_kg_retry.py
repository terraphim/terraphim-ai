"""Admission boundaries from the real R12 retry and empty mbx store."""

import unittest

from kg_mbx_trial import counts, deltas
from kg_ram_trial import RAM, SIZES, binary_budget
from kg_workspace import LIMIT, evidence


class RetryTests(unittest.TestCase):
    def test_divergence_allowance(self):
        root = 942850048
        remaining = LIMIT - ((RAM + sum(SIZES.values()) + 256) << 20) - root
        self.assertEqual(binary_budget(root, remaining), LIMIT)
        for unsafe in (0, -1, remaining + 1):
            with self.assertRaises(ValueError):
                binary_budget(root, unsafe)

    def test_empty_store_only_before_build(self):
        data = dict(
            store="/mbx-home/.cache/mbx/actions",
            cache=dict(managed_targets=0, objects=0, bytes=0),
            savings=dict(builds=0, cached_compilations=0, since_unix_secs=None),
        )
        stats = dict(available=True, data=data)
        initial = counts(stats, initial=True)
        self.assertEqual(sum(initial.values()), 0)
        with self.assertRaises(ValueError):
            counts(stats)
        data["cache"]["objects"] = 1
        with self.assertRaises(ValueError):
            counts(stats, initial=True)
        with self.assertRaises(ValueError):
            deltas({"hits": 14}, {"hits": 0})

    def test_replay_refuses_member_or_dependency_build(self):
        phases = "".join(
            "KG_DONE " + p + " 0\n"
            for p in ("build", "quiesce", "resume", "test", "stop")
        )
        for line in ("Compiling terraphim_kg_linter", "Checking syn"):
            with self.assertRaisesRegex(ValueError, "unexpected recompilation"):
                evidence(
                    phases + "KG_SERIAL " + line, False, full=True, precompiled=True
                )
