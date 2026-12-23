"""Publish a server artifact and/or offline phone models under geocoder/DATE/.

The OG service reads the pack and catalog from geocoder.tar using the
byte ranges and hashes in the manifest's archive field. Airmail reads
geocoder.sqfs using the image field and checks its index schema version.

Phones download tagger.model and categorical/LANG.amcats as loose
objects with SHA-256 metadata. Only releases with a tagger can be
selected as latest.json's geocoder.
"""

import json
import re
import sys
import tarfile
from pathlib import Path

from . import geocoder_archive
from .archive import publish_file
from .common import (
    CACHE_RELEASE_MARKER, OCTET_STREAM, PublishError, Upload, publisher_commit, release_prefix, sha256_file,
)
from .image import check_squashfs, publish_image
from .release import finish_release

IMAGE_FILE = "geocoder.sqfs"
TAGGER_FILE = "tagger.model"
CATEGORICAL_DIR = "categorical"
# A categorical model is named by its language's ISO 639-3 code, as `categorical-models` writes it.
MODEL_NAME = re.compile(r"^([a-z]{3})\.amcats$")


def schema_version(metadata: Path) -> int:
    try:
        value = json.loads(metadata.read_text())["schema_version"]
    except (OSError, ValueError, KeyError, TypeError) as error:
        raise PublishError(f"can't read the index's schema_version from {metadata}: {error}") from error
    if not isinstance(value, int):
        raise PublishError(f"{metadata}'s schema_version is {value!r}, not a number")
    return value


def model_files(tagger: Path, categories: Path | None):
    """`(key under the release, local path)` for each phone model, the tagger first."""
    if not tagger.is_file():
        raise PublishError(f"no tagger at {tagger}")
    files = [(TAGGER_FILE, tagger)]
    if categories is None:
        return files
    if not categories.is_dir():
        raise PublishError(f"no categorical models directory at {categories}")
    models = []
    for path in sorted(categories.iterdir()):
        if not MODEL_NAME.match(path.name) or not path.is_file():
            raise PublishError(
                f"{path} isn't a categorical model: --categories holds only LANG.amcats files, "
                "LANG an ISO 639-3 code"
            )
        models.append((f"{CATEGORICAL_DIR}/{path.name}", path))
    if not models:
        raise PublishError(f"{categories} holds no categorical models")
    return files + models


def run(publisher, image: Path | None, metadata: Path | None, date: str, source: str | None,
        build_commit: str | None, part_size: int, tagger: Path | None = None, categories: Path | None = None,
        archive: Path | None = None):
    prefix = release_prefix("geocoder", date)
    if archive is not None and (image is not None or metadata is not None):
        raise PublishError("--archive cannot be combined with --image or --metadata")
    if (image is None) != (metadata is None):
        raise PublishError("--image and --metadata go together")
    if categories is not None and tagger is None:
        raise PublishError("--categories needs --tagger: a phone only uses categorical models with the tagger")
    if image is None and tagger is None and archive is None:
        raise PublishError("a geocoder release needs --image and --metadata, or --tagger, or --archive")
    if image is not None:
        check_squashfs(image, IMAGE_FILE)
    schema = schema_version(metadata) if metadata is not None else None
    models = model_files(tagger, categories) if tagger is not None else []

    existing = publisher.get_json(prefix + "release.json")
    if existing:
        print(f"geocoder {date} is published already; checking it matches, uploading nothing", file=sys.stderr)
        publisher = publisher.checking()
        if bool(existing.get("archive")) != (archive is not None):
            raise PublishError(f"geocoder {date} was published with a different archive selection")
        if existing.get("image") and image is None:
            raise PublishError(f"geocoder {date} is published with an image; pass --image and --metadata to check it")
        if existing.get("tagger") and tagger is None:
            raise PublishError(f"geocoder {date} is published with models; pass --tagger and --categories to check them")
    remote = publisher.remote(prefix)

    release = {
        "kind": "geocoder",
        "date": date,
        "source": source,
        "build_commit": build_commit,
        "publisher_commit": publisher_commit(),
    }
    expected = set()
    changed = 0

    if archive is not None:
        try:
            info = geocoder_archive.describe(archive)
        except (OSError, ValueError, tarfile.TarError) as error:
            raise PublishError(f"invalid geocoder archive {archive}: {error}") from error
        key = prefix + geocoder_archive.FILE
        previous = existing["archive"] if existing else None
        recorded = (previous["bytes"], previous["sha256"]) if previous else None
        size, digest, uploaded = publish_file(publisher, archive, key, part_size, recorded, OCTET_STREAM)
        if size != info["bytes"]:
            raise PublishError(f"archive size changed during publication: {archive}")
        expected.add(key)
        changed += uploaded
        release["archive"] = dict(info, sha256=digest)

    if models:
        uploads = []
        for name, path in models:
            print(f"hashing {path}", file=sys.stderr)
            uploads.append(Upload(
                key=prefix + name, body=None, path=path, size=path.stat().st_size, sha256=sha256_file(path),
                content_type=OCTET_STREAM,
            ))
        # Single PUTs (each read whole on a worker), so every model carries x-amz-meta-sha256.
        progress = publisher.sync(iter(uploads), remote, f"geocoder {date} models", len(uploads),
                                  sum(upload.size for upload in uploads))
        changed += progress.uploaded
        expected |= {upload.key for upload in uploads}
        fields = [{"file": name, "bytes": upload.size, "sha256": upload.sha256}
                  for (name, _), upload in zip(models, uploads)]
        release["tagger"] = fields[0]
        release["categorical"] = {
            MODEL_NAME.match(entry["file"].rsplit("/", 1)[-1])[1]: entry for entry in fields[1:]
        }

    if image is not None:
        key = prefix + IMAGE_FILE
        image_fields, image_changed = publish_image(
            publisher, image, key, part_size, existing.get("image") if existing else None
        )
        changed += image_changed
        expected.add(key)
        release["image"] = image_fields
        release["schema_version"] = schema

    finish_release(
        publisher, prefix, release, existing, expected, remote, CACHE_RELEASE_MARKER, changed=changed,
    )
    return release
