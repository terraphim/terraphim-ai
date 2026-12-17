"""Validate one complete KG Cargo/libtest run, without retaining raw logs."""

import re

_EVAL = "terraphim_codebase_eval"
_LINTER = "terraphim_kg_linter"
_CRATES = (_EVAL, "terraphim_kg_agents", _LINTER)
_BASIC = "integration:tests/basic.rs"
_REQUIRED = {f"{kind}:{crate}" for crate in _CRATES for kind in ("lib", "doc")} | {
    f"bin:{_LINTER}",
    _BASIC,
}
_SUMMARY = re.compile(
    r"test result: ok\. (\d+) passed; 0 failed; 0 ignored; 0 measured; 0 filtered out;"
    r" finished in \d+(?:\.\d+)?s"
)


def _target(line):
    if line.startswith("Doc-tests "):
        return "doc:" + line.removeprefix("Doc-tests ")
    match = re.fullmatch(r"Running (.+?) \((?:[^\n]*/)?([\w-]+)-[0-9a-f]+\)", line)
    if not match:
        raise ValueError("invalid Cargo target header")
    source, executable = match.groups()
    if source == "unittests src/lib.rs":
        return "lib:" + executable
    if source == "unittests src/main.rs":
        return "bin:" + executable
    if re.fullmatch(r"tests/(?:[\w-]+/)*[\w-]+\.rs", source):
        return "integration:" + source
    raise ValueError("unrecognized Cargo test target")


def suite(log: str) -> dict:
    """Return {tests: int, cases: sorted target-qualified names}; refuse incomplete runs."""
    lines = log.splitlines()
    serial = any(line.startswith("KG_SERIAL ") for line in lines)
    completed = set()
    cases = set()
    target = declared = None
    count = 0
    eval_compile = False
    for raw in lines:
        if serial:
            if not raw.startswith("KG_SERIAL "):
                continue  # driver output is not guest evidence
            raw = raw.removeprefix("KG_SERIAL ")
            if re.fullmatch(r"test [0-9a-f]{32}", raw):
                continue  # echoed phase request
        line = raw.strip()
        if line.startswith(("Running ", "Doc-tests ")):
            if target is not None:
                raise ValueError(f"missing summary for {target}")
            target = _target(line)
            if target in completed:
                raise ValueError(f"duplicate target: {target}")
            if target not in _REQUIRED and not target.startswith("integration:"):
                raise ValueError(f"unexpected target: {target}")
            declared, count = None, 0
        elif line.startswith("running "):
            header = re.fullmatch(r"running (\d+) tests?", line)
            if not header or target is None or declared is not None:
                raise ValueError("invalid or misplaced test count")
            declared = int(header[1])
        elif line.startswith("test result:"):
            result = _SUMMARY.fullmatch(line)
            if (
                not result
                or target is None
                or count != declared
                or count != int(result[1])
            ):
                raise ValueError(f"invalid test summary for {target}")
            completed.add(target)
            target = None
        elif line.startswith("test "):
            case = re.fullmatch(r"test (\S(?:.*\S)?) \.\.\. ok", line)
            if not case or target is None or declared is None:
                raise ValueError("failed, ignored or misplaced test case")
            key = f"{target}::{case[1]}"
            if key in cases:
                raise ValueError(f"duplicate test: {key}")
            cases.add(key)
            count += 1
            if target == f"doc:{_EVAL}" and re.fullmatch(
                r"(?:crates/terraphim_codebase_eval/)?src/lib\.rs - \(line \d+\) - compile",
                case[1],
            ):
                eval_compile = True
    if target is not None or not _REQUIRED.issubset(completed):
        raise ValueError("incomplete KG suite")
    if f"{_BASIC}::parses_and_lints_minimal_schema" not in cases or not eval_compile:
        raise ValueError("missing linter integration or eval compile doctest")
    return {"tests": len(cases), "cases": sorted(cases)}
