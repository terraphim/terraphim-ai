"""Compare the two Core all-targets lanes, including Criterion test-mode runs."""

import hashlib
import json
import re
from collections import Counter


STEPS = (
    "Verify source provenance",
    "Validate source provenance gate",
    "bash scripts/train-check.sh --release",
    "cargo fmt --all -- --check",
    "cargo clippy --workspace --all-targets -- -D warnings",
    "cargo build --workspace",
    "cargo test --workspace --all-targets --no-fail-fast",
    "cargo test -p terraphim_automata --features tokio-runtime,fs-traversal --all-targets --no-fail-fast",
)
LANES = ("workspace", "automata")
# Native stdout and stderr are concatenated separately. Adjacent harness=false
# executables have no stdout delimiter. These reviewed first Criterion IDs mark
# their boundaries; never infer the native split from the candidate guest log.
FIRST = {
    "benches/autocomplete_bench.rs": "build_index_throughput/build_autocomplete_index/100",
    "benches/compiled_matcher_bench.rs": "compiled_matcher_default/find_matches_positions",
    "benches/perf_scenarios.rs": "thesaurus_load/term_to_id",
    "benches/throughput.rs": "find_matching_node_idss/find_matching_node_idss/1",
}
HEADER = re.compile(
    r"Running ((?:unittests )?[\w./-]+\.rs) \((?:[^()]+/)?([\w-]+)-[0-9a-f]{16}\)"
)
SUMMARY = re.compile(
    r"test result: ok\. (\d+) passed; 0 failed; (\d+) ignored; 0 measured; 0 filtered out; finished in [\d.]+s"
)
PHASE = re.compile(r"CORE_PHASE (\w+) \d+(?:\.\d+)?(?: \d+(?:\.\d+)?)?")


def need(condition, message):
    if not condition:
        raise ValueError(message)


def native_lanes(text):
    steps = []
    lanes = [[], []]
    lines = text.splitlines()
    for raw in lines:
        m = re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+Z (.*)", raw)
        need(m, "invalid provider line")
        line = m[1].strip()
        if line.startswith("[") or " (exit Some(" in line:
            i = len(steps)
            need(
                i < len(STEPS) and line == f"[Success] {STEPS[i]} (exit Some(0))",
                "invalid native step result",
            )
            steps.append(line)
            continue
        if len(steps) >= 7:
            lanes[len(steps) - 7].append(line)
    need(
        len(steps) == 8
        and re.fullmatch(
            r"Workflow 'native-ci' completed successfully in \d+ms",
            lanes[-1][-1] if lanes[-1] else "",
        ),
        "incomplete native run",
    )
    return lanes


def guest_lanes(text):
    markers = []
    lanes = [[], []]
    for raw in text.splitlines():
        line = raw.strip()
        need(not line.startswith("CORE_ABORT"), "guest aborted")
        if line.startswith("CORE_PHASE"):
            phase = PHASE.fullmatch(line)
            need(phase, "invalid guest phase")
            if phase[1] in (*LANES, "done") or markers:
                markers.append(phase[1])
                need(
                    markers == [*LANES, "done"][: len(markers)],
                    "wrong guest phase order",
                )
        elif len(markers) in (1, 2):
            lanes[len(markers) - 1].append(line)
    need(markers == [*LANES, "done"], "missing guest phase")
    return lanes


def signals(lines):
    for line in lines:
        need(
            not line.startswith(("error:", "panicked at", "Doc-tests ")),
            "unexpected Cargo failure or doctests",
        )
        if line.startswith(("Running ", "running ", "test ", "Testing ", "Success")):
            yield line


def target(line):
    m = HEADER.fullmatch(line)
    need(m, "invalid Cargo target: " + line)
    return m[1], m[2]


def consume(key, rows, pos):
    def take():
        nonlocal pos
        need(pos < len(rows), "incomplete target " + str(key))
        pos += 1
        return rows[pos - 1]

    cases = {}
    if key[0].startswith("benches/"):
        first = FIRST.get(key[0])
        need(
            first and pos < len(rows) and rows[pos] == "Testing " + first,
            "missing benchmark start",
        )
        while pos < len(rows) and rows[pos].startswith("Testing "):
            name = rows[pos][8:]
            if cases and name in FIRST.values():
                break
            take()
            need(
                name and name not in cases and take() == "Success",
                "invalid Criterion result",
            )
            cases[name] = "Success"
    else:
        count = re.fullmatch(r"running (\d+) tests?", take())
        need(count, "missing libtest start")
        for _ in range(int(count[1])):
            m = re.fullmatch(r"test (.+) \.\.\. (ok|ignored)", take())
            need(m and m[1] not in cases, "invalid or duplicate libtest case")
            cases[m[1]] = m[2]
        summary = SUMMARY.fullmatch(take())
        counts = Counter(cases.values())
        need(
            summary
            and tuple(map(int, summary.groups())) == (counts["ok"], counts["ignored"]),
            "libtest summary mismatch",
        )
    return cases, pos


def inventory(lines, native):
    rows = list(signals(lines))
    targets = [target(line) for line in rows if line.startswith("Running ")]
    if native:
        rows = [line for line in rows if not line.startswith("Running ")]
    pos = 0
    result = {}
    for key in targets:
        need(key not in result, "duplicate Cargo target")
        if not native:
            need(pos < len(rows) and target(rows[pos]) == key, "misplaced guest target")
            pos += 1
        result[key], pos = consume(key, rows, pos)
    need(result and pos == len(rows), "missing targets or unconsumed Cargo evidence")
    return result


def compare(native: str, guest: str) -> dict:
    rows = []
    benches = {}
    counts = Counter()
    for lane, ref, actual in zip(
        LANES, native_lanes(native), guest_lanes(guest), strict=True
    ):
        expected = inventory(ref, True)
        need(
            expected == inventory(actual, False), lane + " target/case/outcome mismatch"
        )
        benches[lane] = 0
        for key, cases in sorted(expected.items()):
            rows.append((lane, key, sorted(cases.items())))
            counts.update(cases.values())
            benches[lane] += sum(v == "Success" for v in cases.values())
        need(
            benches[lane]
            and any("ok" in cases.values() for cases in expected.values()),
            "empty test or benchmark lane",
        )
    return dict(
        tests=counts["ok"],
        ignored=counts["ignored"],
        benches=counts["Success"],
        bench_counts=benches,
        digest=hashlib.sha256(
            json.dumps(rows, separators=(",", ":")).encode()
        ).hexdigest(),
    )
