"""The uncompressed geocoder tar contract, shared by publisher and serving image.

The offsets and per-member digests let a node resume each file directly from
object storage. The node never needs space for both a tar and the installed data.
Keep this module standard-library only.
"""

import hashlib
from pathlib import Path
import re
import tarfile

FILE = "geocoder.tar"
FORMAT = "cardinal-geocoder-v1"


def paths(generation):
    if not isinstance(generation, str) or not re.fullmatch(r"[a-zA-Z0-9_-]{1,128}", generation):
        raise ValueError("invalid geocoder generation")
    pack = f"pack/generations/{generation}/pack.ogp"
    return ("pack/CURRENT", pack, pack + ".places", "catalog.sqfs")


def validate(archive):
    if not isinstance(archive, dict) or archive.get("format") != FORMAT or archive.get("file") != FILE:
        raise ValueError(f"expected a {FORMAT} release")
    names = paths(archive.get("generation"))
    members = archive.get("members")
    if not isinstance(members, dict) or set(members) != set(names):
        raise ValueError("unexpected geocoder archive members")
    end = 0
    for name in names:
        part = members[name]
        if not isinstance(part, dict):
            raise ValueError(f"missing metadata for {name}")
        start, size, digest = part.get("offset"), part.get("bytes"), part.get("sha256")
        if (type(start) is not int or start < end + 512 or start % 512
                or type(size) is not int or size <= 0 or (name == "pack/CURRENT" and size > 129)
                or not isinstance(digest, str) or not re.fullmatch("[0-9a-f]{64}", digest)):
            raise ValueError(f"invalid geocoder archive metadata for {name}")
        end = start + size
    if type(archive.get("bytes")) is not int or end > archive["bytes"]:
        raise ValueError("geocoder members exceed archive size")


def describe(path: Path):
    """Inspect a package.py tar without extracting paths supplied by the archive."""
    members = {}
    with tarfile.open(path, "r:") as tar:
        current = tar.next()
        if (current is None or current.name != "pack/CURRENT" or not current.isfile()
                or current.issparse() or not 0 < current.size <= 129):
            raise ValueError("expected pack/CURRENT first")
        generation = tar.extractfile(current).read().decode("ascii").strip()
        for i, name in enumerate(paths(generation)):
            entry = tar.next() if i else current
            if (entry is None or entry.name != name or not entry.isfile()
                    or entry.issparse() or entry.size == 0):
                raise ValueError(f"expected regular file {name}")
            with tar.extractfile(entry) as stream:
                if name == "catalog.sqfs":
                    if stream.read(4) != b"hsqs":
                        raise ValueError("missing SquashFS superblock")
                    stream.seek(0)
                digest = hashlib.file_digest(stream, "sha256").hexdigest()
            members[name] = {"offset": entry.offset_data, "bytes": entry.size, "sha256": digest}
        if tar.next() is not None:
            raise ValueError("unexpected trailing geocoder tar member")
    archive = {"file": FILE, "format": FORMAT, "generation": generation,
               "bytes": path.stat().st_size, "members": members}
    validate(archive)
    return archive
