"""Prime changed ACP packages on a disposable clone; callers verify and seal it."""

from dataclasses import dataclass
import re

import acp_select
import acp_suite
import acp_trial
from kg_base import require

SCRIPT = acp_trial.HERE / "acp-prime.sh"
_LIB = "unittests src/lib.rs"
_BIN = "unittests src/main.rs"
_REQUIRED = frozenset(
    {(_LIB, name) for name in acp_suite._LIBS}
    | {(_BIN, "demo")}
    | {(f"tests/{name}.rs", name) for name in acp_suite._INTEGRATIONS}
)


@dataclass(frozen=True)
class Plan:
    packages: frozenset[str]
    targets: frozenset[tuple[str, str]]

    @property
    def executables(self):
        return len(self.targets)


def _targets(src):
    # These manifests are pinned by acp_select. Cargo discovers top-level
    # tests/*.rs and tests/*/main.rs, not arbitrary integration helper modules.
    expected = set()
    names = set()
    for package, directory in acp_select.DIRECTORIES.items():
        member = src / "crates" / directory
        unit = (
            (_BIN, "demo")
            if package == "protocol-demo"
            else (_LIB, package.replace("-", "_"))
        )
        require((member / unit[0].split()[1]).is_file(), "missing ACP unit target")
        expected.add(unit)
        for path in (*member.glob("tests/*.rs"), *member.glob("tests/*/main.rs")):
            label = path.relative_to(member).as_posix()
            name = path.stem if path.parent == member / "tests" else path.parent.name
            require(
                path.is_file() and name not in names, "ambiguous ACP integration target"
            )
            names.add(name)
            expected.add((label, name))
    require(_REQUIRED <= expected, "missing release harness")
    return frozenset(expected)


def prepare(tree, release):
    """Replace selector init on the private input tree before any guest boot."""
    packages = acp_select.prepare(tree, release)
    (tree / "init").write_bytes(SCRIPT.read_bytes())
    require(packages, "nothing to prime")
    return Plan(packages, _targets(tree / "src"))


def _executables(phase):
    seen = set()
    for raw in phase.splitlines():
        line = raw.strip()
        if not line.startswith("Executable"):
            continue
        row = re.fullmatch(r"Executable (.+?) \((?:[^()]+/)?([\w-]+)-[0-9a-f]+\)", line)
        require(row and row.groups() not in seen, "invalid or duplicate ACP executable")
        seen.add(row.groups())
    return seen


def check(text, plan):
    """Validate prepare-only evidence after acp_trial.launch checked boot and fsck."""
    require(
        isinstance(plan, Plan)
        and plan.packages
        and plan.packages <= acp_trial.MEMBERS
        and _REQUIRED <= plan.targets,
        "invalid ACP prime plan",
    )
    text = acp_suite._ANSI.sub("", text)
    parts = re.split(r"^ACP_PHASE (\w+) ", text, flags=re.M)
    require(
        parts[1::2] == ["train", "fmt", "clippy", "prepare", "done"],
        "wrong ACP prime phases",
    )
    clean, train, fmt, clippy, prime, done = parts[::2]
    require(
        re.findall(r"^ACP_CLEANED (.*)$", clean, re.M) == sorted(plan.packages)
        and text.count("ACP_CLEANED ") == len(plan.packages)
        and re.search(r"^\s*Removed [1-9][0-9]* files?\b", clean, re.M),
        "incomplete ACP clean",
    )
    require(
        "ACP_ABORT" not in text and done.splitlines().count("ACP_CLEAN") == 1,
        "unclean ACP prime shutdown",
    )
    require(
        "test result:" not in text
        and not re.search(
            r"^\s*(?:running \d+ tests?\b|test\s|Doc-tests\b|FAILED\b|failures:|error[:\[])",
            text,
            re.M,
        ),
        "test execution or failure during ACP prime",
    )
    # Cargo run prints one Running line for train-check. No harness may run.
    running = re.findall(r"^\s*(Running\b.*)$", text, re.M)
    require(
        not running
        or (
            len(running) == 1
            and running[0] in train
            and re.match(r"Running `(?:[^` ]*/)?train-check --train ", running[0])
        ),
        "unexpected executable run",
    )
    for part in (clean, train, fmt, done):
        acp_select._builds(part, None)
    checked = acp_select._builds(clippy, "Checking")
    built = acp_select._builds(prime, "Compiling")
    require(
        plan.packages <= checked and plan.packages <= built,
        "incomplete ACP package rebuild",
    )
    require(
        "Finished `dev` profile [optimized]" in clippy
        and "Finished `test` profile [optimized]" in prime,
        "ACP prime profile drift",
    )
    require(
        _executables(prime) == plan.targets
        and text.count("Executable ") == plan.executables,
        "wrong ACP executable inventory",
    )
    return dict(
        workspace_builds=len(checked | built),
        dependency_builds=0,
        executables=plan.executables,
    )
