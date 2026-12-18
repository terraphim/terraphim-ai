"""Validate shared KG inventory by target, case name and executable, not revision."""

import re

from kg_suite import suite

_EVAL = "terraphim_codebase_eval"
_AGENTS = "terraphim_kg_agents"
_LINTER = "terraphim_kg_linter"
_MEMBERS = {_EVAL, _AGENTS, _LINTER}
# The common A/B coverage floor. More passing cases and integration targets are welcome.
_REQUIRED = {
    *(
        f"lib:{_EVAL}::manifest::tests::{name}"
        for name in (
            "toml_round_trip",
            "toml_serialise_round_trip",
            "unknown_role_id_rejected",
            "validation_passes_with_matching_roles",
            "metric_record_defaults",
            "thresholds_defaults",
            "scoring_weights_defaults",
            "load_from_file",
            "load_missing_file",
            "load_unsupported_format",
            "load_fixture_toml",
        )
    ),
    f"lib:{_AGENTS}::tests::test_basic_imports",
    f"lib:{_AGENTS}::error::tests::test_error_recoverability",
    f"lib:{_AGENTS}::error::tests::test_error_categorization",
    "integration:tests/basic.rs::parses_and_lints_minimal_schema",
}
_COMPILE = re.compile(
    rf"doc:{_EVAL}::(?:crates/{_EVAL}/)?src/lib\.rs - \(line [1-9][0-9]*\) - compile"
)
_CASE = re.compile(r"\w+(?:::\w+)*", re.ASCII)
_HEADER = re.compile(
    r"(Executable|Running) [^()]+ \((?:[^()\n]*/)?([\w-]+-[0-9a-f]+)\)", re.ASCII
)


def _qualified(case):
    target, sep, name = case.partition("::")
    if not sep or not case.isascii() or not case.isprintable():
        return False
    kind, _, member = target.partition(":")
    if kind == "doc":
        return member in _MEMBERS and re.fullmatch(
            rf"(?:crates/{member}/)?(?:[\w-]+/)*[\w-]+\.rs - (?:[^\n]+ )?\(line [1-9][0-9]*\)(?: - compile(?: fail)?)?",
            name,
        )
    return _CASE.fullmatch(name) and (
        (kind == "bin" and member == _LINTER)
        or (kind == "lib" and member in _MEMBERS)
        or (
            kind == "integration"
            and re.fullmatch(r"tests/(?:[\w-]+/)*[\w-]+\.rs", member)
        )
    )


def validate_cases(cases):
    """Check verifier PASS rows; rows alone cannot attest zero-case target runs."""
    if not isinstance(cases, list) or not all(
        isinstance(c, str) and _qualified(c) for c in cases
    ):
        raise ValueError("invalid target-qualified KG cases")
    if (
        cases != sorted(set(cases))
        or not _REQUIRED.issubset(cases)
        or not any(map(_COMPILE.fullmatch, cases))
    ):
        raise ValueError("missing, duplicate or unordered KG cases")


def validate(log, report) -> None:
    """Require complete libtest evidence and matching --no-run/ran harness names."""
    if not isinstance(log, str) or not isinstance(report, dict):
        raise ValueError("invalid shared suite evidence")
    actual = suite(log)
    if (
        type(report.get("tests")) is not int
        or report["tests"] != actual["tests"]
        or report.get("cases") != actual["cases"]
    ):
        raise ValueError("reported KG cases disagree with transcript")
    validate_cases(actual["cases"])
    lines = log.splitlines()
    if any(line.startswith("KG_SERIAL ") for line in lines):
        lines = [
            line.removeprefix("KG_SERIAL ")
            for line in lines
            if line.startswith("KG_SERIAL ")
        ]
    built, ran = set(), set()
    for line in lines:
        line = line.strip()
        if not line.startswith(("Executable ", "Running ")):
            continue
        m = _HEADER.fullmatch(line)
        if not m:
            raise ValueError("malformed Cargo executable header")
        kind, name = m.groups()
        if kind == "Executable":
            if ran or name in built:
                raise ValueError("late or duplicate --no-run executable")
            built.add(name)
        else:
            if name not in built or name in ran:
                raise ValueError("unexpected or duplicate test executable")
            ran.add(name)
    if not built or ran != built:
        raise ValueError("--no-run inventory differs from executed tests")
