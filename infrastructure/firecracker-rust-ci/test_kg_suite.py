import unittest

from kg_suite import suite


EVAL = "terraphim_codebase_eval"
AGENTS = "terraphim_kg_agents"
LINTER = "terraphim_kg_linter"
BASIC = "parses_and_lints_minimal_schema"
DOC = f"crates/{EVAL}/src/lib.rs - (line 9) - compile"


def section(header, *names):
    n = len(names)
    return (
        "\n".join(
            [
                f"   {header}",
                f"running {n} test{'s' if n != 1 else ''}",
                *(f"test {name} ... ok" for name in names),
                f"test result: ok. {n} passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s",
            ]
        )
        + "\n"
    )


def run(source, name):
    return f"Running {source} (target/debug/deps/{name}-32f0b58a47d806c7)"


LIB = section(
    f"Running unittests src/lib.rs (target/debug/build/{EVAL}/2016da7fb051a4e0/out/{EVAL}-2016da7fb051a4e0)",
    "tests::shared",
)
MAIN = section(run("unittests src/main.rs", LINTER))
INTEGRATION = section(run("tests/basic.rs", "basic"), BASIC)
LOG = (
    LIB
    + section(run("unittests src/lib.rs", AGENTS), "tests::shared")
    + section(run("unittests src/lib.rs", LINTER))
    + MAIN
    + INTEGRATION
    + section(f"Doc-tests {EVAL}", DOC)
    + section(f"Doc-tests {AGENTS}")
    + section(f"Doc-tests {LINTER}")
)


class SuiteTests(unittest.TestCase):
    def test_native_and_serial_have_identical_qualified_results(self):
        expected = sorted(
            [
                f"lib:{EVAL}::tests::shared",
                f"lib:{AGENTS}::tests::shared",
                f"integration:tests/basic.rs::{BASIC}",
                f"doc:{EVAL}::{DOC}",
            ]
        )
        serial = "KG_DONE resume 0\nKG_SERIAL test " + "a" * 32 + "\n"
        serial += "\r\n".join("KG_SERIAL " + line for line in LOG.splitlines())
        for text in (LOG, serial + "\nKG_DONE test 0\n"):
            self.assertEqual(suite(text), {"tests": 4, "cases": expected})

    def test_accepts_extra_cases_and_integration_targets(self):
        text = LOG.replace(
            INTEGRATION, section(run("tests/basic.rs", "basic"), BASIC, "extra")
        )
        text += section(run("tests/second.rs", "second"), BASIC)
        result = suite(text)
        self.assertEqual(result["tests"], 6)
        self.assertIn(f"integration:tests/second.rs::{BASIC}", result["cases"])

    def test_refuses_missing_duplicate_misplaced_and_disagreeing_evidence(self):
        for text in (
            LOG.replace(MAIN, ""),
            LOG.replace(section(f"Doc-tests {AGENTS}"), ""),
            LOG.replace(LIB, ""),
            LOG.replace(INTEGRATION, ""),
            LOG.replace(BASIC, "unrelated"),
            LOG.replace(" - compile ... ok", " ... ok"),
            LOG + MAIN,
            LOG.replace(
                INTEGRATION, section(run("tests/basic.rs", "basic"), BASIC, BASIC)
            ),
            LOG.replace("running 1 test", "running 2 tests", 1),
            LOG.replace("1 passed", "0 passed", 1),
            LOG.replace("0 filtered out", "1 filtered out", 1),
            LOG.replace("0 ignored", "1 ignored", 1),
            LOG.replace("0 failed", "1 failed", 1),
            LOG.replace(" ... ok", " ... FAILED", 1),
            LOG.replace("running 1 test\n", "", 1),
            LOG + "test stray ... ok\n",
            LOG.replace("test result: ok.", "test result: FAILED.", 1),
            LOG.replace("unittests src/main.rs", "unittests src/other.rs"),
        ):
            with self.subTest(text=text), self.assertRaises(ValueError):
                suite(text)
