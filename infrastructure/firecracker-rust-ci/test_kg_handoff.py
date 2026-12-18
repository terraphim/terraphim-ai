"""Exercise listener crash boundaries with real private receipts and markers."""

import json
import os
from pathlib import Path
import tempfile
import unittest

import kg_handoff as handoff


class HandoffTests(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.state = Path(tmp.name).resolve()
        self.job = ("57601", "a" * 40, 81001)
        self.receipt = self.state / self.job[0]
        self.record = dict(run=self.job[0], sha=self.job[1], task=self.job[2])
        self.receipt.write_text(json.dumps(self.record))
        self.receipt.chmod(0o600)

    def test_reopen_each_boundary_and_keep_original_receipt(self):
        self.assertIsNone(handoff.pending(self.state))
        handoff.start(self.state, *self.job)
        self.assertEqual(handoff.pending(self.state), self.job)
        self.assertEqual(handoff.pending(self.state), self.job)
        with self.assertRaises(ValueError):
            handoff.finish(self.state, *self.job)
        with self.assertRaises(ValueError):
            handoff.start(self.state, *self.job)
        handoff.claim_delivery(self.state, *self.job)
        for call in (handoff.pending, handoff.start, handoff.claim_delivery):
            args = () if call is handoff.pending else self.job
            with self.subTest(call=call), self.assertRaises(ValueError):
                call(self.state, *args)
        handoff.finish(self.state, *self.job)
        self.assertIsNone(handoff.pending(self.state))
        self.assertEqual(list(self.state.iterdir()), [self.receipt])
        self.assertEqual(json.loads(self.receipt.read_text()), self.record)

    def test_matching_identity_required_at_both_transitions(self):
        handoff.start(self.state, *self.job)
        for call in (handoff.claim_delivery, handoff.finish):
            for index, value in enumerate(("57602", "b" * 40, 81002)):
                other = list(self.job)
                other[index] = value
                with (
                    self.subTest(call=call, index=index),
                    self.assertRaises(ValueError),
                ):
                    call(self.state, *other)
            call(self.state, *self.job)

    def test_invalid_identifiers_never_create_marker(self):
        for index, value in (
            (0, "../1"),
            (0, "01"),
            (0, 1),
            (1, "F" * 40),
            (1, "main"),
            (2, True),
            (2, 0),
            (2, "81001"),
        ):
            job = list(self.job)
            job[index] = value
            with self.subTest(value=value), self.assertRaises(ValueError):
                handoff.start(self.state, *job)
            self.assertIsNone(handoff.pending(self.state))

    def test_receipt_required_and_rechecked(self):
        self.receipt.unlink()
        with self.assertRaises((FileNotFoundError, ValueError)):
            handoff.start(self.state, *self.job)
        self.receipt.write_text(json.dumps(self.record))
        self.receipt.chmod(0o600)
        handoff.start(self.state, *self.job)
        for change in (dict(task=42), dict(sha="b" * 40), dict(extra=1)):
            self.receipt.write_text(json.dumps(self.record | change))
            with self.assertRaises(ValueError):
                handoff.pending(self.state)
            with self.assertRaises(ValueError):
                handoff.claim_delivery(self.state, *self.job)
        self.receipt.unlink()
        with self.assertRaises((FileNotFoundError, ValueError)):
            handoff.pending(self.state)

    def test_unsafe_or_partial_marker_never_looks_idle(self):
        handoff.start(self.state, *self.job)
        (marker,) = set(self.state.iterdir()) - {self.receipt}
        self.assertEqual(marker.stat().st_mode & 0o777, 0o600)
        marker.chmod(0o644)
        with self.assertRaises(ValueError):
            handoff.pending(self.state)
        marker.chmod(0o600)
        marker.write_text("{")
        with self.assertRaises(ValueError):
            handoff.pending(self.state)
        marker.unlink()
        marker.symlink_to(self.state / "missing")
        with self.assertRaises(ValueError):
            handoff.pending(self.state)

    def test_nonprivate_receipt_rejected(self):
        self.receipt.chmod(0o644)
        with self.assertRaises(ValueError):
            handoff.start(self.state, *self.job)
        self.receipt.chmod(0o600)
        os.link(self.receipt, self.state / "linked")
        with self.assertRaises(ValueError):
            handoff.start(self.state, *self.job)
