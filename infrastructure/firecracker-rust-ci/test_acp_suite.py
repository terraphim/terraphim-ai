"""ACP workspace comparisons using Cargo/libtest transcript fixtures."""

import unittest

from acp_suite import compare, inventory, source_inventory

LIBS = "protocol_adapters terraphim_protocol_core protocol_decision_trace terraphim_protocol_engine_events protocol_knowledge protocol_raptorq protocol_runner".split()
INTEGRATIONS = "interop_scenarios official_wire_conformance decision_trace_schema golden_vectors raptorq_recovery adf_tacp_validation runner_knowledge".split()


def section(header, *names):
    ignored = sum(name.startswith("!") for name in names)
    rows = [header, f"running {len(names)} tests"]
    for name in names:
        status = "ignored, manual" if name.startswith("!") else "ok"
        rows.append(f"test {name.lstrip('!')} ... {status}")
    rows.append(
        f"test result: ok. {len(names) - ignored} passed; 0 failed; {ignored} ignored; 0 measured; 0 filtered out; finished in 0.01s"
    )
    return "\n".join(rows) + "\n"


def targets():
    def run(source, name, *cases):
        return section(f"Running {source} (target/debug/deps/{name}-af123456)", *cases)

    return [
        *(run("unittests src/lib.rs", name, "tests::common", name) for name in LIBS),
        *(run(f"tests/{name}.rs", name, "smoke") for name in INTEGRATIONS),
        run("unittests src/main.rs", "demo"),
        *(
            section("Doc-tests " + name)
            for name in LIBS
            if name != "protocol_knowledge"
        ),
        section(
            "Doc-tests protocol_knowledge",
            "crates/protocol-knowledge/src/delta.rs - delta::delta_json (line 49)",
        ),
    ]


class SourceInventoryTests(unittest.TestCase):
    def setUp(self):
        self.parts = targets()
        # Other baseline targets contribute 20 cases, including the doctest.
        self.parts[0] = section(
            self.parts[0].splitlines()[0], *(f"tests::case_{i}" for i in range(117))
        )
        self.log = "".join(self.parts)
        self.extra = section(
            "Running tests/dedup_conflict.rs (target/debug/deps/dedup_conflict-1ea)",
            *(f"dedup_{i}" for i in range(13)),
        )

    def test_floor_and_extended_inventory_match_existing_digests(self):
        self.assertEqual(source_inventory(self.log), inventory(self.log))
        self.assertEqual(source_inventory(self.log)["tests"], 137)
        changed = self.log + self.extra
        self.assertEqual(source_inventory(changed), inventory(changed, dedup=True))
        self.assertEqual(source_inventory(changed)["tests"], 150)
        another = self.extra.replace("dedup_conflict", "another_target")
        self.assertEqual(source_inventory(another + changed)["tests"], 163)
        with self.assertRaises(ValueError):
            inventory(another + changed, dedup=True)

    def test_all_baseline_targets_required_even_with_enough_cases(self):
        for part in self.parts:
            with (
                self.subTest(header=part.splitlines()[0]),
                self.assertRaises(ValueError),
            ):
                source_inventory(self.log.replace(part, "") + self.extra)

    def test_reject_short_ignored_duplicate_failed_or_malformed(self):
        short = self.log.replace(
            self.parts[-1], section(self.parts[-1].splitlines()[0])
        )
        self.assertEqual(inventory(short)["tests"], 136)
        header = self.extra.splitlines()[0]
        for bad in (
            short,
            self.log + section(header, "!ignored"),
            self.log + section(header, "same", "same"),
            self.log + self.extra * 2,
            self.log + self.extra.replace("... ok", "... FAILED", 1),
            self.log + self.extra.replace("13 passed", "12 passed"),
            self.log + self.extra.replace("dedup_conflict.rs", "mismatch.rs"),
            self.log
            + self.extra.replace("tests/dedup_conflict.rs", "unittests src/lib.rs"),
            self.log + section("Doc-tests extra"),
            self.log + self.extra.rsplit("test result:", 1)[0],
            self.log + "Running\n",
            self.log + "error: test failed\n",
            self.log.replace("running 117 tests", "running 117 tests\nbroken row"),
        ):
            with self.subTest(tail=bad[-100:]), self.assertRaises(ValueError):
                source_inventory(bad)


class SuiteTests(unittest.TestCase):
    def setUp(self):
        self.log = "".join(targets())

    def test_ansi_paths_target_order_and_case_order_are_not_identity(self):
        native = (
            "".join(reversed(targets()))
            .replace("target/debug/deps", "/work/mbx/debug/build/other/out")
            .replace("-af123456", "-abcdef012345")
            .replace("Running", "\x1b[1;32mRunning\x1b[0m")
            .replace("... ok", "... \x1b[32mok\x1b[0m")
        )
        native = native.replace(
            "test tests::common ... \x1b[32mok\x1b[0m\ntest protocol_adapters",
            "test protocol_adapters ... \x1b[32mok\x1b[0m\ntest tests::common",
        )
        native = (
            "mbx[progress]: 45s elapsed; 0 hits\n" + native + "mbx[cache]: 0 hits\n"
        )
        result = compare(native, self.log)
        self.assertEqual(result, compare(self.log, self.log))
        self.assertEqual((result["tests"], result["ignored"]), (22, 0))
        self.assertRegex(result["digest"], r"^[0-9a-f]{64}$")

    def test_ignored_cases_are_identified_not_counted_as_passed(self):
        log = self.log.replace(
            targets()[0],
            section(
                targets()[0].splitlines()[0], "tests::common", "!protocol_adapters"
            ),
        )
        self.assertEqual(compare(log, log)["ignored"], 1)
        self.assertEqual(compare(log, log)["tests"], 21)
        with self.assertRaises(ValueError):
            compare(self.log, log)

    def test_dedup_inventory_is_explicit_and_required(self):
        changed = self.log + section(
            "Running tests/dedup_conflict.rs (target/debug/deps/dedup_conflict-1ea)",
            "dedup_conflict",
        )
        self.assertEqual(compare(changed, changed, dedup=True)["tests"], 23)
        with self.assertRaises(ValueError):
            compare(changed, changed)
        with self.assertRaises(ValueError):
            compare(self.log, self.log, dedup=True)

    def test_comparison_is_target_qualified(self):
        swapped = (
            self.log.replace("test protocol_adapters ...", "test MOVED ...")
            .replace("test protocol_runner ...", "test protocol_adapters ...")
            .replace("test MOVED ...", "test protocol_runner ...")
        )
        with self.assertRaises(ValueError):
            compare(self.log, swapped)

    def test_matching_invalid_transcripts_never_pass(self):
        for bad in (
            "",
            "".join(section(t.splitlines()[0]) for t in targets()),
            self.log + "error: test failed\n",
            self.log + targets()[0],
            self.log.rsplit("test result:", 1)[0],
            self.log.replace("... ok", "... FAILED", 1),
            self.log.replace("0 failed", "1 failed", 1),
            self.log.replace("0 filtered", "1 filtered", 1),
            self.log.replace("2 passed", "1 passed", 1),
            self.log.replace("running 2 tests", "running 3 tests", 1),
            self.log.replace("test protocol_adapters ...", "test tests::common ..."),
            self.log.replace("interop_scenarios-af", "wrong-af"),
        ):
            with self.subTest(length=len(bad)), self.assertRaises(ValueError):
                compare(bad, bad)

    def test_even_empty_targets_are_required_on_both_sides(self):
        for target in targets():
            partial = self.log.replace(target, "")
            with (
                self.subTest(target=target.splitlines()[0]),
                self.assertRaises(ValueError),
            ):
                compare(partial, partial)
