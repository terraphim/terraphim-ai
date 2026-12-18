"""Offline source admission for the pinned terraphim-core native-ci workflow."""

import os
from pathlib import Path
import shutil
import subprocess
import tempfile

REVISION = "adc65e679d62120e7b50a27764cce532ec9ad996"


def _checkout(repo, work, env):
    # Copy just this commit, its trees and blobs. No clone transport, checkout
    # hooks, shared index, worktree registration or inherited object alternates.
    def git(directory, *args, data=b""):
        return subprocess.check_output(
            ["/usr/bin/git", *args],
            cwd=directory,
            env=env,
            input=data,
            stderr=subprocess.PIPE,
            timeout=30,
        )

    root = git(repo, "rev-parse", "--verify", REVISION + "^{tree}")
    objects = git(repo, "ls-tree", "-rt", "--format=%(objectname)", REVISION)
    pack = git(
        repo,
        "pack-objects",
        "--stdout",
        data=REVISION.encode() + b"\n" + root + objects,
    )
    work.mkdir()
    git(work, "init", "--quiet", "--template=")
    git(work, "index-pack", "--stdin", data=pack)
    # Parents are intentionally absent. The provenance checks still require the
    # actual commit object and an exact clean HEAD, not just a reconstructed tree.
    (work / ".git/shallow").write_text(REVISION + "\n")
    git(work, "checkout", "--quiet", "--detach", REVISION)


def stage(repo: Path, dest: Path) -> None:
    """Verify both native-ci provenance gates and export to a new directory."""
    repo = repo.resolve(strict=True)
    if os.path.lexists(dest):
        raise FileExistsError(dest)
    if dest.resolve().is_relative_to(repo):
        raise ValueError("export must be outside the source repository")
    with tempfile.TemporaryDirectory(dir=dest.parent.resolve(strict=True)) as folder:
        work = Path(folder) / "checkout"
        env = dict(
            PATH="/usr/bin:/bin",
            HOME=folder,
            TMPDIR=folder,
            LC_ALL="C",
            GITHUB_SHA=REVISION,
            GIT_CONFIG_NOSYSTEM="1",
            GIT_CONFIG_GLOBAL=os.devnull,
            GIT_ATTR_NOSYSTEM="1",
            GIT_NO_LAZY_FETCH="1",
            GIT_NO_REPLACE_OBJECTS="1",
            GIT_ALLOW_PROTOCOL="",
            GIT_TERMINAL_PROMPT="0",
        )
        _checkout(repo, work, env)
        for command in (
            ["bash", "scripts/verify-source-provenance.sh", REVISION],
            ["bash", "scripts/validate-source-provenance.sh"],
        ):
            subprocess.run(
                command,
                cwd=work,
                env=env,
                check=True,
                timeout=30,
                stdin=subprocess.DEVNULL,
            )
        # Export from the verified index, not the filesystem: even ignored files
        # produced by a gate must not be included in the transferred project.
        dest.mkdir(mode=0o700)
        try:
            subprocess.run(
                [
                    "/usr/bin/git",
                    "checkout-index",
                    "--all",
                    f"--prefix={dest.resolve()}/",
                ],
                cwd=work,
                env=env,
                check=True,
                timeout=30,
                stdin=subprocess.DEVNULL,
                umask=0o022,
            )
        except BaseException:
            shutil.rmtree(dest)
            raise
