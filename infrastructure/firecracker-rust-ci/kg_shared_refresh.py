"""Compare two local KG commits without checkout, dependency resolution or builds."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import subprocess


def _git(repo, *args):
    try:
        return subprocess.check_output(
            ["/usr/bin/git", "--no-replace-objects", f"--git-dir={repo}", *args],
            env={
                "PATH": "/usr/bin",
                "GIT_CONFIG_GLOBAL": os.devnull,
                "GIT_CONFIG_NOSYSTEM": "1",
                "GIT_ALLOW_PROTOCOL": "",
                "GIT_NO_LAZY_FETCH": "1",
                "GIT_TERMINAL_PROMPT": "0",
            },
            stderr=subprocess.DEVNULL,
            timeout=15,
        )
    except (subprocess.CalledProcessError, subprocess.TimeoutExpired) as exc:
        raise ValueError(
            f"local Git {args[0]} failed; check bare repository and objects"
        ) from exc


def _inputs(repo, revision):
    if not isinstance(revision, str) or not re.fullmatch("[0-9a-f]{40}", revision):
        raise ValueError("expected full commit SHA")
    if _git(repo, "cat-file", "-t", revision).strip() != b"commit":
        raise ValueError("expected commit object")
    manifests = {}
    targets = set()
    total = 0
    for entry in _git(repo, "ls-tree", "-rlz", revision).split(b"\0")[:-1]:
        header, raw = entry.split(b"\t", 1)
        mode, kind, oid, size = header.split()
        path = raw.decode("utf-8")
        parts = path.split("/")
        if (
            mode != b"100644"
            or kind != b"blob"
            or any(p in ("", ".", "..", ".git") for p in parts)
        ):
            raise ValueError("unsupported KG source entry")
        total += int(size)
        if total >= 8 << 20:
            raise ValueError("KG source too large")
        if parts[-1] in ("Cargo.toml", "Cargo.lock") or path in (
            ".cargo/config",
            ".cargo/config.toml",
        ):
            blob = _git(repo, "cat-file", "blob", oid.decode("ascii"))
            manifests[path] = hashlib.sha256(blob).hexdigest()
        elif re.fullmatch(r"crates/[^/]+/src/main\.rs", path):
            # seed() creates a stub binary based on presence, not source bytes.
            targets.add(path)
    if "Cargo.toml" not in manifests:
        raise ValueError("missing workspace Cargo.toml")
    return manifests, targets


def _digest(manifests, targets):
    encoded = json.dumps([manifests, sorted(targets)], sort_keys=True).encode()
    return hashlib.sha256(encoded).hexdigest()


def refresh_request(repo, baseline, candidate):
    """Return a JSON-ready drift report, not authorization to reuse or publish layers.

    Supply a local bare Git directory and two full commit SHAs. Digests cover
    repository inputs only: the external operator lock is never inferred here.
    A null per-path digest means the file is absent on that side.
    """
    repo = Path(repo).resolve()
    if _git(repo, "rev-parse", "--is-bare-repository").strip() != b"true":
        raise ValueError("expected a bare repository")
    before, old_targets = _inputs(repo, baseline)
    after, new_targets = _inputs(repo, candidate)
    changes = [
        dict(
            path=path,
            baseline_sha256=before.get(path),
            candidate_sha256=after.get(path),
        )
        for path in sorted(before.keys() | after.keys())
        if before.get(path) != after.get(path)
    ]
    targets = sorted(old_targets ^ new_targets)
    actions = []
    if "Cargo.lock" in after:
        actions.append(
            "Stop: tracked Cargo.lock conflicts with KG's injected operator lock. "
            "Review lock policy before provisioning."
        )
    elif changes or targets:
        actions.extend(
            [
                "Review changed inputs and verify the pinned operator lock against "
                "the candidate; obtain an approved replacement if incompatible.",
                "Stage an isolated dependency generation with warm-full; review "
                "baked audit and layer pins before run-full and native parity checks.",
                "Promote a fresh shared store only after operator approval; "
                "retain the previous generation.",
            ]
        )
    return dict(
        schema="kg-shared-refresh-v1",
        baseline=baseline,
        candidate=candidate,
        baseline_digest=_digest(before, old_targets),
        candidate_digest=_digest(after, new_targets),
        refresh_required=bool(changes or targets),
        tracked_lock_conflict="Cargo.lock" in after,
        changed_manifests=changes,
        changed_seed_targets=targets,
        actions=actions,
    )


def main():
    """Print one report to stdout, or exit nonzero on invalid inputs."""
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("repo", type=Path, help="local bare repository")
    parser.add_argument("baseline", help="approved baseline commit SHA")
    parser.add_argument("candidate", help="candidate commit SHA")
    args = parser.parse_args()
    try:
        report = refresh_request(args.repo, args.baseline, args.candidate)
    except (ValueError, OSError) as exc:
        parser.error(str(exc))
    print(json.dumps(report, sort_keys=True))


if __name__ == "__main__":
    main()
