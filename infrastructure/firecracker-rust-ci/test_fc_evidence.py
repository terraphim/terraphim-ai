import unittest

from fc_evidence import evidence


LOG = """KG_DONE build 0
KG_DONE quiesce 0
KG_DONE resume 0
KG_SERIAL running 5 tests
KG_SERIAL test tests::btrfs_round_trip_isolates_writes ... ignored, requires GNU cp and TMPDIR on Btrfs under the pilot lock
KG_SERIAL test tests::partial_clone_never_replaces_live ... ok
KG_SERIAL test tests::rejects_links_and_aliases ... ok
KG_SERIAL test tests::rejects_missing_wrong_size_and_writable_checkpoint ... ok
KG_SERIAL test tests::stale_destinations_are_never_replaced ... ok
KG_SERIAL test result: ok. 4 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out; finished in 0.01s
KG_DONE test 0
KG_DONE stop 0
"""
RESTORE = "KG_RESTORE test transport_loss\n"


class DiskEvidenceTests(unittest.TestCase):
    def test_normal_and_recovered_runs(self):
        for count in (0, 1):
            log = LOG.replace(
                "KG_SERIAL running", RESTORE * count + "KG_SERIAL running"
            )
            self.assertEqual(
                evidence(log.replace("\n", "\r\n")),
                {
                    "tests": 4,
                    "restores": count,
                    "compiled": ["disk.rs"],
                    "phases": ["build", "quiesce", "resume", "test", "stop"],
                },
            )

    def test_serial_request_echo(self):
        echo = "KG_SERIAL test " + "a" * 32 + "\n"

        def insert(prefix):
            return LOG.replace("KG_SERIAL running", prefix + "KG_SERIAL running")

        self.assertEqual(evidence(insert(echo)), evidence(LOG))
        for invalid in (echo * 2, echo.replace("aaa", "zz")):
            with self.assertRaises(ValueError):
                evidence(insert(invalid))

    def test_rejects_incomplete_or_incorrect_guest_results(self):
        for old, new in [
            ("partial_clone_never_replaces_live", "unexpected"),
            ("partial_clone_never_replaces_live", "rejects_links_and_aliases"),
            ("KG_DONE test", "KG_SERIAL test tests::unexpected ... ok\nKG_DONE test"),
            (" ... ignored,", " ... ok,"),
            (" ... ok", " ... FAILED"),
            ("4 passed; 0 failed", "5 passed; 0 failed"),
            ("KG_SERIAL test result:", "test result:"),
            ("KG_SERIAL test tests::rejects_links", "test tests::rejects_links"),
        ]:
            with self.subTest(old=old), self.assertRaises(ValueError):
                evidence(LOG.replace(old, new))

    def test_rejects_invalid_host_lifecycle(self):
        for log in [
            LOG.replace("KG_DONE build", "KG_SERIAL KG_DONE build"),
            LOG.replace("KG_DONE resume 0", "KG_DONE resume 101"),
            LOG.replace("KG_DONE quiesce 0\n", ""),
            LOG.replace("KG_DONE stop 0", "KG_DONE test 0"),
            RESTORE + LOG,
            LOG.replace("KG_SERIAL running", RESTORE * 2 + "KG_SERIAL running"),
            LOG.replace(
                "KG_SERIAL running", "KG_RESTORE test timeout\nKG_SERIAL running"
            ),
        ]:
            with self.subTest(log=log), self.assertRaises(ValueError):
                evidence(log)


if __name__ == "__main__":
    unittest.main()
