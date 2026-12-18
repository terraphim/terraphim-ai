"""Read-only Linux runner configuration snapshot, not CPU consumption or concurrency."""

from collections import Counter
import json
import os
from pathlib import Path
import re
import sys


RUNNERS = {b"terraphim-gitea": "gitea", b"Runner.Listener": "github"}
FIELDS = {b"CARGO_BUILD_JOBS", b"CARGO_BUILD_BUILD_DIR", b"CARGO_TARGET_DIR", b"PATH"}


def environment(pid):
    with (pid / "environ").open("rb") as stream:
        raw = stream.read((2 << 20) + 1)
    if len(raw) > 2 << 20 or not raw.endswith(b"\0"):
        raise ValueError
    env = {}
    for row in raw.split(b"\0"):
        name, sep, value = row.partition(b"=")
        if sep and name in FIELDS:
            env[name] = value if name not in env else None
    return env


def membership(pid):
    (path,) = [
        line[3:]
        for line in (pid / "cgroup").read_bytes().splitlines()
        if line.startswith(b"0::")
    ]
    if not path.startswith(b"/") or path.startswith(b"//") or b".." in path.split(b"/"):
        raise ValueError
    return Path(os.fsdecode(path[1:]))


def cpu_cap(root, relative):
    # The unified hierarchy root normally has no cpu.max. Missing data below
    # it is not evidence of unlimited CPU. Ancestor quotas may be shared.
    cap = None
    group = root / relative
    while True:
        try:
            quota, period = (group / "cpu.max").read_bytes().split()
        except FileNotFoundError:
            if group == root and (
                relative.parts or (root / "cgroup.controllers").is_file()
            ):
                break
            # A slice can cap all children without delegating CPU control
            # to the leaves. Confirm non-delegation, then walk to that slice.
            if (
                group != root
                and b"cpu" not in (group / "cgroup.controllers").read_bytes().split()
            ):
                group = group.parent
                continue
            raise
        if not period.isdigit() or int(period) <= 0:
            raise ValueError
        if quota != b"max":
            if not quota.isdigit() or int(quota) <= 0:
                raise ValueError
            value = int(quota) / int(period)
            cap = value if cap is None else min(cap, value)
        if group == root:
            break
        group = group.parent
    return "unlimited" if cap is None else str(cap)


def summarize(rows):
    jobs = Counter()
    mbx = Counter()
    executable = Counter()
    for _, _, _, env in rows:
        value = env.get(b"CARGO_BUILD_JOBS") or b""
        if re.fullmatch(rb"[1-9][0-9]{0,8}", value):
            jobs[int(value)] += 1
        path = env.get(b"PATH")
        present = (
            any(p.rstrip(b"/").endswith(b"/mbx/bin") for p in path.split(b":"))
            if path
            else None
        )
        # A shim directory on PATH and an executable named mbx are distinct;
        # neither proves that a workload actually used the cache.
        if not path:
            executable["unknown"] += 1
        else:
            candidates = (
                Path(os.fsdecode(item)) / "mbx"
                for item in path.split(b":")
                if item.startswith(b"/")
            )
            available = any(
                item.is_file() and os.access(item, os.X_OK) for item in candidates
            )
            executable["yes" if available else "no"] += 1
        mbx[{True: "yes", False: "no", None: "unknown"}[present]] += 1
    result = dict(
        runners=len(rows),
        scopes=Counter(scope for _, scope, _, _ in rows),
        cpu_max_cores=Counter(cap for _, _, cap, _ in rows),
        configured_jobs=jobs,
        jobs_unknown=len(rows) - sum(jobs.values()),
        configured_sum=sum(n * count for n, count in jobs.items()),
        mbx_bin_on_path=mbx,
        mbx_executable_on_path=executable,
    )
    for key, field in (
        ("build", b"CARGO_BUILD_BUILD_DIR"),
        ("target", b"CARGO_TARGET_DIR"),
    ):
        values = [env[field] for _, _, _, env in rows if env.get(field)]
        result[key] = dict(distinct=len(set(values)), unknown=len(rows) - len(values))
    return result


def audit(proc=Path("/proc"), cgroup=Path("/sys/fs/cgroup")):
    rows = []
    unreadable = 0
    for pid in proc.iterdir():
        if not pid.name.isdecimal():
            continue
        try:
            kind = RUNNERS.get((pid / "comm").read_bytes().removesuffix(b"\n"))
        except OSError:
            unreadable += 1
            continue
        if not kind:
            continue
        scope = cap = "unknown"
        try:
            path = membership(pid)
            scope = {
                "system.slice": "system",
                "ci.slice": "system",
                "user.slice": "user",
            }.get(next(iter(path.parts), ""), "other")
            cap = cpu_cap(cgroup, path)
        except (OSError, ValueError, OverflowError):
            pass
        try:
            env = environment(pid)
        except (OSError, ValueError):
            env = {}
        rows.append((kind, scope, cap, env))
    cpus = os.cpu_count()
    total = summarize(rows)
    return dict(
        measurement="configured only; not actual usage or concurrent jobs",
        logical_cpus=cpus,
        known_jobs_minus_logical_cpus=total["configured_sum"] - cpus if cpus else None,
        unreadable_comm=unreadable,
        total=total,
        **{
            kind: summarize([r for r in rows if r[0] == kind])
            for kind in RUNNERS.values()
        },
    )


if __name__ == "__main__":
    try:
        if sys.platform != "linux":
            raise OSError
        print(json.dumps(audit(), sort_keys=True, allow_nan=False))
    except (OSError, ValueError):
        print('{"error":"Linux fleet snapshot unavailable"}')
        sys.exit(1)
