"""Compare the complete ACP workspace's Cargo/libtest transcripts offline."""

import hashlib
import json
import re

_LIBS = {
    "protocol_adapters",
    "terraphim_protocol_core",
    "protocol_decision_trace",
    "terraphim_protocol_engine_events",
    "protocol_knowledge",
    "protocol_raptorq",
    "protocol_runner",
}
_INTEGRATIONS = {
    "interop_scenarios",
    "official_wire_conformance",
    "decision_trace_schema",
    "golden_vectors",
    "raptorq_recovery",
    "adf_tacp_validation",
    "runner_knowledge",
}
_REQUIRED = (
    {f"{kind}:{name}" for name in _LIBS for kind in ("lib", "doc")}
    | {"integration:" + name for name in _INTEGRATIONS}
    | {"bin:demo"}
)
_ANSI = re.compile(r"\x1b\[[0-9;:]*m")
_RUNNING = re.compile(r"Running (.+?) \((?:.*/)?([\w-]+)-[0-9a-f]+\)")
_SUMMARY = re.compile(
    r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; 0 measured; 0 filtered out;"
    r" finished in \d+(?:\.\d+)?s"
)


def _target(line):
    if line.startswith("Doc-tests "):
        return "doc:" + line[len("Doc-tests ") :]
    header = _RUNNING.fullmatch(line)
    if not header:
        raise ValueError("invalid Cargo test header")
    source, name = header.groups()
    if source == "unittests src/lib.rs":
        return "lib:" + name
    if source == "unittests src/main.rs":
        return "bin:" + name
    if source == f"tests/{name}.rs":
        return "integration:" + name
    raise ValueError("unexpected Cargo test source")


def _suite(log, required, *, source=False):
    if not isinstance(log, str):
        raise ValueError("expected Cargo output text")
    completed = set()
    cases = {}
    target = declared = None
    passed = ignored = 0
    for raw in _ANSI.sub("", log).splitlines():
        line = raw.strip()
        if line.startswith(("Running ", "Doc-tests ")):
            if target is not None:
                raise ValueError(f"incomplete target: {target}")
            target = _target(line)
            extra = source and re.fullmatch(
                r"integration:[A-Za-z0-9_][A-Za-z0-9_-]*", target
            )
            if target in completed or (target not in required and not extra):
                raise ValueError(f"unexpected or duplicate target: {target}")
            passed = ignored = 0
        elif line.startswith("running "):
            count = re.fullmatch(r"running (\d+) tests?", line)
            if not count or target is None or declared is not None:
                raise ValueError("invalid test count")
            declared = int(count[1])
        elif line.startswith("test result:"):
            summary = _SUMMARY.fullmatch(line)
            if (
                not summary
                or target is None
                or declared != passed + ignored
                or (passed, ignored) != tuple(map(int, summary.groups()))
            ):
                raise ValueError(f"invalid test summary: {target}")
            completed.add(target)
            target = declared = None
        elif line.startswith("test "):
            case = re.fullmatch(
                r"test (\S(?:.*\S)?) \.\.\. (ok|ignored(?:, .+)?)", line
            )
            if not case or declared is None:
                raise ValueError("failed or misplaced test")
            key = (target, case[1])
            if key in cases:
                raise ValueError(f"duplicate test: {key}")
            cases[key] = case[2] == "ok"
            if cases[key]:
                passed += 1
            else:
                ignored += 1
        elif line.startswith(("error:", "error[", "failures:", "FAILED")):
            raise ValueError("Cargo reported failure")
        elif (
            source
            and line
            and (
                target is not None
                or re.match(r"(?:Running|Doc-tests|running|test)\b", line)
            )
        ):
            raise ValueError("malformed ACP test output")
    if (
        target is not None
        or not required.issubset(completed)
        or not any(cases.values())
    ):
        raise ValueError("incomplete or empty ACP suite")
    return cases


def inventory(native: str, *, dedup: bool = False, guest: str | None = None) -> dict:
    """Return passed/ignored counts and a SHA-256 over sorted target/name/outcome pairs."""
    required = _REQUIRED | {"integration:dedup_conflict"} if dedup else _REQUIRED
    cases = _suite(native, required)
    if guest is not None and cases != _suite(guest, required):
        raise ValueError("ACP test identities or outcomes differ")
    return _result(cases)


def source_inventory(log: str) -> dict:
    """Require all release targets and at least 137 passing tests, allowing new integrations."""
    cases = _suite(log, _REQUIRED, source=True)
    if len(cases) < 137 or not all(cases.values()):
        raise ValueError("insufficient or ignored ACP source tests")
    return _result(cases)


def _result(cases):
    digest = hashlib.sha256(json.dumps(sorted(cases.items())).encode()).hexdigest()
    passed = sum(cases.values())
    return dict(tests=passed, digest=digest, ignored=len(cases) - passed)


def compare(native: str, guest: str, *, dedup: bool = False) -> dict:
    if not isinstance(guest, str):
        raise ValueError("missing guest transcript")
    return inventory(native, dedup=dedup, guest=guest)
