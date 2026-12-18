"""Compare private R25 Gitea reference logs to phase-delimited guest serial output."""

import hashlib
import hmac
import json
import re

from core_suite import inventory, need

# Exact archived transcripts: catalog 7fa0ebc, meta 426cb9f. Neither runner
# prints its checkout SHA in a dedicated provenance row.
PINS = {
    "catalog": "76e01e2a8668a03718858ca9f89ee852b6fa2321d173d3dd2e1aacd06527171e",
    "meta": "0d4455c2383b8cd07a4d33c58a8ea2d6d3e87be015b34477319aca37f0d73c5a",
}
STEPS = {
    "catalog": (
        "build",
        "cargo clippy --locked --all-targets -- -D warnings",
        "cargo test --locked --all-targets --no-fail-fast",
        "cargo doc --locked --no-deps",
    ),
    "meta": (
        "cargo --version",
        "cargo fmt --all -- --check",
        "cargo clippy --all-targets -- -D warnings",
        "cargo build --locked",
        "cargo test --all-targets --no-fail-fast",
        "bash scripts/ci-eval.sh",
    ),
}
PHASE = re.compile(r"SMALL_PHASE (\w+)(?: \d+(?:\.\d+)?(?: \d+(?:\.\d+)?)?)?")
ANSI = re.compile(r"\x1b\[[0-9;:]*m")


def _native(name, text, expected_sha256):
    need(
        hmac.compare_digest(hashlib.sha256(text.encode()).hexdigest(), expected_sha256),
        "wrong reference transcript",
    )
    lines = [ANSI.sub("", row.partition(" ")[2]).strip() for row in text.splitlines()]
    exits = [i for i, row in enumerate(lines) if row.startswith("[")]
    steps = STEPS[name]
    if (
        name == "catalog"
        and exits
        and lines[exits[0]] == "[Success] cargo fmt --all -- --check (exit Some(0))"
    ):
        steps = ("cargo fmt --all -- --check", *steps[1:])
    need(
        [lines[i] for i in exits] == [f"[Success] {s} (exit Some(0))" for s in steps],
        "wrong provider exits",
    )
    need(
        re.fullmatch(
            r"Workflow 'native-ci' completed successfully in \d+ms", lines[-1]
        ),
        "missing provider completion",
    )
    return lines[exits[-2] + 1 : exits[-1]], lines[exits[-1] + 1 : -1]


def _guest(name, text):
    end = "doc" if name == "catalog" else "eval"
    required = ["test", end, "done"]
    phases = []
    sections = {"test": [], end: []}
    for raw in text.splitlines():
        line = ANSI.sub("", raw).strip()
        need(
            not line.startswith(("SMALL_ABORT", "error:", "[Failure]")),
            "guest reported failure",
        )
        if line.startswith("SMALL_PHASE"):
            m = PHASE.fullmatch(line)
            need(m, "invalid phase")
            if phases or m[1] in ("test", "doc", "eval", "done"):
                phases.append(m[1])
                need(phases == required[: len(phases)], "wrong guest phase order")
        elif phases and phases[-1] in sections:
            sections[phases[-1]].append(line)
    need(phases == required, "incomplete guest phases")
    return sections["test"], sections[end]


def _unique(pairs):
    d = dict(pairs)
    need(len(d) == len(pairs), "duplicate eval key")
    return d


def _eval(lines):
    # Cargo stderr can precede (guest) or follow (provider) the JSON stdout.
    starts = [i for i, line in enumerate(lines) if line.startswith("{")]
    need(starts, "missing eval output")
    text = "\n".join(lines[starts[0] :])
    data, pos = json.JSONDecoder(object_pairs_hook=_unique).raw_decode(text)
    need(
        not any(s.strip().startswith(("{", "}")) for s in text[pos:].splitlines()),
        "extra eval output",
    )
    return data


def _passing_reference(data):
    need(
        data["indexed"] == 4
        and data["passed"] == data["total"] == len(data["results"]) == 5
        and data["pass_rate"] == data["min_pass"] == 1.0
        and data["passed_threshold"] is True
        and all(
            r["pass"] is True and set(r["top"][: r["k"]]).intersection(r["expect_any"])
            for r in data["results"]
        ),
        "failed fixture eval",
    )


def _doc(lines):
    generated = [line for line in lines if line.startswith("Generated ")]
    need(
        len(generated) == 1
        and re.fullmatch(
            r"Generated (?:[^\s]+/)?doc/terraphim_model_catalog/index\.html",
            generated[0],
        ),
        "missing catalog rustdoc index",
    )


def compare(name: str, native: str, guest: str, *, expected_sha256=None) -> dict:
    need(name in PINS, "unknown project")
    ref, native_tail = _native(
        name, native, PINS[name] if expected_sha256 is None else expected_sha256
    )
    actual, guest_tail = _guest(name, guest)
    expected = inventory(ref, True)
    need(
        expected == inventory(actual, False), "target-qualified test inventory mismatch"
    )
    if name == "catalog":
        _doc(native_tail)
        _doc(guest_tail)
    else:
        score = _eval(native_tail)
        _passing_reference(score)
        # Canonical JSON preserves boolean/number distinctions unlike dict equality.
        need(
            json.dumps(score, sort_keys=True)
            == json.dumps(_eval(guest_tail), sort_keys=True),
            "golden eval results differ",
        )
    rows = [
        (target, sorted(cases.items())) for target, cases in sorted(expected.items())
    ]
    outcomes = [result for _, cases in rows for _, result in cases]
    return dict(
        tests=outcomes.count("ok"),
        ignored=outcomes.count("ignored"),
        digest=hashlib.sha256(
            json.dumps(rows, separators=(",", ":")).encode()
        ).hexdigest(),
    )
