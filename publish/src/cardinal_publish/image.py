"""Publishing a SquashFS image (`data_pipeline`'s `SquashfsImage`) as one object, resumably.

Servers download an image whole and mount it read-only (`mount -o loop,ro`); its files are
compressed inside it, so the object isn't compressed again.
"""

import struct
from pathlib import Path

from .archive import publish_file
from .common import OCTET_STREAM, PublishError
from .target import Publisher

# Parts are large; a few in flight fill the uplink, as for the map.
IMAGE_JOBS = 8

# The SquashFS 4 superblock: its magic, then (at byte 28) the major version.
SQUASHFS_MAGIC = b"hsqs"
SQUASHFS_MAJOR = struct.Struct("<H")
SQUASHFS_MAJOR_OFFSET = 28


def check_squashfs(path: Path, name: str):
    """Checks that `path` is a SquashFS 4 image, named `name` as releases name it."""
    if not path.is_file():
        raise PublishError(f"no image at {path}")
    if path.suffix != ".sqfs":
        raise PublishError(f"{path} isn't a SquashFS image (*.sqfs); pass the build's {name}")
    with open(path, "rb") as file:
        head = file.read(SQUASHFS_MAJOR_OFFSET + SQUASHFS_MAJOR.size)
    if len(head) < SQUASHFS_MAJOR_OFFSET + SQUASHFS_MAJOR.size or not head.startswith(SQUASHFS_MAGIC):
        raise PublishError(f"{path} isn't a SquashFS image (no superblock magic)")
    (major,) = SQUASHFS_MAJOR.unpack_from(head, SQUASHFS_MAJOR_OFFSET)
    if major != 4:
        raise PublishError(f"{path} is SquashFS {major}, not 4")


def publish_image(publisher, path: Path, key: str, part_size: int, published=None):
    """Uploads the image as `key`; returns `(release fields, changed)`.

    `published` is the `{"file", "bytes", "sha256"}` a complete release recorded for it, if any.
    """
    check_squashfs(path, key.rsplit("/", 1)[-1])
    if publisher.jobs > IMAGE_JOBS:
        publisher = Publisher(publisher.target, publisher.root, publisher.state, IMAGE_JOBS, publisher.dry_run)
    recorded = (published["bytes"], published["sha256"]) if published else None
    size, sha, changed = publish_file(publisher, path, key, part_size, recorded, OCTET_STREAM)
    return {"file": key.rsplit("/", 1)[-1], "bytes": size, "sha256": sha}, changed
