"""Summarize ten ordered KG pairs from sanitized, verified Gitea observations."""

import argparse
import json
import re
from collections import defaultdict
from datetime import datetime
from math import ceil
from pathlib import Path
from statistics import median

BACKENDS = ("native", "firecracker")
FIELDS = set(
    "run job runner sha lock backend control conclusion tests cases created_at "
    "started_at completed_at elapsed_ms pair".split()
)


def _timestamp(value):
    if not isinstance(value, str) or not re.fullmatch(
        r"[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}(?:\.[0-9]{1,6})?Z",
        value,
    ):
        raise ValueError("expected UTC timestamp ending in Z")
    fmt = "%Y-%m-%dT%H:%M:%S" + (".%fZ" if "." in value else "Z")
    return datetime.strptime(value, fmt)


def _validate(row, index, sha):
    if not isinstance(row, dict) or row.keys() != FIELDS:
        raise ValueError("unexpected record fields")
    for field in ("run", "job", "runner", "tests", "elapsed_ms", "pair"):
        if type(row[field]) is not int or row[field] <= 0:
            raise ValueError(f"expected positive integer {field}")
    pair = index // 2 + 1
    order = BACKENDS if pair % 2 else BACKENDS[::-1]
    if row["pair"] != pair or row["backend"] != order[index % 2] or row["sha"] != sha:
        raise ValueError("unexpected pair, backend or revision")
    if (
        row["runner"] != 50
        or row["control"] != "clean"
        or row["conclusion"] != "success"
    ):
        raise ValueError("expected clean success on runner 50")
    if not isinstance(row["lock"], str) or not re.fullmatch(
        "[0-9a-f]{64}", row["lock"]
    ):
        raise ValueError("expected SHA-256 lock digest")
    cases = row["cases"]
    if (
        not isinstance(cases, list)
        or len(cases) != row["tests"]
        or not all(isinstance(case, str) and case.strip() for case in cases)
        or cases != sorted(set(cases))
    ):
        raise ValueError("expected matching count and sorted unique cases")


def _stats(values):
    rank = ceil(0.95 * len(values))
    return dict(median=median(values), p95=sorted(values)[rank - 1])


def summarize(records, sha_a, sha_b):
    """Validate the complete series before returning per-backend medians and p95s."""
    if sha_a == sha_b or not all(
        isinstance(sha, str) and re.fullmatch("[0-9a-f]{40}", sha)
        for sha in (sha_a, sha_b)
    ):
        raise ValueError("expected two distinct approved full SHAs")
    if not isinstance(records, list) or len(records) != 20:
        raise ValueError("expected exactly 20 records")
    runs, jobs = set(), set()
    cases = {}
    previous_end = None
    samples = {name: defaultdict(list) for name in BACKENDS}
    for index, row in enumerate(records):
        sha = sha_a if index < 10 else sha_b
        try:
            _validate(row, index, sha)
            if row["run"] in runs or row["job"] in jobs:
                raise ValueError("duplicate run or job")
            runs.add(row["run"])
            jobs.add(row["job"])
            if row["lock"] != records[0]["lock"]:
                raise ValueError("lock changed")
            if cases.setdefault(sha, row["cases"]) != row["cases"]:
                raise ValueError("cases changed within revision")
            created = _timestamp(row["created_at"])
            start = _timestamp(row["started_at"])
            end = _timestamp(row["completed_at"])
            if not created <= start <= end or (previous_end and previous_end > created):
                raise ValueError("overlapping or unordered timestamps")
            if row["elapsed_ms"] > ((end - start).total_seconds() + 2) * 1000:
                raise ValueError("workload exceeds provider job window")
            previous_end = end
        except ValueError as error:
            raise ValueError(f"record {index + 1}: {error}") from error
        metrics = samples[row["backend"]]
        metrics["queue_seconds"].append((start - created).total_seconds())
        metrics["provider_job_seconds"].append((end - start).total_seconds())
        metrics["end_to_end_seconds"].append((end - created).total_seconds())
        metrics["elapsed_ms"].append(row["elapsed_ms"])
    return {
        backend: {name: _stats(values) for name, values in metrics.items()}
        for backend, metrics in samples.items()
    }


def _unique_fields(pairs):
    obj = dict(pairs)
    if len(obj) != len(pairs):
        raise ValueError("duplicate JSON field")
    return obj


def main():
    """Read one local JSON file and print only the validated summary to stdout."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("records", type=Path)
    parser.add_argument("sha_a", help="approved SHA for pairs 1-5")
    parser.add_argument("sha_b", help="approved SHA for pairs 6-10")
    args = parser.parse_args()
    try:
        with args.records.open(encoding="utf-8") as source:
            records = json.load(source, object_pairs_hook=_unique_fields)
        result = summarize(records, args.sha_a, args.sha_b)
    except (OSError, ValueError, OverflowError, RecursionError) as error:
        parser.error(str(error))
    print(json.dumps(result, sort_keys=True))


if __name__ == "__main__":
    main()
