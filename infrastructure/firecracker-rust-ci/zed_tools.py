"""Provision /work/tools for the networkless Zed guards and packaging tests.

Use PATH=/work/tools/bin:$PATH, PYTHONHOME=/work/tools and
LD_LIBRARY_PATH=/work/tools/lib. The KG root supplies libc and the ELF loader.
"""

import shutil
import subprocess
from pathlib import Path

_BIN = Path("/usr/bin")
_ENV = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}
_COMMANDS = ("python3", "awk", "sort", "wc", "tr", "dirname")

# Resolve the system interpreter's own modules, not the provisioning process's
# imports. Never run repository Python or process site customisations on the host.
_PROBE = """
import argparse, contextlib, datetime, gettext, gzip, hashlib, importlib.util, io
import json, os, pathlib, re, runpy, shutil, site, subprocess, sys, tarfile
import tempfile, traceback, typing, unittest, urllib.error, urllib.request, uuid
print(sys._stdlib_dir)
for module in list(sys.modules.values()):
    path = getattr(module, '__file__', '')
    if path and path.endswith('.so'):
        print(path)
"""
_PACKAGES = (
    "collections",
    "compression",
    "compression/_common",
    "compression/zstd",
    "email",
    "encodings",
    "http",
    "importlib",
    "json",
    "pathlib",
    "re",
    "string",
    "unittest",
    "urllib",
)


def _output(*args):
    return subprocess.check_output(args, env=_ENV, text=True).splitlines()


def _files():
    files = {Path("bin") / name: _BIN / name for name in _COMMANDS}
    root, *extensions = map(Path, _output(_BIN / "python3", "-IBS", "-c", _PROBE))
    if root.parent != Path("/usr/lib") or not root.name.startswith("python3."):
        raise RuntimeError(f"unexpected system stdlib: {root}")
    stdlib = Path("lib") / root.name
    for path in map(Path, extensions):
        if path.parent != root / "lib-dynload":
            raise RuntimeError(f"unexpected Python extension: {path}")
        files[stdlib / "lib-dynload" / path.name] = path

    # ldd follows transitive dependencies. Keep SONAMEs even when the host
    # source is a symlink to a versioned file. Never import the host loader.
    for line in _output(_BIN / "ldd", *files.values()):
        if "=>" not in line:
            continue
        name, _, source = line.split()[:3]
        if name == "libc.so.6" or Path(name).name.startswith("ld-linux"):
            continue
        if Path(name).name != name or Path(source).parent != Path("/usr/lib"):
            raise RuntimeError(f"unresolved or unexpected library: {line}")
        files[Path("lib") / name] = Path(source)

    # Include lazy imports used by unittest, archive handling and codecs, but
    # not site-packages, bytecode caches, development files or unrelated trees.
    for directory in (root, *(root / package for package in _PACKAGES)):
        for path in directory.glob("*.py"):
            files[stdlib / path.relative_to(root)] = path
    return files


def stage(dest: Path) -> None:
    """Populate an absent or empty private staging directory for /work/tools."""
    if dest.is_symlink() or (dest.exists() and any(dest.iterdir())):
        raise ValueError("expected an empty, non-symlink tools directory")
    files = _files()
    dest.mkdir(mode=0o700, parents=True, exist_ok=True)
    for relative, source in sorted(files.items()):
        target = dest / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        with source.open("rb") as src, target.open("xb") as dst:
            shutil.copyfileobj(src, dst)
        target.chmod(0o755 if relative.parent == Path("bin") else 0o644)

    # Native build scripts use cc even when Cargo targets WASI. The KG root
    # supplies GCC but not its linker plugin.
    cc = dest / "bin" / "cc"
    with cc.open("x", encoding="ascii") as script:
        script.write('#!/bin/sh\nexec /usr/bin/cc -fno-use-linker-plugin "$@"\n')
    cc.chmod(0o755)
