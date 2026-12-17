"""Verify kg_workspace driver's transcript for the fixed disk.rs guest."""

import re

_PHASES = ("build", "quiesce", "resume", "test", "stop")
_PASS = {
    "tests::partial_clone_never_replaces_live",
    "tests::rejects_links_and_aliases",
    "tests::rejects_missing_wrong_size_and_writable_checkpoint",
    "tests::stale_destinations_are_never_replaced",
}
_IGNORE = "tests::btrfs_round_trip_isolates_writes"
_SUMMARY = re.compile(
    r"test result: ok\. 4 passed; 0 failed; 1 ignored; 0 measured; 0 filtered out;"
    r" finished in [0-9]+(?:\.[0-9]+)?s"
)


def evidence(log: str) -> dict:
    """Return only verified counts and names; never include raw guest output."""
    phase = restores = 0
    seen = set()
    summary = echoed = False
    for line in log.split("\n"):
        line = line.removesuffix("\r")
        if line.startswith("KG_DONE"):
            if phase == len(_PHASES) or line != f"KG_DONE {_PHASES[phase]} 0":
                raise ValueError("invalid driver phase confirmation")
            if _PHASES[phase] == "test" and not summary:
                raise ValueError("missing disk test evidence")
            phase += 1
        elif line.startswith("KG_RESTORE"):
            if (
                line != "KG_RESTORE test transport_loss"
                or phase != 3
                or restores
                or seen
                or summary
            ):
                raise ValueError("invalid driver restore")
            restores += 1
        elif re.fullmatch(r"KG_SERIAL test [0-9a-f]{32}", line):
            # A serial tty may echo the phase request before the guest runs it.
            if phase != 3 or echoed or seen or summary:
                raise ValueError("unexpected test request echo")
            echoed = True
        elif line.startswith("KG_SERIAL test "):
            if phase != 3 or summary:
                raise ValueError("misplaced guest test output")
            row = line.removeprefix("KG_SERIAL ")
            if row.startswith("test result:"):
                if not _SUMMARY.fullmatch(row) or seen != _PASS | {_IGNORE}:
                    raise ValueError("unexpected disk test summary")
                summary = True
                continue
            name, _, status = row.removeprefix("test ").partition(" ... ")
            if name in seen or not (
                (name in _PASS and status == "ok")
                or (
                    name == _IGNORE
                    and (status == "ignored" or status.startswith("ignored, "))
                )
            ):
                raise ValueError("unexpected disk test result")
            seen.add(name)
    if phase != len(_PHASES):
        raise ValueError("incomplete driver phases")
    return dict(
        tests=len(_PASS), restores=restores, phases=list(_PHASES), compiled=["disk.rs"]
    )
