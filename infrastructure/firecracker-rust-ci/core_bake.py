"""Validate Core R24 preparation only; replay results belong to core_suite."""

import hashlib
import hmac
import re

from core_suite import PHASE, need

# adc65e679d, Rust 1.99.0. SHA256 of sorted, stripped Cargo Executable
# lines joined by LF (no terminal LF), excluding Cargo's -<16 hex> suffix.
# Check artifact separation within this bake, not against a prior build.
_INVENTORY = {
    "workspace": (
        48,
        "7cecff58e4a6d27ed699e0e22d0b727eb8917efbbb970f5045765980eb556e48",
    ),
    "automata": (
        11,
        "54072d3dec881c70b731773cf0d905cd2288b6ecfe3c373cf94ff7e4821750c4",
    ),
}
_PHASES = ("train", "fmt", "clippy", "build", "workspace", "automata", "done")
_FINISHED = re.compile(r"Finished `test` profile \[optimized\] target\(s\) in .+")
_FORBIDDEN = re.compile(
    r"(?:running|test|testing|success|doc-tests|benchmarking|failed|failures|error|panic(?:ked)?)\b",
    re.I,
)


def verify(text: str) -> None:
    """Require both pinned --no-run lanes and reject test or benchmark execution."""
    rows = {lane: [] for lane in _INVENTORY}
    artifacts = set()
    train_ran = False
    finished = set()
    phases = []
    phase = None
    clean = False
    for raw in text.splitlines():
        line = raw.strip()
        # iproute2 emits SGR colours on the serial terminal, before Cargo starts.
        if phase is None and line.startswith(("1: ", "inet ")):
            line = re.sub(r"\x1b\[[0-9;]*m", "", line)
        if not line:
            continue
        need(
            "\x1b" not in line
            and "CORE_ABORT" not in line
            and "test result:" not in line,
            "invalid Core bake output",
        )
        if line.startswith("CORE_PHASE"):
            marker = PHASE.fullmatch(line)
            need(
                marker
                and len(phases) < len(_PHASES)
                and marker[1] == _PHASES[len(phases)],
                "invalid Core bake phases",
            )
            phase = marker[1]
            phases.append(phase)
        elif line == "CORE_CLEAN":
            need(phase == "done" and not clean, "unexpected Core shutdown")
            clean = True
        elif phase in rows:
            if _FINISHED.fullmatch(line):
                need(phase not in finished, "duplicate Core test build")
                finished.add(phase)
            elif line.startswith("Executable "):
                need(phase in finished, "premature Core executable")
                artifact = re.fullmatch(
                    r"Executable .+ \((/work/target/debug/[^()]+)-([0-9a-f]{16})\)",
                    line,
                )
                need(
                    artifact and artifact.groups() not in artifacts,
                    "invalid or reused Core artifact",
                )
                artifacts.add(artifact.groups())
                rows[phase].append(line[: artifact.end(1)] + ")")
            else:
                need(
                    phase not in finished and line.startswith("Compiling "),
                    "unexpected Core bake lane output",
                )
        else:
            # A non-quiet train-check is the only permissible Cargo run.
            if phase == "train" and re.fullmatch(
                r"Running `(?:[^` ]*/)?train-check --train /work/train/release-train.toml --repo terraphim-core --workspace \. --release`",
                line,
            ):
                need(not train_ran, "duplicate train-check")
                train_ran = True
                continue
            need(
                not _FORBIDDEN.match(line)
                and not line.startswith(("Executable", "Finished `test`")),
                "unexpected Core test activity",
            )
    need(clean, "incomplete Core bake")
    for lane, (count, expected) in _INVENTORY.items():
        digest = hashlib.sha256("\n".join(sorted(rows[lane])).encode()).hexdigest()
        need(
            len(rows[lane]) == count and hmac.compare_digest(digest, expected),
            f"wrong Core {lane} executable inventory",
        )
