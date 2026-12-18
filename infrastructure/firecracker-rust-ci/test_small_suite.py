"""Offline R25 reference replay. A replay is not a VM qualification."""

import os
from pathlib import Path
import unittest

from small_suite import compare

EVIDENCE = Path(
    os.environ.get(
        "SMALL_EVIDENCE_DIR",
        Path(__file__).resolve().parents[4]
        / "terraphim-ai/.docs/runner-checkpoints-r25/pilot/final",
    )
)


def reference(name):
    return (EVIDENCE / f"{name}.log").read_bytes().decode()


def replay(native, phase):
    # Provider prints libtest stdout before the separate Cargo header stream.
    # Re-interleave the original rows, including the empty harness, for serial.
    lines = [line.split("Z ", 1)[1].strip() for line in native.splitlines()]
    exits = [i for i, line in enumerate(lines) if line.startswith("[Success] ")]
    test = lines[exits[-2] + 1 : exits[-1]]
    targets = iter(line for line in test if line.startswith("Running "))
    serial = ["SMALL_PHASE test 5.10 7.22"]
    for line in test:
        if line.startswith("running "):
            serial.append(next(targets))
        if line.startswith(("running ", "test ")):
            serial.append(line)
    assert next(targets, None) is None
    return "\n".join(
        serial
        + [
            f"SMALL_PHASE {phase} 5.55 8.01",
            *lines[exits[-1] + 1 : -1],
            "SMALL_PHASE done 6.10 9.02",
        ]
    )


@unittest.skipUnless(
    all((EVIDENCE / f"{n}.log").is_file() for n in ("meta", "catalog")),
    "private R25 references not supplied",
)
class SmallSuite(unittest.TestCase):
    def test_real_reference_replay(self):
        for name, phase, count in [("catalog", "doc", 22), ("meta", "eval", 28)]:
            with self.subTest(name=name):
                native = reference(name)
                guest = replay(native, phase)
                report = compare(name, native, guest)
                self.assertEqual(set(report), {"tests", "ignored", "digest"})
                self.assertEqual((report["tests"], report["ignored"]), (count, 0))
                self.assertRegex(report["digest"], r"^[a-f0-9]{64}$")
                self.assertEqual(
                    report, compare(name, native, guest.replace("\n", "\r\n"))
                )

    def test_catalog_evidence(self):
        native = reference("catalog")
        guest = replay(native, "doc")
        a, b = "embedded_catalog_parses", "provider_filter_precedes_id_priority"
        for change in (
            guest.replace(a, "@", 1).replace(b, a, 1).replace("@", b, 1),
            guest.replace("unittests src/lib.rs", "unittests src/main.rs"),
            guest.replace(" ... ok", " ... ignored", 1),
            guest.replace(
                "doc/terraphim_model_catalog/index.html", "doc/wrong/index.html"
            ),
            guest.replace("SMALL_PHASE done", "SMALL_PHASE doc"),
            guest + "\nSMALL_ABORT",
        ):
            with self.assertRaises(ValueError):
                compare("catalog", native, change)
        with self.assertRaises(ValueError):
            compare("catalog", native.replace("exit Some(0)", "exit Some(1)", 1), guest)

    def test_eval_requires_actual_scores(self):
        native = reference("meta")
        guest = replay(native, "eval")
        for change in (
            guest.replace('"passed": 5', '"passed": 4'),
            guest.replace('"pass_rate": 1.0', '"pass_rate": 0.8'),
            guest.replace('"pass": true', '"pass": false', 1),
            guest.replace('"query": "alpha"', '"query": "beta"'),
            guest.replace('"indexed": 4', '"indexed": 4, "indexed": 4'),
            guest[: guest.index("SMALL_PHASE eval")]
            + "SMALL_PHASE eval\nSMALL_PHASE done",
        ):
            with self.assertRaises(ValueError):
                compare("meta", native, change)

    def test_real_guest_if_supplied(self):
        checked = 0
        for name in ("catalog", "meta"):
            path = os.environ.get(f"SMALL_{name.upper()}_GUEST_LOG")
            if path:
                compare(name, reference(name), Path(path).read_text())
                checked += 1
        if not checked:
            self.skipTest("no actual guest serial log supplied")
