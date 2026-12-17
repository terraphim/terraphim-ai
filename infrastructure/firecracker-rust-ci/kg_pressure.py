"""Read-only Linux cgroup v2 metrics for the calling process's unit."""

from os.path import samestat
from pathlib import Path
from time import monotonic_ns


_COUNTERS = (
    "usage_usec",
    "nr_throttled",
    "throttled_usec",
    "cpu_some_usec",
    "io_some_usec",
    "host_cpu_some_usec",
    "host_io_some_usec",
    "io_rbytes",
    "io_wbytes",
)


def _group():
    # Unified hierarchy, as mounted on the Linux profiling host.
    for line in Path("/proc/self/cgroup").read_text().splitlines():
        if line.startswith("0::/"):
            relative = Path(line[4:])
            if relative.is_absolute() or ".." in relative.parts:
                raise ValueError("cgroup outside the visible hierarchy")
            return Path("/sys/fs/cgroup") / relative
    raise ValueError("no unified cgroup v2 membership")


def _some(path):
    for line in path.read_text().splitlines():
        fields = line.split()
        if fields and fields[0] == "some":
            return int(dict(item.split("=", 1) for item in fields[1:])["total"])
    raise ValueError(f"missing PSI some line: {path}")


def sample() -> dict:
    """Snapshot counters; absent optional io.stat is represented by None."""
    group = _group()
    identity = group.stat()
    cpu = dict(line.split() for line in (group / "cpu.stat").read_text().splitlines())
    result = {
        key: int(cpu[key]) for key in ("usage_usec", "nr_throttled", "throttled_usec")
    }
    for resource in ("cpu", "io"):
        result[f"{resource}_some_usec"] = _some(group / f"{resource}.pressure")
        result[f"host_{resource}_some_usec"] = _some(Path("/proc/pressure") / resource)

    rbytes = wbytes = 0
    try:
        io_lines = (group / "io.stat").read_text().splitlines()
    except FileNotFoundError:
        io_lines = ()
        rbytes = wbytes = None
    for line in io_lines:
        fields = line.split()
        if len(fields) <= 1:  # No accounting for this device yet.
            continue
        values = dict(item.split("=", 1) for item in fields[1:])
        rbytes += int(values["rbytes"])
        wbytes += int(values["wbytes"])
    result.update(
        io_rbytes=rbytes,
        io_wbytes=wbytes,
        memory_peak_bytes=int((group / "memory.peak").read_text()),
        cgroup_id=f"{identity.st_dev}:{identity.st_ino}",
        monotonic_us=monotonic_ns() // 1000,
    )
    if _group() != group or not samestat(identity, group.stat()):
        raise ValueError("cgroup changed during sample")
    return result


def delta(before: dict, after: dict) -> dict:
    """Interval counters and the ending cgroup lifetime memory peak (not a delta)."""
    if before["cgroup_id"] != after["cgroup_id"]:
        raise ValueError("samples belong to different cgroups")
    result = {
        key: None
        if before[key] is None or after[key] is None
        else after[key] - before[key]
        for key in _COUNTERS
    }
    result["elapsed_us"] = after["monotonic_us"] - before["monotonic_us"]
    if any(value is not None and value < 0 for value in result.values()):
        raise ValueError("clock or accounting counter regressed")
    result["memory_peak_bytes"] = after["memory_peak_bytes"]
    return result
