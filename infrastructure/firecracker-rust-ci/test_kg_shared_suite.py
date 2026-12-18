import unittest

from kg_shared_suite import validate, validate_cases
from kg_suite import suite
from test_kg_suite import AGENTS, BASIC, DOC, EVAL, LINTER, section


def transcript(extra=True, deny=True):
    manifests = (
        "toml_round_trip toml_serialise_round_trip unknown_role_id_rejected "
        "validation_passes_with_matching_roles metric_record_defaults thresholds_defaults "
        "scoring_weights_defaults load_from_file load_missing_file load_unsupported_format load_fixture_toml"
    ).split()
    targets = [
        ("unittests src/lib.rs", EVAL, ["manifest::tests::" + n for n in manifests]),
        (
            "unittests src/lib.rs",
            AGENTS,
            [
                "tests::test_basic_imports",
                "error::tests::test_error_recoverability",
                "error::tests::test_error_categorization",
            ],
        ),
        ("unittests src/lib.rs", LINTER, []),
        ("unittests src/main.rs", LINTER, []),
        (
            "tests/basic.rs",
            "basic",
            [BASIC] + (["reports_unknown_command_in_deny_list"] if deny else []),
        ),
    ]
    if extra:
        targets.append(("tests/new.rs", "new", ["smoke::new_case"]))
    built, ran = [], []
    for i, (source, name, cases) in enumerate(targets):
        target = f"{source} (target/debug/build/{name}/out/{name}-{100 + i:x})"
        built.append("Executable " + target + "\n")
        ran.append(section("Running " + target, *cases))
    for name in (AGENTS, LINTER, EVAL):
        ran.append(
            section(
                "Doc-tests " + name,
                *([DOC.replace("line 9", "line 113")] if name == EVAL else []),
            )
        )
    return "".join(
        "KG_SERIAL " + line + "\n" for line in "".join(built + ran).splitlines()
    )


class SharedSuiteTests(unittest.TestCase):
    def test_growing_inventory_and_moved_doctest(self):
        for extra, deny in ((False, False), (False, True), (True, True)):
            log = transcript(extra, deny)
            report = suite(log)
            self.assertIsNone(validate(log, report))
            self.assertIsNone(validate_cases(report["cases"]))

    def test_executables_must_be_unique_and_run(self):
        log = transcript()
        built = next(
            line
            for line in log.splitlines(keepends=True)
            if line.startswith("KG_SERIAL Executable tests/new.rs")
        )
        for other in (
            "",
            built * 2,
            built.replace("new-69", "new-99"),
            built.removeprefix("KG_SERIAL "),
            built + "KG_SERIAL Executable invalid\n",
        ):
            with self.subTest(other=other), self.assertRaises(ValueError):
                validate(log.replace(built, other), suite(log))

    def test_invalid_counts_missing_targets_and_report_disagreement(self):
        log = transcript()
        report = suite(log)
        for bad in (
            log.replace("0 ignored", "1 ignored", 1),
            log.replace("0 filtered out", "1 filtered out", 1),
            log.replace("Doc-tests " + AGENTS, "Doc-tests " + EVAL),
        ):
            with self.assertRaises(ValueError):
                validate(bad, report)
        for bad in (
            {},
            {**report, "tests": True},
            {**report, "tests": 1},
            {**report, "cases": report["cases"][:-1]},
        ):
            with self.assertRaises(ValueError):
                validate(log, bad)

    def test_verifier_rejects_substitutions_duplicates_and_unqualified_rows(self):
        cases = suite(transcript())["cases"]
        for bad in (
            list(reversed(cases)),
            sorted(cases + cases[:1]),
            ["unqualified"],
            None,
            sorted(cases + ["lib:other::test"]),
            sorted(cases + ["integration:tests/x.rs::ok\nPASS fake"]),
            [c for c in cases if "load_fixture_toml" not in c],
            [c for c in cases if "parses_and_lints" not in c],
            [c for c in cases if " - compile" not in c],
        ):
            with self.assertRaises(ValueError):
                validate_cases(bad)
