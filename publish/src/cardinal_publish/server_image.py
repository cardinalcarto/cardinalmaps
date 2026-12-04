"""The image step: a server image of a published routing or transit release, on its own.

A server image release is `KIND-image/DATE/`, holding `KIND.sqfs` (`data_pipeline`'s
`SquashfsImage` of what a server needs: for routing, `tiles.tar` and `valhalla.json`; for
transit, the build directory with the `prepared/` that `valinor-transit-build prepare` writes)
and a `release.json`. It is published apart from
the release it was packed from, so adding an image to a complete release, which never changes,
doesn't mean uploading that release's files again. `release.json` names that release and copies
the fields a server pairs images by: for routing, the Valhalla build ID; for transit, the manifest
ID, the Valhalla build ID, and the routing release its walks were computed on.
"""

import sys
from pathlib import Path

from .common import CACHE_RELEASE_MARKER, PublishError, check_date, publisher_commit, release_prefix
from .image import check_squashfs, publish_image
from .release import finish_release

# The fields copied from the release an image was packed from, by kind.
IDENTITY = {
    "routing": ("valhalla_build_id",),
    "transit": ("manifest_id", "valhalla_build_id", "routing_release"),
}


def image_file(kind: str) -> str:
    return f"{kind}.sqfs"


def run(publisher, kind: str, image: Path, date: str, source_date: str, build_commit: str | None,
        part_size: int):
    if kind not in IDENTITY:
        raise PublishError(f"no server image for {kind} releases; only {', '.join(IDENTITY)}")
    name = image_file(kind)
    check_squashfs(image, name)
    check_date(source_date)
    source = publisher.get_json(f"{kind}/{source_date}/release.json")
    if source is None:
        raise PublishError(f"{kind} release {source_date} isn't published (no {kind}/{source_date}/release.json)")
    missing = [field for field in IDENTITY[kind] if field not in source]
    if missing:
        raise PublishError(f"{kind} release {source_date} has no {', '.join(missing)}")

    prefix = release_prefix(f"{kind}-image", date)
    existing = publisher.get_json(prefix + "release.json")
    if existing:
        print(f"{kind}-image {date} is published already; checking it matches, uploading nothing", file=sys.stderr)
        publisher = publisher.checking()
    remote = publisher.remote(prefix)
    fields, changed = publish_image(publisher, image, prefix + name, part_size,
                                    existing.get("image") if existing else None)
    release = {
        "kind": f"{kind}-image",
        "date": date,
        f"{kind}_release": source_date,
        **{field: source[field] for field in IDENTITY[kind] if field != f"{kind}_release"},
        "build_commit": build_commit,
        "publisher_commit": publisher_commit(),
        "image": fields,
    }
    finish_release(publisher, prefix, release, existing, {prefix + name}, remote, CACHE_RELEASE_MARKER,
                   changed=changed)
    return release
