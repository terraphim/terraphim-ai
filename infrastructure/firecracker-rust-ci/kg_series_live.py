"""Reconcile the R4 ledger with Gitea. No dispatch, retry or status writes."""

import json
from http.client import HTTPException
import sys

from kg_full import PINS
from kg_full_verify import observe
from kg_series import summarize
from kg_shadow import reader

# Actual sequential IDs from exclusive dispatch receipts; 57583 is the B push.
RUNS = (*range(57573, 57583), *range(57584, 57594))
EXTRA = "integration:tests/basic.rs::reports_unknown_command_in_deny_list"


def reconcile(get):
    a = observe(get, 57561, "native", "clean", pin="a")["cases"]
    b = observe(get, 57583, "native", "clean", pin="b")["cases"]
    if b != sorted([*a, EXTRA]):
        raise ValueError("unexpected change to push inventory")
    records = []
    for i, run in enumerate(RUNS):
        pin = "a" if i < 10 else "b"
        backend = "native" if i % 4 in (0, 3) else "firecracker"
        row = observe(get, run, backend, "clean", pin=pin)
        if row["cases"] != (a if pin == "a" else b):
            raise ValueError(f"dispatch {run} disagrees with native push")
        records.append(dict(row, pair=i // 2 + 1))
    summarize(records, PINS["a"][1], PINS["b"][1])
    return records


if __name__ == "__main__":
    try:
        print(json.dumps(reconcile(reader()), sort_keys=True))
    except (
        HTTPException,
        OSError,
        ValueError,
        KeyError,
        TypeError,
        AttributeError,
        OverflowError,
        RecursionError,
    ):
        sys.exit("R4 evidence unavailable or invalid")
