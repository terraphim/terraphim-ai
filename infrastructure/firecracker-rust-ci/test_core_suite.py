"""Replay real R24 provider rows in serial order. This is not a guest run."""

import os
import re
import unittest
from pathlib import Path

from core_suite import compare


def serial_replay(native):
    lines = [s.split("Z ", 1)[1].strip() for s in native.splitlines()]
    starts = [i for i, s in enumerate(lines) if s.startswith("[Success] cargo test ")]
    output = []
    # The sizes here are from the private R24 witness, independent of the
    # parser's first-ID rule. Reorder its real rows; don't generate cases.
    sizes = {
        "autocomplete_bench": 57,
        "compiled_matcher_bench": 9,
        "perf_scenarios": 60,
        "throughput": 25,
    }
    for phase, start, stop in zip(
        ("workspace", "automata"), starts, [starts[1], len(lines)], strict=True
    ):
        output.append(f"CORE_PHASE {phase} 10.23 3.10")
        part = lines[start + 1 : stop]
        data = iter(
            x
            for x in part
            if x.startswith(("running ", "test ", "Testing ")) or x == "Success"
        )
        for header in (x for x in part if x.startswith("Running ")):
            output.append(header)
            if header.startswith("Running benches/"):
                n = sizes[header.split("/")[1].split(".")[0]]
                output.extend(next(data) for _ in range(2 * n))
            else:
                for line in data:
                    output.append(line)
                    if line.startswith("test result:"):
                        break
        assert next(data, None) is None
    return "\n".join(output + ["CORE_PHASE done 21.32 10.50"])


@unittest.skipUnless(
    os.environ.get("CORE_NATIVE_LOG"),
    "set CORE_NATIVE_LOG to the private R24 native transcript",
)
class CoreSuite(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.native = Path(os.environ["CORE_NATIVE_LOG"]).read_text()
        cls.serial = serial_replay(cls.native)

    def test_reference(self):
        report = compare(self.native, self.serial)
        self.assertEqual(
            (report["tests"], report["ignored"], report["benches"]), (848, 2, 217)
        )
        self.assertEqual(report["bench_counts"], {"workspace": 151, "automata": 66})
        self.assertRegex(report["digest"], r"^[0-9a-f]{64}$")
        self.assertEqual(
            report, compare(self.native, self.serial.replace("\n", "\r\n"))
        )

    def test_native_status(self):
        for change in (
            self.native.replace("exit Some(0)", "exit Some(1)", 1),
            self.native.replace("[Success] cargo build", "[Skipped] cargo build"),
            self.native[: self.native.rindex("Workflow")],
        ):
            with self.assertRaises(ValueError):
                compare(change, self.serial)

    def test_target_qualified(self):
        # Equal totals and global set of names, wrong target assignments.
        a, b = "terraphim_types_public_paths", "tests::corpus_parses"
        guest = (
            self.serial.replace(a, "@swap@", 1).replace(b, a, 1).replace("@swap@", b, 1)
        )
        with self.assertRaises(ValueError):
            compare(self.native, guest)

    def test_reject_incomplete_or_changed(self):
        for guest in (
            self.serial.replace("\nSuccess\n", "\n", 1),
            self.serial.replace("Testing typing_pattern_0", "Testing other", 1),
            self.serial.replace(" ... ignored", " ... ok", 1),
            self.serial.replace("0 failed;", "1 failed;", 1),
            self.serial.replace("CORE_PHASE automata", "CORE_PHASE workspace"),
            self.serial[: self.serial.rindex("CORE_PHASE done")],
            re.sub(
                r"Running unittests src/main.rs .*\nrunning 0 tests\ntest result: [^\n]+\n",
                "",
                self.serial,
                count=1,
            ),
        ):
            with self.assertRaises(ValueError):
                compare(self.native, guest)

    @unittest.skipUnless(
        os.environ.get("CORE_GUEST_LOG"), "no real guest transcript supplied"
    )
    def test_real_guest(self):
        self.assertEqual(
            compare(self.native, Path(os.environ["CORE_GUEST_LOG"]).read_text()),
            compare(self.native, self.serial),
        )
