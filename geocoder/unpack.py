#!/usr/bin/python3
"""Unpack a local geocoder tar, or serve the release pinned by cardinal_backend."""

import argparse
import fcntl
import hashlib
import http.client
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import tempfile
import time
from urllib.error import HTTPError, URLError
from urllib.request import Request, urlopen

# The image puts this stdlib-only module beside the entrypoint.
sys.path.append(str(Path(__file__).resolve().parents[1] / "publish/src/cardinal_publish"))
import geocoder_archive as archive

BLOCK = 1024 * 1024
RETRIES = 100


def copy_bytes(source, out, remaining):
    while remaining:
        chunk = source.read(min(BLOCK, remaining))
        if not chunk:
            raise EOFError("short read")
        out.write(chunk)
        remaining -= len(chunk)


def download(url, total, part, out):
    """Resume after a dropped transfer, including a previous pod's partial file."""
    end = part["offset"] + part["bytes"] - 1
    for attempt in range(RETRIES):
        start = part["offset"] + out.tell()
        request = Request(url, headers={"Range": f"bytes={start}-{end}", "Accept-Encoding": "identity"})
        try:
            with urlopen(request, timeout=120) as response:
                expected = f"bytes {start}-{end}/{total}"
                if response.status != 206 or response.headers.get("Content-Range") != expected:
                    raise ValueError(f"expected HTTP 206 and Content-Range {expected}")
                copy_bytes(response, out, end - start + 1)
            return
        except (URLError, http.client.HTTPException, EOFError, TimeoutError, ConnectionError) as error:
            if isinstance(error, HTTPError) and error.code < 500 and error.code not in (408, 429):
                raise
            if attempt + 1 == RETRIES:
                raise
            print(f"download interrupted at byte {out.tell()}, resuming: {error}", file=sys.stderr)
            time.sleep(10)


def install(source, info, destination):
    """Write one private staging tree, then publish it atomically inside this release."""
    archive.validate(info)
    destination.parent.mkdir(parents=True, exist_ok=True)
    # A same-release surge can start while the first pod is still downloading.
    directory = os.open(destination.parent, os.O_DIRECTORY)
    try:
        fcntl.flock(directory, fcntl.LOCK_EX)
        ready = destination.exists()
        root = destination if ready else destination.with_name(f".{destination.name}.partial")
        if root.is_symlink():
            raise ValueError(f"unexpected link at {root}")
        marker = root / ".archive.json"
        if not ready and not root.exists():
            # A killed process must never leave a partial tree without its identity.
            with tempfile.TemporaryDirectory(dir=destination.parent) as tmp:
                initial = Path(tmp) / "snapshot"
                initial.mkdir()
                (initial / marker.name).write_text(json.dumps(info, sort_keys=True))
                initial.rename(root)
        if json.loads(marker.read_text()) != info:
            raise ValueError(f"{root} belongs to another release")
        names = archive.paths(info["generation"])
        for name in names:
            path = root / name
            if path.is_symlink() or not path.resolve().is_relative_to(root.resolve()):
                raise ValueError(f"unexpected link in {name}")
            part = info["members"][name]
            size = part["bytes"]
            if not ready:
                path.parent.mkdir(parents=True, exist_ok=True)
                have = path.stat().st_size if path.exists() else 0
                if have > size:
                    raise ValueError(f"oversized partial file {path}")
                if size - have > shutil.disk_usage(root).free:
                    raise OSError(f"insufficient disk space for {path}")
                if have < size:
                    print(f"installing {name} from byte {have} of {size}", file=sys.stderr)
                    with path.open("ab") as out:
                        if isinstance(source, Path):
                            with source.open("rb") as local:
                                local.seek(part["offset"] + have)
                                copy_bytes(local, out, size - have)
                        else:
                            download(source, info["bytes"], part, out)
                        out.flush()
                        os.fsync(out.fileno())
            with path.open("rb") as file:
                valid = (path.stat().st_size == size and
                         hashlib.file_digest(file, "sha256").hexdigest() == part["sha256"])
            if not valid:
                if not ready:
                    path.unlink()
                raise ValueError(f"size or SHA-256 mismatch for {path}")
        if (root / "pack/CURRENT").read_text().strip() != info["generation"]:
            raise ValueError("pack generation mismatch")
        data = root / "data"
        if not ready:
            data.mkdir(exist_ok=True)
        if not data.is_dir() or data.is_symlink():
            raise ValueError(f"invalid mount directory {data}")
        for name in ("catalog.sqlite", "areas.sqlite"):
            link = root / name
            target = Path("data") / name
            if not ready and not link.is_symlink():
                link.symlink_to(target)
            if not link.is_symlink() or link.readlink() != target:
                raise ValueError(f"invalid database link {link}")
        if not ready:
            root.rename(destination)
            os.fsync(directory)
    finally:
        os.close(directory)


def mount(root):
    subprocess.run(["mount", "-t", "squashfs", "-o", "loop,ro,nodev,nosuid,noexec",
                    (root / "catalog.sqfs").absolute(), (root / "data").absolute()], check=True)


def serve():
    release = os.environ["GEOCODER_RELEASE"]
    if not re.fullmatch(r"[0-9]{4}-[0-9]{2}-[0-9]{2}(?:\.[1-9][0-9]*)?", release):
        raise ValueError("invalid GEOCODER_RELEASE")
    base = os.environ["GEOCODER_RELEASES_URL"].rstrip("/")
    prefix = f"{base}/geocoder/{release}"
    volume = Path(os.environ.get("GEOCODER_VOLUME", "/data"))
    if not volume.is_dir():
        raise ValueError(f"missing geocoder volume {volume}")
    manifest = json.loads(subprocess.check_output([
        "curl", "-fsS", "--retry", "5", "--retry-all-errors", "--max-time", "60",
        f"{prefix}/release.json",
    ]))
    if manifest.get("kind") != "geocoder" or manifest.get("date") != release:
        raise ValueError("wrong release kind or date")
    root = volume / "snapshot"
    install(f"{prefix}/{archive.FILE}", manifest.get("archive"), root)
    mount(root)
    bind = os.environ.get("GEOCODER_BIND", "0.0.0.0:3000")
    os.execlp("cardinal-geocoder", "cardinal-geocoder", "serve", "--dir", str(root), "--bind", bind)


def main():
    if len(sys.argv) == 1 and "GEOCODER_RELEASE" in os.environ:
        serve()
        return
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("tar", type=Path)
    parser.add_argument("destination", type=Path)
    parser.add_argument("--mount", action="store_true", help="loop-mount the catalog read-only")
    args = parser.parse_args()
    install(args.tar, archive.describe(args.tar), args.destination)
    if args.mount:
        mount(args.destination)


if __name__ == "__main__":
    try:
        main()
    except (OSError, KeyError, ValueError, EOFError, tarfile.TarError, subprocess.CalledProcessError) as error:
        sys.exit(f"geocoder: {error}")
