"""Guest block-device read windows for the pinned full KG test, not process I/O."""

import re

from kg_suite import suite

_DEVICES = ("vda", "vdb", "vdc")
_DOCS = {"terraphim_codebase_eval", "terraphim_kg_agents", "terraphim_kg_linter"}
_TEST = "            cargo test --workspace --no-fail-fast\n"

# Read one diskstats snapshot per boundary with Bash builtins. Field 6 is
# sectors read (512 bytes regardless of logical block size). Ignore partitions.
_COMMON = r"""kg_snapshot() {
    local table major minor dev ios merges sectors rest
    local -A values=()
    table=$(</proc/diskstats) || return 1
    while read -r major minor dev ios merges sectors rest; do
        case $dev in vda|vdb|vdc)
            [[ $sectors =~ ^[0-9]+$ && ! ${values[$dev]+seen} ]] || return 1
            values[$dev]=$sectors ;;
        esac
    done <<< "$table"
    [[ ${#values[@]} == 3 ]] || return 1
    KG_SECTORS="${values[vda]} ${values[vdb]} ${values[vdc]}"
}
kg_record() {
    printf 'KG_TEST_READ %s %s %s %s\n' "$1" "$2" "$3" "$KG_SECTORS" >> /tmp/kg-test-reads
}
"""
_WRAP = r"""#!/bin/bash
set -eu
source /kg-read-common
case ${0##*/} in
    kg-read-runner)
        # Some Cargo/rustdoc versions forward the runner to doctest children.
        # They belong to the enclosing rustdoc window, not the five harnesses.
        if [[ ${KG_INSIDE_RUSTDOC:-} == 1 ]]; then exec "$@"; fi
        kind=harness; name=${1##*/} ;;
    kg-read-rustdoc)
        args=("$@"); test_arg=0; name=''
        for ((i=0; i<${#args[@]}; i++)); do
            case ${args[i]} in
                --test) test_arg=1 ;;
                --crate-name) name=${args[i+1]} ;;
                --crate-name=*) name=${args[i]#*=} ;;
            esac
        done
        if (( ! test_arg )); then exec /rust/bin/rustdoc "$@"; fi
        kind=rustdoc; export KG_INSIDE_RUSTDOC=1
        set -- /rust/bin/rustdoc "$@" ;;
    *) exit 64 ;;
esac
[[ $name =~ ^[a-zA-Z0-9_-]+$ ]]
kg_snapshot
before=$KG_SECTORS
rc=0
"$@" || rc=$?
# Do not let instrumentation mask a failed harness or doctest.
if (( rc != 0 )); then exit "$rc"; fi
kg_snapshot
kg_record "$kind" "$name" "$before"
"""


def install(cwd, trial, script, debug):
    """Install verified wrappers in the caller's disposable root clone only."""
    if script.count(_TEST) != 1 or _TEST not in script.partition("        test)\n")[2]:
        raise ValueError("unexpected KG test phase")
    for name, body in (
        ("kg-read-common", _COMMON),
        ("kg-read-runner", _WRAP),
        ("kg-read-rustdoc", _WRAP),
    ):
        with (cwd / name).open("x") as file:
            file.write(body)
        debug(cwd, trial, f"write {name} /{name}", True)
        debug(cwd, trial, f"set_inode_field /{name} mode 0100755", True)
        debug(cwd, trial, f"dump /{name} {name}.check")
        if (cwd / f"{name}.check").read_bytes() != body.encode():
            raise ValueError("guest wrapper readback mismatch")
    return script.replace(
        _TEST,
        """            source /kg-read-common
            export CARGO_TARGET_X86_64_UNKNOWN_LINUX_GNU_RUNNER=/kg-read-runner
            export RUSTDOC=/kg-read-rustdoc
            : > /tmp/kg-test-reads
            kg_snapshot
            kg_test_start=$KG_SECTORS
"""
        + _TEST
        + """            kg_snapshot
            kg_record cargo test "$kg_test_start"
            while IFS= read -r row; do printf '%s\\n' "$row"; done < /tmp/kg-test-reads
""",
    )


def measure(log, executables):
    """Return byte deltas keyed by device for Cargo, five harnesses and three rustdocs.

    Windows are device-wide and inclusive: do not add Cargo to its children.
    """
    suite(log)  # Independent evidence that the real tests and doctest completed.
    return read_windows(log, executables)


def read_windows(log, executables):
    exes = list(executables)
    if (
        len(exes) != 5
        or len(set(exes)) != 5
        or not all(re.fullmatch(r"[\w-]+-[a-f0-9]+", e) for e in exes)
    ):
        raise ValueError("invalid harness inventory")
    expected = (
        {("harness", e) for e in exes}
        | {("rustdoc", d) for d in _DOCS}
        | {("cargo", "test")}
    )
    windows = {}
    for row in log.splitlines():
        if not row.startswith("KG_SERIAL KG_TEST_READ"):
            continue
        fields = row.split()
        key = tuple(fields[2:4])
        if (
            len(fields) != 10
            or fields[1] != "KG_TEST_READ"
            or key not in expected
            or key in windows
            or not all(re.fullmatch(r"[0-9]{1,20}", n) for n in fields[4:])
        ):
            raise ValueError("invalid guest read window")
        windows[key] = tuple(map(int, fields[4:]))
    if windows.keys() != expected or next(reversed(windows)) != ("cargo", "test"):
        raise ValueError("incomplete guest read coverage")
    outer = windows["cargo", "test"]
    result = {"harness": {}, "rustdoc": {}}
    previous = outer[:3]
    for (kind, name), counts in windows.items():
        if kind != "cargo":
            if any(
                start < end for start, end in zip(counts[:3], previous, strict=True)
            ):
                raise ValueError("overlapping test read windows")
            previous = counts[3:]
        values = {}
        for i, device in enumerate(_DEVICES):
            if not outer[i] <= counts[i] <= counts[i + 3] <= outer[i + 3] < 2**64:
                raise ValueError("inconsistent diskstats boundaries")
            values[device] = (counts[i + 3] - counts[i]) * 512
        if kind == "cargo":
            result["cargo"] = values
        else:
            result[kind][name] = values
    return result
