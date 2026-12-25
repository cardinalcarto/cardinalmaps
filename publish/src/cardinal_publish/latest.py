"""The latest and canary steps select a release of each kind.

The app downloads one release of each kind, so neither pointer may pair a transit
release with routing tiles other than the ones its walks were computed on.

`geocoder` names the release whose models a phone's offline search downloads, so it must
have them (a tagger, at least); it pairs with any map release, since the phone indexes the
map's own tiles.

`speech` names the release whose files a phone's speech synthesis downloads, so it must list a
language at least; it pairs with any other release.

`poi` names a POI identity checkpoint by its replication sequence. Identifiers are stable, so
it pairs with any map or geocoder release and isn't checked against them.
"""

import sys

from .common import CACHE_LATEST, KINDS, PublishError, Upload, check_date

LATEST = "latest.json"
CANARY = "canary.json"


def check_sequence(sequence) -> int:
    try:
        value = int(sequence)
    except (TypeError, ValueError):
        value = -1
    if value < 0 or str(value) != str(sequence).strip():
        raise PublishError(f"POI checkpoint {sequence!r} isn't a replication sequence number")
    return value


def run(publisher, wanted, *, canary=False):
    pointer = CANARY if canary else LATEST
    current = publisher.get_json(pointer)
    # Seed only the first canary from production. Subsequent updates keep its own pins.
    base = current or {}
    if canary and current is None:
        base = publisher.get_json(LATEST) or {}
    latest = {kind: base.get(kind) for kind in (*KINDS, "poi")}
    for kind, date in wanted.items():
        if date is not None:
            latest[kind] = check_sequence(date) if kind == "poi" else check_date(date)
    releases = {}
    for kind, date in latest.items():
        if date is None:
            continue
        release = publisher.get_json(f"{kind}/{date}/release.json")
        if release is None:
            raise PublishError(f"{kind} release {date} isn't published (no {kind}/{date}/release.json)")
        releases[kind] = release
    geocoder = releases.get("geocoder")
    if geocoder and not geocoder.get("tagger"):
        raise PublishError(
            f"geocoder {latest['geocoder']} has no phone models (no tagger.model); "
            "publish it with --tagger and --categories, or name another release"
        )
    speech = releases.get("speech")
    if speech and not speech.get("languages"):
        raise PublishError(f"speech {latest['speech']} lists no languages; name another release")
    transit, routing = releases.get("transit"), releases.get("routing")
    if transit and not routing:
        raise PublishError(f"{pointer} can't name a transit release without a routing release")
    if transit and transit["valhalla_build_id"] != routing["valhalla_build_id"]:
        raise PublishError(
            f"transit {latest['transit']} was built on Valhalla build {transit['valhalla_build_id']} "
            f"(routing release {transit.get('routing_release')}), but routing {latest['routing']} is build "
            f"{routing['valhalla_build_id']}; publish transit on that routing release, or point both at a matching pair"
        )
    document = {kind: date for kind, date in latest.items() if date is not None}
    if canary and not document:
        raise PublishError("No releases to seed canary.json. Specify a release or check latest.json.")
    if document == (current or {}):
        print(f"{publisher.key(pointer)} already says {document}", file=sys.stderr)
        return document
    publisher.put(Upload.of_plain_json(pointer, document, CACHE_LATEST))
    print(f"{'would write' if publisher.dry_run else 'wrote'} {publisher.key(pointer)}: {document}", file=sys.stderr)
    return document
