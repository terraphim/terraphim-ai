"""Operator-only mbx inputs and phase accounting for the KG binary disk trial."""

import json
from pathlib import Path
import re
from kg_base import HOME, require, sha
from kg_mbx_trial import MBX, MBX_SHA

# Install only the missing library and the exact mbx/shim used by the native trial.
FILES = (
    (MBX, "/mbx", MBX_SHA),
    (
        HOME / ".local/share/mbx/bin/cargo",
        "/shim/cargo",
        "9cfafb636d06f397aa5c48a68ac7755865d424f7acafe075e6fce3bcaa723843",
    ),
    (
        Path("/usr/lib/libutil.so.1"),
        "/usr/lib/libutil.so.1",
        "8c2cbf01f52acb42478b9ab10506af9878b7e8d47aefacc8896bb5b37384c222",
    ),
)

PRELUDE = """
# Do not adopt or relocate the precompiled dependency target.
export CARGO_TARGET_DIR=/work/project/target
# This private 4 GiB disk is discarded at exit. Default free-space GC
# otherwise evicts just-built cache entries before the pre-test checkpoint.
export MBX_GC_AUTO=false
export HOME=/work/mbx-home MBX_RESTORE_HARDLINK=false
export XDG_CACHE_HOME=$HOME/.cache XDG_CONFIG_HOME=$HOME/.config
export XDG_DATA_HOME=$HOME/.local/share XDG_STATE_HOME=$HOME/.local/state
cargo() {
    MBX_CARGO_SHIM_MODE=1 MBX_CARGO_SHIM_PATH=/shim/cargo /mbx "$@"
    [[ -d $CARGO_TARGET_DIR && ! -L $CARGO_TARGET_DIR ]]
}
cache_stats() {
    echo KG_MBX_BEGIN
    /mbx stats --json
    echo KG_MBX_END
}
"""
IMPORT = """if [[ -b /dev/vdd ]]; then
                [[ ! -e $HOME && ! -e /work/marker ]]
                mount -t ext4 -o ro,noload /dev/vdd /tmp
                cp -R /tmp/mbx-home /work/
                umount /tmp
                echo KG_CACHE_IMPORTED
            fi"""


def install(cwd, trial, script, debug):
    debug(cwd, trial, "mkdir /shim", True)
    for i, (src, dest, digest) in enumerate(FILES):
        require(sha(src) == digest, "diagnostic input drift")
        debug(cwd, trial, f"write {src} {dest}", True)
        debug(cwd, trial, f"set_inode_field {dest} mode 0100755", True)
        debug(cwd, trial, f"dump {dest} readback-{i}")
        require(sha(cwd / f"readback-{i}") == digest, "diagnostic readback mismatch")
    return PRELUDE + script.replace(
        "        build)\n", "        build)\n            " + IMPORT + "\n"
    ).replace(
        "            echo compiled >",
        "            cache_stats\n            echo compiled >",
    ).replace(
        "            echo KG_CHECK_OK 3",
        "            cache_stats\n            echo KG_CHECK_OK 3",
    )


def cache_counts(log, imported, *, baseline=False):
    lines = "\n".join(
        line.removeprefix("KG_SERIAL ")
        for line in log.splitlines()
        if line.startswith("KG_SERIAL ")
    )
    require(
        lines.splitlines().count("KG_CACHE_IMPORTED") == int(imported),
        "cache transfer mismatch",
    )
    rows = re.findall(r"^KG_MBX_BEGIN\n(.*?)\nKG_MBX_END$", lines, re.M | re.S)
    require(len(rows) == 2 + int(baseline), "missing mbx statistics")
    counts = []
    for row in rows:
        data = json.loads(row)
        require(data["cache"]["managed_targets"] == 0, "mbx adopted target")
        require(
            data["savings"]["automatically_pruned_bytes"] == 0, "guest cache pruned"
        )
        stats = data["savings"]["compilations"]
        counters = {k: stats[k] for k in ("hits", "misses", "bypasses", "unconsulted")}
        require(
            all(type(n) is int and n >= 0 for n in counters.values()),
            "invalid cache statistics",
        )
        counts.append(counters)
    return counts


def drive_metrics(folder, log, imported=False):
    """Sum interval counters (including periodic flushes), not the aggregate twice."""
    drives = {f"block_d{i}" for i in range(4 if imported else 3)}
    path = folder / "metrics.jsonl"
    require(path.stat().st_size <= 4 << 20, "excessive metrics")
    raw = path.read_bytes()
    rows = [line for line in log.splitlines() if line.startswith("KG_METRICS")]
    start = 0
    phases = {}
    for name, row in zip(("boot", "build", "resume", "test"), rows, strict=True):
        match = re.fullmatch(rf"KG_METRICS {name} ([0-9]{{1,8}})", row)
        require(match, "missing metrics marker")
        end = int(match[1])
        require(
            start < end <= len(raw) and raw[end - 1] == 10, "invalid metric boundary"
        )
        block = {}
        for line in raw[start:end].splitlines():
            sample = json.loads(line)
            for key, values in sample.items():
                if key.startswith("block"):
                    item = block.setdefault(key, {"read_bytes": 0, "write_bytes": 0})
                    for counter in item:
                        value = values[counter]
                        require(type(value) is int and value >= 0, "invalid IO counter")
                        item[counter] += value
        require(set(block) == drives | {"block"}, "unexpected block devices")
        for key, total in block["block"].items():
            require(
                sum(block[d][key] for d in drives) == total,
                "inconsistent block counters",
            )
        require(
            all(block[d]["write_bytes"] == 0 for d in drives if d != "block_d1"),
            "read-only disk write",
        )
        phases[name] = block
        start = end
    return phases
