"""Disk-only ACP replay admission. No build, RAM dump or parallel VM here."""

from contextlib import ExitStack, contextmanager
import time

from checkpoint_preflight import GiB, admit, status_lock
from kg_base import require
from kg_compare import usage
from kg_shared_runner import LOCK

# Full divergence of one 3 GiB clone + 32 MiB input + 16 MiB serial log
# leaves 976 MiB for filesystem overhead and small control files.
PEAK = 4 * GiB


def check(baseline, current):
    admit(current, PEAK, baseline)
    require(baseline.free - current.free <= PEAK, "ACP growth limit")


@contextmanager
def replay_lock(wait_seconds=30):
    require(0 < wait_seconds <= 30, "invalid wait")
    deadline = time.monotonic() + wait_seconds
    with ExitStack() as stack:
        while True:
            require(LOCK.is_file(), "missing checkpoint lock")
            try:
                stack.enter_context(status_lock(LOCK))
                break
            except BlockingIOError:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise
                time.sleep(min(remaining, 0.5))
        baseline = usage()
        check(baseline, baseline)
        yield
        check(baseline, usage())
