"""Stage locked KG dependencies for Cargo directory-source use inside the offline guest."""

import hashlib
import hmac
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import tarfile
import tempfile
import tomllib


REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
WEBPKI = "https://github.com/rustls/webpki.git"
TAG = "v/0.103.12"
COMMIT = "27131d476e2b68a537e629d6d012bef8dad6efd3"
GIT_SOURCE = f"git+{WEBPKI}?tag=v%2F0.103.12#{COMMIT}"


def _download(name, filename, out):
    # Direct public TLS only: no proxies, redirects, netrc, or Cargo credentials.
    conn = http.client.HTTPSConnection("static.crates.io", timeout=60)
    try:
        conn.request("GET", f"/crates/{name}/{filename}")
        response = conn.getresponse()
        if response.status != 200:
            raise ValueError(f"download failed for {filename}: HTTP {response.status}")
        total = 0
        while chunk := response.read(1 << 20):
            total += len(chunk)
            if total > 128 << 20:
                raise ValueError(f"oversized archive: {filename}")
            out.write(chunk)
    finally:
        conn.close()


def _unpack(stream, target, checksum):
    files = {}
    with tarfile.open(fileobj=stream, mode="r|*") as archive:
        for entry in archive:
            parts = entry.name.split("/")
            if parts[0] != target.name or any(
                part in ("", ".", "..", ".git", ".cargo-checksum.json") or "\\" in part
                for part in parts
            ):
                raise ValueError(f"invalid archive path in {target.name}")
            path = target.joinpath(*parts[1:])
            if entry.isdir():
                path.mkdir(parents=True, exist_ok=True)
                continue
            if not entry.isfile() or len(parts) == 1:
                raise ValueError(f"unsupported archive entry in {target.name}")
            path.parent.mkdir(parents=True, exist_ok=True)
            digest = hashlib.sha256()
            with archive.extractfile(entry) as src, path.open("xb") as dst:
                while chunk := src.read(1 << 20):
                    digest.update(chunk)
                    dst.write(chunk)
            if entry.mode & 0o111:
                path.chmod(0o755)
            files["/".join(parts[1:])] = digest.hexdigest()
    manifest = tomllib.loads((target / "Cargo.toml").read_text(encoding="utf-8"))[
        "package"
    ]
    if f"{manifest['name']}-{manifest['version']}" != target.name:
        raise ValueError(f"package identity mismatch: {target.name}")
    (target / ".cargo-checksum.json").write_text(
        json.dumps({"files": files, "package": checksum}, sort_keys=True),
        encoding="utf-8",
    )


def _registry(home, target, name, checksum):
    if not re.fullmatch(r"[0-9a-f]{64}", checksum):
        raise ValueError(f"invalid lock checksum: {target.name}")
    filename = target.name + ".crate"
    archives = sorted((home / "registry/cache").glob(f"*/{filename}"))
    # Extract the same private bytes that were hashed, even if the cache changes.
    with tempfile.TemporaryFile(dir=target.parent.parent) as tmp:
        for archive in archives:
            with archive.open("rb") as src:
                if not hmac.compare_digest(
                    hashlib.file_digest(src, "sha256").hexdigest(), checksum
                ):
                    continue
                src.seek(0)
                shutil.copyfileobj(src, tmp)
                break
        else:
            if archives:
                raise ValueError(f"archive checksum mismatch: {target.name}")
            _download(name, filename, tmp)
        tmp.seek(0)
        if not hmac.compare_digest(
            hashlib.file_digest(tmp, "sha256").hexdigest(), checksum
        ):
            raise ValueError(f"archive checksum mismatch: {target.name}")
        tmp.seek(0)
        _unpack(tmp, target, checksum)


def _webpki(home, target):
    env = {
        "PATH": "/usr/bin:/bin",
        "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": os.devnull,
        "GIT_ALLOW_PROTOCOL": "",
        "GIT_NO_REPLACE_OBJECTS": "1",
        "GIT_NO_LAZY_FETCH": "1",
    }
    for db in sorted((home / "git/db").glob("webpki-*")):
        git = ["git", "--git-dir", str(db.resolve())]
        if subprocess.run(
            git + ["cat-file", "-e", COMMIT + "^{commit}"],
            env=env,
            stderr=subprocess.DEVNULL,
        ).returncode:
            continue
        with tempfile.TemporaryFile(dir=target.parent.parent) as tmp:
            subprocess.run(
                git + ["archive", "--format=tar", f"--prefix={target.name}/", COMMIT],
                env=env,
                stdout=tmp,
                check=True,
            )
            tmp.seek(0)
            _unpack(tmp, target, None)
        return
    raise ValueError("pinned webpki commit missing from local Cargo git database")


def vendor(project: Path, dest: Path) -> None:
    """Create new dest/{vendor,config.toml}; mount vendor at /work/vendor in the guest.

    Reads project/Cargo.lock and CARGO_HOME (default ~/.cargo) archives/objects only.
    Missing crates.io archives are downloaded, but the host cache is never populated.
    """
    packages = tomllib.loads((project / "Cargo.lock").read_text(encoding="utf-8"))[
        "package"
    ]
    home = Path(os.environ.get("CARGO_HOME", Path.home() / ".cargo"))
    dest.mkdir(mode=0o700)  # Never reuse or remove a pre-existing destination.
    try:
        tree = dest / "vendor"
        tree.mkdir()
        config = '[source.crates-io]\nreplace-with = "vendored"\n'
        for pkg in packages:
            source = pkg.get("source")
            if source is None:  # workspace/path package supplied by the project
                continue
            name, version = pkg["name"], pkg["version"]
            if not re.fullmatch(r"[A-Za-z0-9_-]+", name) or not re.fullmatch(
                r"[0-9][A-Za-z0-9.+-]*", version
            ):
                raise ValueError("unsafe package identity")
            target = tree / f"{name}-{version}"
            target.mkdir()
            if source == REGISTRY:
                _registry(home, target, name, pkg["checksum"])
            elif source == GIT_SOURCE and (name, version) == (
                "rustls-webpki",
                "0.103.12",
            ):
                _webpki(home, target)
                config += f'\n[source.webpki]\ngit = "{WEBPKI}"\ntag = "{TAG}"\nreplace-with = "vendored"\n'
            else:
                raise ValueError(f"unsupported locked source for {name}")
        config += (
            '\n[source.vendored]\ndirectory = "/work/vendor"\n\n[net]\noffline = true\n'
        )
        (dest / "config.toml").write_text(config, encoding="utf-8")
    except BaseException:
        shutil.rmtree(dest)
        raise
