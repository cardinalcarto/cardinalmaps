"""The schedule-priors steps: the traffic priors image `valinor-schedule-priors image` writes, for
routing servers, and the pointer that names the one to serve.

A schedule-priors release is `schedule-priors/DATE/`, holding `priors.sqfs` (the job's SquashFS
image of one priors file per 4° region, with its manifest) and a `release.json`. Beside the
releases, `schedule-priors/latest.json` is a speed profile pointer (`valinor-sif`'s
`valinor_speed_profile_pointer`) naming one release's image, relative to itself:

    {"format": "valinor_speed_profile_pointer", "version": 1, "file": "2026-12-05/priors.sqfs"}

Phones don't download priors, so the releases' `latest.json` has no key for them. A routing
server is given the pointer's URL and loads the image it names when it starts, so moving the
pointer and restarting the servers is the rollout ("How the files are used and rolled out" in
`valinor/docs/traffic-priors-from-schedules.md`). Uploading a release moves nothing: the pointer
is moved by a step of its own, which needs only the bucket, so it also moves it back.

The upload takes the job's run directory, not the image alone, and publishes only what the
job's checks passed:

- the run has `priors.sqfs` and no `priors.refused.sqfs`, and its `checks.json` isn't refused;
- the image's manifest is the one in the run's tree (`image/manifest.json`), byte for byte, so
  the image is the one those checks are about (read with `unsquashfs`, which the machine that
  packed the image has);
- the checks compared it with the image the pointer names now, and flagged no change in depth.
  The last two are for a person to decide: `accept_flagged` and `accept_uncompared` say they
  have.
"""

import json
import subprocess
import sys
from pathlib import Path

from .common import CACHE_LATEST, CACHE_RELEASE_MARKER, PublishError, Upload, check_date, publisher_commit, release_prefix
from .image import check_squashfs, publish_image
from .release import RELEASE_FILE, finish_release

KIND = "schedule-priors"
IMAGE_FILE = "priors.sqfs"
REFUSED_IMAGE_FILE = "priors.refused.sqfs"
TREE = "image"
MANIFEST_FILE = "manifest.json"
CHECKS_FILE = "checks.json"
POINTER = f"{KIND}/latest.json"

# What the job writes and this step reads (valinor-sif's speed_profile::regional and pointer).
IMAGE_FORMAT = "valinor_speed_profile_image"
IMAGE_VERSION = 1
POINTER_FORMAT = "valinor_speed_profile_pointer"
POINTER_VERSION = 1


def read_json(path: Path, what: str):
    try:
        return json.loads(path.read_bytes())
    except FileNotFoundError:
        raise PublishError(f"no {what} at {path}; pass the directory `valinor-schedule-priors image` wrote") from None
    except ValueError as error:
        raise PublishError(f"{path} isn't JSON: {error}") from error


def field(document, path: Path, *keys):
    """`document[keys[0]][keys[1]]...`, or an error naming the file and the key."""
    value = document
    for key in keys:
        if not isinstance(value, dict) or key not in value:
            raise PublishError(f"{path} has no {'.'.join(keys)}; was it written by another version of the job?")
        value = value[key]
    return value


def image_manifest(image: Path) -> bytes:
    """The manifest inside a packed image."""
    try:
        result = subprocess.run(["unsquashfs", "-cat", str(image), MANIFEST_FILE], capture_output=True)
    except FileNotFoundError:
        raise PublishError(
            "unsquashfs isn't installed (it is in squashfs-tools); it reads the image's manifest"
        ) from None
    if result.returncode != 0:
        raise PublishError(f"can't read {MANIFEST_FILE} from {image}: {result.stderr.decode(errors='replace').strip()}")
    return result.stdout


def read_run(run: Path):
    """Checks a run's directory holds an image its checks passed; returns `(image, manifest, checks)`."""
    image = run / IMAGE_FILE
    if (run / REFUSED_IMAGE_FILE).exists():
        raise PublishError(f"the job's checks refused this run's image ({run / REFUSED_IMAGE_FILE}); see its checks.txt")
    if not image.is_file():
        raise PublishError(f"no image at {image}; pass the directory `valinor-schedule-priors image` wrote")
    check_squashfs(image, IMAGE_FILE)

    checks_path = run / CHECKS_FILE
    checks = read_json(checks_path, "checks")
    if field(checks, checks_path, "refused") is not False or field(checks, checks_path, "loads") is not True:
        raise PublishError(f"{checks_path} says the job's checks refused the image")
    if not field(checks, checks_path, "held_out", "passes"):
        raise PublishError(f"{checks_path} says the image doesn't pass the check on held-out patterns")
    if field(checks, checks_path, "self_sufficiency", "mismatches") != 0 \
            or field(checks, checks_path, "self_sufficiency", "compared") <= 0:
        raise PublishError(f"{checks_path} doesn't say each region's file is enough on its own")

    manifest_path = run / TREE / MANIFEST_FILE
    manifest = read_json(manifest_path, "image manifest")
    found = (field(manifest, manifest_path, "format"), field(manifest, manifest_path, "version"))
    if found != (IMAGE_FORMAT, IMAGE_VERSION):
        raise PublishError(
            f"{manifest_path} is {found[0]} version {found[1]}, not {IMAGE_FORMAT} version {IMAGE_VERSION}"
        )
    if image_manifest(image) != manifest_path.read_bytes():
        raise PublishError(
            f"{image} doesn't hold {manifest_path}: the image and the checks beside it aren't of one run"
        )
    regions = field(manifest, manifest_path, "regions")
    if field(manifest, manifest_path, "published") != field(checks, checks_path, "published") \
            or len(regions) != len(field(checks, checks_path, "files")) or not regions:
        raise PublishError(f"{manifest_path} and {checks_path} aren't of one run (their dates or regions differ)")
    return image, manifest, checks


def read_pointer(publisher):
    """The release date the pointer names, or None when there is no pointer."""
    pointer = publisher.get_json(POINTER)
    if pointer is None:
        return None
    file = pointer.get("file", "") if isinstance(pointer, dict) else ""
    date, _, name = file.partition("/")
    if pointer.get("format") != POINTER_FORMAT or pointer.get("version") != POINTER_VERSION or name != IMAGE_FILE:
        raise PublishError(f"{publisher.key(POINTER)} isn't a pointer this step wrote: {pointer}")
    return check_date(date)


def check_previous(publisher, checks, gate: bool, accept_flagged: bool, accept_uncompared: bool):
    """The comparison with the previous image, summarized.

    With `gate` (a release not yet published), fails where a person must decide first.
    """
    previous = checks.get("previous") or {}
    compared = previous.get("status") == "compared"
    flagged = previous.get("flagged", []) if compared else []
    if gate and flagged and not accept_flagged:
        shown = ", ".join(
            f"region {c['region']} {c['class']} {c['period']} {c['previous']} to {c['depth']}" for c in flagged[:5]
        )
        raise PublishError(
            f"{len(flagged)} depths moved by more than {previous.get('flag_above')} from the previous image "
            f"({shown}{', ...' if len(flagged) > 5 else ''}); read checks.txt, then pass --accept-flagged"
        )
    latest = read_pointer(publisher) if gate else None
    if latest is not None and not accept_uncompared:
        served = publisher.get_json(f"{KIND}/{latest}/{RELEASE_FILE}") or {}
        if not compared:
            raise PublishError(
                f"release {latest} is the latest, and this run wasn't compared with it; rerun the job with "
                "--previous that release's priors.sqfs, or pass --accept-uncompared"
            )
        if previous.get("published") != served.get("reference_date"):
            raise PublishError(
                f"this run was compared with an image of {previous.get('published')}, but the latest release "
                f"({latest}) is of {served.get('reference_date')}; rerun the job with --previous that release's "
                "priors.sqfs, or pass --accept-uncompared"
            )
    if not compared:
        return {"status": "not_given"}
    return {
        "status": "compared",
        "reference_date": previous.get("published"),
        "gained": len(previous.get("gained", [])),
        "lost": len(previous.get("lost", [])),
        "depths_changed": previous.get("depths_changed"),
        "flagged": len(flagged),
    }


def run(publisher, run_dir: Path, date: str, build_commit: str | None, part_size: int,
        accept_flagged: bool = False, accept_uncompared: bool = False):
    prefix = release_prefix(KIND, date)
    image, manifest, checks = read_run(run_dir)
    existing = publisher.get_json(prefix + RELEASE_FILE)
    previous = check_previous(publisher, checks, existing is None, accept_flagged, accept_uncompared)
    if existing:
        print(f"{KIND} {date} is published already; checking it matches, uploading nothing", file=sys.stderr)
        publisher = publisher.checking()
    remote = publisher.remote(prefix)
    key = prefix + IMAGE_FILE
    fields, changed = publish_image(publisher, image, key, part_size, existing.get("image") if existing else None)

    source = manifest.get("source") or {}
    held_out = checks["held_out"]
    release = {
        "kind": KIND,
        "date": date,
        # The date the schedules were read as of, which every file in the image carries.
        "reference_date": manifest["published"],
        "image_version": manifest["version"],
        "profile_version": manifest.get("profile_version"),
        "rim_districts": manifest.get("rim_districts"),
        "regions": len(manifest["regions"]),
        "job": source.get("job"),
        "job_versions": source.get("versions"),
        "tiles": source.get("tiles"),
        "feed_set": source.get("feed_set"),
        "checks": {
            "speeds_compared": checks["self_sufficiency"]["compared"],
            "held_out": {
                "patterns": held_out.get("covered_patterns"),
                "files": held_out.get("file"),
                "no_time_of_day": held_out.get("no_time_of_day"),
            },
            "previous": previous,
        },
        "build_commit": build_commit,
        "publisher_commit": publisher_commit(),
        "image": fields,
    }
    finish_release(publisher, prefix, release, existing, {key}, remote, CACHE_RELEASE_MARKER, changed=changed)
    if read_pointer(publisher) != date:
        print(f"{publisher.key(POINTER)} doesn't name this release; `schedule-priors-latest --date {date}` "
              "points it here", file=sys.stderr)
    return release


def point(publisher, date: str):
    """Points `schedule-priors/latest.json` at a published release; returns the pointer."""
    check_date(date)
    release = publisher.get_json(f"{KIND}/{date}/{RELEASE_FILE}")
    if release is None:
        raise PublishError(f"{KIND} release {date} isn't published (no {KIND}/{date}/{RELEASE_FILE})")
    file = (release.get("image") or {}).get("file")
    if release.get("kind") != KIND or file != IMAGE_FILE:
        raise PublishError(f"{KIND}/{date}/{RELEASE_FILE} isn't a {KIND} release with a {IMAGE_FILE}")
    pointer = {"format": POINTER_FORMAT, "version": POINTER_VERSION, "file": f"{date}/{file}"}
    current = read_pointer(publisher)
    if current == date:
        print(f"{publisher.key(POINTER)} already names {date}", file=sys.stderr)
        return pointer
    publisher.put(Upload.of_plain_json(POINTER, pointer, CACHE_LATEST))
    print(
        f"{'would point' if publisher.dry_run else 'pointed'} {publisher.key(POINTER)} at {date} "
        f"(image of {release.get('reference_date')}, {release.get('regions')} regions; was {current}); "
        "routing servers load it when they next start",
        file=sys.stderr,
    )
    return pointer
