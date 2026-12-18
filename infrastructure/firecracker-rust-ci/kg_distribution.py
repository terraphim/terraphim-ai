"""Operator-only KG disks on a dedicated local SeaweedFS Filer, never guest state.

Caller holds the provisioning lock, admits disk space and supplies independent
pins. The Filer must have a single writer: HEAD plus a conditional PUT is not a
server-side lock. No proxies, redirects, discovery, receipts or manifests on wire.
"""

from contextlib import closing, contextmanager
from dataclasses import dataclass
import hashlib
import hmac
from http.client import HTTPConnection
import os
from pathlib import Path
import re
import secrets
import stat

from kg_base import require
from kg_workspace import WORK_MB, layer_proof

MIB = 1 << 20


@dataclass(frozen=True)
class Layer:
    """Trusted immutable layer pin; size in bytes, not a value from HTTP."""

    kind: str
    key: str
    sha256: str
    size: int

    def __post_init__(self):
        require(self.kind in ("root", "deps"), "not an immutable layer")
        for value in (self.key, self.sha256):
            require(
                isinstance(value, str) and re.fullmatch("[0-9a-f]{64}", value),
                "bad pin",
            )
        require(
            type(self.size) is int
            and 0 < self.size <= WORK_MB * MIB
            and not self.size % MIB,
            "invalid layer size",
        )

    @property
    def object_path(self):
        return f"/kg-layers/v1/{self.kind}/{self.key}/{self.sha256}.ext4"


@contextmanager
def _directory(layer, directory):
    require(
        directory.resolve(strict=True) == directory
        and directory.name == f"{layer.kind}-{layer.key}",
        "unexpected layer directory",
    )
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        info = os.fstat(fd)
        require(
            info.st_uid == os.getuid() and stat.S_IMODE(info.st_mode) == 0o700,
            "unsafe layer directory",
        )
        yield fd
    finally:
        os.close(fd)


@contextmanager
def _request(method, layer, body=None):
    headers = {"Accept-Encoding": "identity"}
    if body is not None:
        headers.update(
            {
                "Content-Type": "application/octet-stream",
                "Content-Length": str(layer.size),
                "If-None-Match": "*",
            }
        )
    with closing(HTTPConnection("127.0.0.1", 18888, timeout=30)) as client:
        client.request(method, layer.object_path, body, headers)
        with client.getresponse() as response:
            yield response


def _download(layer, output):
    with _request("GET", layer) as response:
        require(
            response.status == 200
            and response.getheader("Content-Length") == str(layer.size)
            and response.getheader("Transfer-Encoding") is None
            and response.getheader("Content-Encoding") is None,
            "unexpected Filer response",
        )
        digest = hashlib.sha256()
        remaining = layer.size
        while remaining:
            block = response.read(min(MIB, remaining))
            require(block, "truncated layer")
            digest.update(block)
            output.write(block)
            remaining -= len(block)
        require(
            hmac.compare_digest(digest.hexdigest(), layer.sha256),
            "layer SHA-256 mismatch",
        )


def import_layer(layer: Layer, directory: Path) -> Path:
    """Stage only disk.ext4 in an existing private layer directory, never replace it."""
    with _directory(layer, directory) as folder:
        disk = "disk.ext4"
        try:
            os.stat(disk, dir_fd=folder, follow_symlinks=False)
        except FileNotFoundError:
            pass
        else:
            raise FileExistsError(disk)
        temp = f".incoming-{secrets.token_hex(16)}"
        flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW
        fd = os.open(temp, flags, 0o600, dir_fd=folder)
        try:
            with os.fdopen(fd, "wb") as output:
                _download(layer, output)
                output.flush()
                os.fchmod(fd, 0o400)
                os.fsync(fd)
                os.link(
                    temp,
                    disk,
                    src_dir_fd=folder,
                    dst_dir_fd=folder,
                    follow_symlinks=False,
                )
        finally:
            os.unlink(temp, dir_fd=folder)
        os.fsync(folder)
    return directory / disk


def _identity(source):
    info = os.fstat(source.fileno())
    return [info.st_dev, info.st_ino, info.st_size, info.st_ctime_ns]


def publish_layer(layer: Layer, directory: Path, *, proof=None) -> str:
    """Publish disk only. Optional proof MUST come from a trusted local receipt.

    Without a receipt verify the source contents before sending any bytes.
    Return the immutable object path; an existing object is never refreshed.
    """
    with _directory(layer, directory) as folder:
        current = layer_proof(
            directory.parent, layer.kind, layer.key, layer.size // MIB
        )
        require(current["sha256"] == layer.sha256, "untrusted manifest digest")
        require(proof is None or proof == current, "stale layer proof")
        flags = os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK
        with os.fdopen(os.open("disk.ext4", flags, dir_fd=folder), "rb") as source:
            require(_identity(source) == current["identity"], "source replaced")
            if proof is None:
                digest = hashlib.file_digest(source, "sha256").hexdigest()
                require(
                    hmac.compare_digest(digest, layer.sha256), "untrusted source disk"
                )
                source.seek(0)
            with _request("HEAD", layer) as response:
                if response.status == 200:
                    raise FileExistsError(layer.object_path)
                require(response.status == 404, "Filer existence check failed")
            require(_identity(source) == current["identity"], "source changed")
            with _request("PUT", layer, source) as response:
                require(response.status in (200, 201, 204), "Filer upload failed")
            require(
                _identity(source) == current["identity"], "source changed during upload"
            )
    return layer.object_path
