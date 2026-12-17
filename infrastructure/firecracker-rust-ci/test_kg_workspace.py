import tempfile
import unittest
from pathlib import Path

from kg_vendor import vendor
from kg_workspace import MEMBERS, checkout, evidence


class WorkspaceTests(unittest.TestCase):
    def setUp(self):
        self.transcript = (
            "".join(f"KG_SERIAL    Compiling {name} v1\n" for name in MEMBERS)
            + "KG_DONE build 0\nKG_DONE quiesce 0\nKG_DONE resume 0\n"
            + "".join(
                f"KG_SERIAL test result: ok. {n} passed; 0 failed;\n"
                for n in (11, 3, 0)
            )
            + "KG_DONE test 0\nKG_DONE stop 0\n"
        )

    def test_all_members_and_exactly_one_optional_restore(self):
        self.assertEqual(evidence(self.transcript, False)["tests"], 14)
        record = "KG_RESTORE test transport_loss\n"
        recovered = self.transcript.replace(
            "KG_DONE resume 0\n", "KG_DONE resume 0\n" + record
        )
        self.assertEqual(evidence(recovered, False)["restores"], 1)
        for bad in (
            recovered + record,
            recovered.replace("transport_loss", "test_failure"),
            self.transcript.replace("KG_DONE quiesce", "KG_SERIAL KG_DONE quiesce"),
            self.transcript.replace("test 0", "test 101"),
            self.transcript.replace("11 passed", "11 failed"),
            self.transcript + "KG_SERIAL Compiling syn v2\n",
            self.transcript.replace(MEMBERS[0], MEMBERS[1]),
            self.transcript.replace("KG_DONE stop 0", ""),
        ):
            with self.assertRaises(ValueError):
                evidence(bad, False)

    def test_offline_vcpu_profile(self):
        from kg_workspace import execute, machine_config

        self.assertEqual(machine_config(), {"vcpu_count": 4, "mem_size_mib": 4096})
        self.assertEqual(machine_config(2), {"vcpu_count": 2, "mem_size_mib": 4096})
        for value in (False, 2.0, 0, 8):
            with self.assertRaises(ValueError):
                machine_config(value)
        for warm, full in ((True, True), (True, False), (False, False)):
            with self.assertRaisesRegex(ValueError, "offline full"):
                execute(None, warm, {}, full=full, vcpus=2)

    def test_revision_is_not_an_expression_or_option(self):
        for ref in ("HEAD", "--help", "0" * 39, "x" * 40):
            with self.assertRaises(ValueError):
                checkout(ref, None)

    def test_unsupported_source_never_publishes(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / "Cargo.lock").write_text(
                '[[package]]\nname="other"\nversion="1"\nsource="git+file:///other"\n'
            )
            with self.assertRaisesRegex(ValueError, "unsupported locked source"):
                vendor(root, root / "seed")
            self.assertFalse((root / "seed").exists())
