"""GET-only comparison of pinned Zed native and Firecracker shadow assignments."""

import argparse
import hashlib
import json
import math
from pathlib import Path
import sys
from uuid import UUID

from catalog_pair import Pair, PUBLIC as COMMON_PUBLIC, messages, native_counts, unique
from kg_base import require
from kg_shadow import expect, reader
from small_suite import ANSI
from zed_source import REVISION
import zed_suite
import zed_trial

REPO = "terraphim/zed-terraphim"
REF = "refs/heads/task/zed-fc-shadow"
LABEL = "terraphim-zed-shadow"
STEP = "python3 -B -s zed_trial.py"
SHADOW_NAME = "Verify pinned source and run offline Zed CI"
NAMES = tuple("Run " + command for command in zed_suite.STEPS)
PUBLIC = COMMON_PUBLIC | {"doctests", "python_tests", "wasm_bytes", "wasm_sha256"}
INVENTORY = dict(
    tests=75,
    ignored=0,
    doctests=0,
    python_tests=34,
    wasm_bytes=357893,
    digest="26c1e449d9ce04ac08b7c4908f45d910fd5c0b07a0dcd4f9a7f65307678700f4",
)


class ZedPair(Pair):
    def select(self, layer, auto_sha):
        require(
            layer is False and auto_sha is None,
            "only the pinned Zed workflow is allowed",
        )
        return self

    def verify_logs(self, native_log, shadow_log, guest_log, shadow):
        counts = native_counts(ANSI.sub("", row) for row in messages(native_log))
        text = guest_log.replace("\r\n", "\n")
        proof = zed_trial.evidence(text, False)
        expect(proof, build_events=0, wasm_sha256=zed_trial.WASM)
        digest = hashlib.sha256(native_log.encode("utf-8")).hexdigest()
        inv = zed_suite.compare(native_log, text, expected_sha256=digest)
        expect(inv, **INVENTORY)
        result = self.shadow_result(shadow_log, shadow, proof, inv)
        return dict(
            guest=result,
            inventory=inv,
            native_log_sha256=digest,
            native_build_events=counts,
        )

    def shadow_result(self, shadow_log, shadow, proof, inv):
        rows = list(messages(shadow_log))
        marker = "ZED_RESULT "
        require(
            len(rows) == 2
            and rows[0] == f"[Success] {self.step} (exit Some(0))"
            and rows[1].startswith(marker),
            "wrong Zed shadow exit or result",
        )
        result = json.loads(rows[1].removeprefix(marker), object_pairs_hook=unique)
        require(
            isinstance(result, dict) and set(result) == PUBLIC,
            "invalid ZED_RESULT schema",
        )
        expect(
            result,
            run=str(shadow["run"]),
            sha=self.revision,
            boot=proof["boot"],
            wasm_sha256=proof["wasm_sha256"],
            build_events=proof["build_events"],
            **inv,
        )
        seconds = result["seconds"]
        times = [float(t) for _, t in proof["phases"]]
        require(
            str(UUID(result["boot"])) == result["boot"]
            and type(seconds) in (float, int)
            and math.isfinite(seconds)
            and 0 < seconds <= 600
            and seconds <= shadow["job_seconds"] + 2
            and times == sorted(times)
            and 0 <= times[0] <= times[-1] <= seconds,
            "invalid Zed boot or duration",
        )
        return result


PAIR = ZedPair(
    "zed",
    REPO,
    REVISION,
    REF,
    STEP,
    LABEL,
    SHADOW_NAME,
    NAMES,
    INVENTORY["tests"],
    INVENTORY["digest"],
    native_workflow="ci",
)
observe, assignment, verify_logs = PAIR.observe, PAIR.assignment, PAIR.verify_logs


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    for key in ("native_run", "shadow_run", "shadow_runner"):
        parser.add_argument(key, type=int)
    parser.add_argument("guest_log", type=Path)
    parser.add_argument("--native-runner", type=int, default=31)
    args = parser.parse_args()
    try:
        with args.guest_log.open("rb") as file:
            raw = file.read((16 << 20) + 1)
        require(0 < len(raw) <= 16 << 20, "invalid guest log size")
        report = observe(
            reader(repo=REPO),
            args.native_run,
            args.shadow_run,
            args.shadow_runner,
            raw.decode(),
            native_runner=args.native_runner,
        )
    except Exception:
        print("Zed pair evidence unavailable or invalid", file=sys.stderr)
        return 1
    print(json.dumps(report, sort_keys=True, allow_nan=False))
    return 0


if __name__ == "__main__":
    sys.exit(main())
