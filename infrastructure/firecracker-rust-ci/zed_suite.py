"""R29 Zed CI parity: pinned provider transcript versus raw guest serial output."""

import hashlib
import hmac
import json
import re

from core_suite import consume, need, target
from small_suite import ANSI

NATIVE = "07dcec675e5cd552c68e79474e5616083ef583ca9acfb81814b82b8bf54be144"
STEPS = (
    "rustup target add wasm32-wasip2",
    "cargo fmt --all -- --check",
    "CARGO_NET_RETRY=5 cargo fetch --locked",
    "cargo clippy --offline --all-targets -- -D warnings",
    "cargo clippy --offline --target wasm32-wasip2 -- -D warnings",
    "cargo test --offline",
    "cargo build --offline --release --target wasm32-wasip2",
    "sh scripts/guards.sh",
    "sh scripts/package-tests.sh",
)
PHASES = (
    "fmt",
    "fetch",
    "clippy",
    "wasi",
    "test",
    "release",
    "guards",
    "package",
    "done",
)


def _sections(text, provider):
    sections = {}
    current = None
    for raw in text.splitlines():
        if provider:
            stamp, sep, raw = raw.partition(" ")
            need(
                sep and re.fullmatch(r"\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d+Z", stamp),
                "invalid provider row",
            )
        line = ANSI.sub("", raw).strip()
        if not line:
            continue
        need(
            not line.startswith(
                (
                    "[Failure]",
                    "error:",
                    "error[",
                    "FAILED",
                    "ERROR",
                    "Traceback",
                    "ZED_ABORT",
                )
            ),
            "failed Zed command",
        )
        if provider and line.startswith("["):
            i = len(sections)
            need(
                i < len(STEPS) and line == f"[Success] {STEPS[i]} (exit Some(0))",
                "wrong native step",
            )
            current = ("target", *PHASES[:-1])[i]
            sections[current] = []
        elif not provider and line.startswith("ZED_PHASE"):
            phase = re.fullmatch(
                r"ZED_PHASE (\w+) \d+(?:\.\d+)?(?: \d+(?:\.\d+)?)?", line
            )
            i = len(sections)
            need(
                phase and i < len(PHASES) and phase[1] == PHASES[i], "wrong guest phase"
            )
            current = phase[1]
            sections[current] = []
        elif provider and line.startswith("Workflow "):
            need(
                current == "package"
                and re.fullmatch(
                    r"Workflow 'ci' completed successfully in \d+ms", line
                ),
                "invalid workflow completion",
            )
            current = "done"
            sections[current] = []
        else:
            if line.startswith(("Running ", "Doc-tests ", "running ", "test ")):
                need(current == "test", "misplaced Rust evidence")
            if line.startswith(("I4", "I5")):
                need(current == "guards", "misplaced guard")
            if line.startswith(("Ran ", "OK")):
                need(current == "package", "misplaced packaging evidence")
            if provider:
                need(current not in (None, "done"), "unexpected provider output")
            if current is not None:
                sections[current].append(line)
    need(current == "done", "incomplete Zed transcript")
    return sections


def _rust(lines, provider):
    rows = [
        s
        for s in lines
        if s.startswith(("running ", "test ", "Running ", "Doc-tests "))
    ]
    # Gitea appends the Cargo stderr stream after libtest stdout. The VM
    # interleaves them, so enforce target positions before comparing names.
    # Each harness contributes a Cargo target, count and summary.
    need(len(rows) == 75 + 2 * 3, "incomplete Rust inventory")
    if provider:
        unit, doc = rows[-2:]
        rows = rows[:-2]
    else:
        unit, doc = rows[0], rows[-3]
        rows = rows[1:-3] + rows[-2:]
    need(
        rows[0] == "running 75 tests" and rows[-2] == "running 0 tests",
        "wrong test counts",
    )
    key = target(unit)
    need(
        key == ("unittests src/lib.rs", "zed_terraphim")
        and doc == "Doc-tests zed_terraphim",
        "wrong Rust target",
    )
    cases, pos = consume(key, rows, 0)
    docs, end = consume((doc, "zed_terraphim"), rows, pos)
    need(
        end == len(rows)
        and not docs
        and len(cases) == 75
        and set(cases.values()) == {"ok"},
        "wrong Rust results",
    )
    return sorted(cases)


def _inventory(text, provider):
    parts = _sections(text, provider)
    cases = _rust(parts["test"], provider)
    guards = parts["guards"]
    need(
        len(guards) == 3
        and guards[0] == "I4 ok: no terraphim_* crates in the dependency tree"
        and guards[2] == "I5 ok: extension.toml declares no capabilities",
        "invalid architecture guards",
    )
    size = re.fullmatch(
        r"I4 ok: wasm is ([1-9]\d{0,5}) bytes \(budget 450000\)", guards[1]
    )
    need(size and int(size[1]) <= 450000, "invalid WASM size")
    package = parts["package"]
    need(
        len(package) == 4
        and package[:2] == ["." * 34, "-" * 70]
        and re.fullmatch(r"Ran 34 tests in \d+(?:\.\d+)?s", package[2])
        and package[3] == "OK",
        "invalid packaging results",
    )
    return cases, int(size[1])


def _reference(native, expected_sha256=NATIVE):
    need(
        hmac.compare_digest(
            hashlib.sha256(native.encode()).hexdigest(), expected_sha256
        ),
        "wrong native transcript",
    )
    return _inventory(native, True)


def compare(native, text, *, expected_sha256=NATIVE):
    expected = _reference(native, expected_sha256)
    cases, size = _inventory(text, False)
    need((cases, size) == expected, "Zed case names or WASM size differ")
    return dict(
        tests=len(cases),
        ignored=0,
        doctests=0,
        python_tests=34,
        wasm_bytes=size,
        digest=hashlib.sha256(
            json.dumps(cases, separators=(",", ":")).encode()
        ).hexdigest(),
    )
