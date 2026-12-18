"""Compare merged Cargo output between the editor's test and wasm phase markers."""

import hashlib
import hmac
import json
import re
from collections import Counter
from decimal import Decimal


PHASE = re.compile(r"EDITOR_PHASE (\w+) (\d+(?:\.\d+)?)(?: \d+(?:\.\d+)?)?")
TARGET = re.compile(
    r"Running (unittests )?([\w./-]+\.rs) \((?:[^()]+/)?([\w-]+)-[0-9a-f]{16}\)"
)
DOC = re.compile(r"Doc-tests ([\w-]+)")
START = re.compile(r"running (\d+) tests?")
CASE = re.compile(r"test (.+?) \.\.\. (ok|ignored(?:, .+)?)")
SUMMARY = re.compile(
    r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; "
    r"0 measured; 0 filtered out; finished in \d+(?:\.\d+)?s"
)


def need(condition, message):
    if not condition:
        raise ValueError(message)


def _section(text):
    markers = []
    for raw in text.splitlines():
        line = raw.strip()
        if line.startswith("EDITOR_PHASE"):
            m = PHASE.fullmatch(line)
            need(m, "malformed editor phase")
            if m[1] in ("test", "wasm"):
                markers.append((m[1], Decimal(m[2])))
                need(
                    [k for k, _ in markers] == ["test", "wasm"][: len(markers)],
                    "duplicate or misplaced test/wasm phase",
                )
            else:
                need(len(markers) != 1, "unexpected phase before wasm")
        elif len(markers) == 1:
            yield line
    need(
        len(markers) == 2 and markers[0][1] <= markers[1][1],
        "missing or reversed test/wasm phase",
    )


def _inventory(text):
    targets = {}
    key = owner = declared = None
    for line in _section(text):
        if line.startswith(("Running ", "Doc-tests ")):
            need(key is None or targets[key], "missing target result")
            need(declared is None, "unterminated test harness")
            if m := TARGET.fullmatch(line):
                if m[1]:
                    owner = m[3]
                need(owner, "target without owning unit harness")
                key = (owner, "unit" if m[1] else "integration", m[2], m[3])
            else:
                m = DOC.fullmatch(line)
                need(m, "unrecognized Cargo target: " + line)
                key = (m[1], "doctest", "", m[1])
            need(key not in targets, "duplicate Cargo target: " + str(key))
            targets[key] = []
        elif line.startswith("running "):
            m = START.fullmatch(line)
            need(
                m
                and key
                and declared is None
                and (not targets[key] or key[1] == "doctest"),
                "unexpected libtest start",
            )
            declared = int(m[1])
            cases = {}
        elif line.startswith("test result:"):
            m = SUMMARY.fullmatch(line)
            need(m and declared is not None, "failed or invalid libtest summary")
            passed = sum(v == "ok" for v in cases.values())
            need(
                len(cases) == declared
                and (int(m[1]), int(m[2])) == (passed, declared - passed),
                "libtest count mismatch",
            )
            targets[key].append(sorted(cases.items()))
            declared = None
        elif line.startswith("test "):
            m = CASE.fullmatch(line)
            need(
                declared is not None and m and m[1] not in cases,
                "invalid or duplicate libtest case",
            )
            cases[m[1]] = m[2]
        elif line.startswith(("error:", "failures:", "EDITOR_ABORT")):
            raise ValueError("failed editor test phase")
    need(key and targets[key] and declared is None, "incomplete Cargo output")
    need(
        any(k[1] == "unit" for k in targets)
        and any(k[1] == "doctest" for k in targets),
        "missing unit tests or doctests",
    )
    return [(k, sorted(groups)) for k, groups in sorted(targets.items())]


def compare(native: str, guest: str) -> dict:
    """Return counts and SHA-256 of the canonical inventory; raise ValueError on mismatch."""
    expected = _inventory(native)
    need(expected == _inventory(guest), "editor harness/case/outcome mismatch")
    counts = Counter(
        outcome == "ok"
        for _, groups in expected
        for group in groups
        for _, outcome in group
    )
    need(counts[True], "no passing editor cases")
    digest = hashlib.sha256(
        json.dumps(expected, separators=(",", ":")).encode()
    ).hexdigest()
    return dict(
        passed=counts[True],
        ignored=counts[False],
        harnesses=len(expected),
        digest=digest,
    )


# This is a host-side prerequisite, not evidence of browser execution in a VM.
BROWSER_DIGEST = "f552ccba8b03bf6e96803f84cccb346cecab25539b22106209902ddcd40bd136"


def browser(text):
    """Require the complete reviewed headless run, including both benchmarks."""
    progress, summary = text.split("Browser test summary (load limit ")
    lines = [line.strip() for line in summary.splitlines()[1:]]
    need(lines == progress.strip().splitlines(), "inconsistent browser summary")
    rows = []
    for line in lines:
        m = re.fullmatch(
            r"(\w+): ok \(\d+s wall, finished in [\d.]+s, load [\d.]+\) test result: ok\. (\d+) passed; 0 failed; 0 ignored; 0 filtered out",
            line,
        )
        need(m, "missing browser result")
        rows.append(m.groups())
    digest = hashlib.sha256(
        json.dumps(sorted(rows), separators=(",", ":")).encode()
    ).hexdigest()
    need(hmac.compare_digest(digest, BROWSER_DIGEST), "browser inventory changed")
    return dict(binaries=len(rows), passed=sum(int(count) for _, count in rows))
