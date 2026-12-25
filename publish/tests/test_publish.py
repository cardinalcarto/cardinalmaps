"""End-to-end tests of each step against a local directory and an in-process S3 (moto)."""

import gzip
import io
import json
import struct
import tarfile
from pathlib import Path

import pytest

from cardinal_publish import latest, mapfile, routing, transit
from cardinal_publish.common import PublishError
from cardinal_publish.routing import level0_cell, tile_name
from cardinal_publish.target import DirTarget, Publisher, S3Target, State


def graph_id(level, tile):
    return (tile << 3) | level


def tile_bytes(gid, build, size=200, fill=b"x"):
    data = bytearray(fill * size)
    struct.pack_into("<Q", data, 0, gid)
    struct.pack_into("<Q", data, routing.HEADER_CHECKSUM_OFFSET, (build << 48) | 0x1234)
    return bytes(data)


# Seattle's level 0 tile, and level 1 and 2 tiles inside it, plus one tile elsewhere.
SEATTLE = [graph_id(0, 3074), graph_id(1, 49377), graph_id(2, 792229), graph_id(2, 793670)]
ELSEWHERE = [graph_id(0, 529)]


def write_tar(path: Path, gids, build=4060, fill=b"x"):
    """A tarball laid out as valhalla_build_extract writes one."""
    tiles = [(gid, tile_bytes(gid, build, 200 + 10 * i, fill)) for i, gid in enumerate(gids)]
    index_size = routing.INDEX_ENTRY.size * len(tiles)
    # Offsets: the index member is first (header 512 + data padded to 512), then each tile.
    offset = 512 + ((index_size + 511) // 512) * 512
    entries = []
    for gid, data in tiles:
        entries.append(routing.INDEX_ENTRY.pack(offset + 512, gid, len(data)))
        offset += 512 + ((len(data) + 511) // 512) * 512
    with tarfile.open(path, "w", format=tarfile.USTAR_FORMAT) as tar:
        index = b"".join(entries)
        info = tarfile.TarInfo(routing.INDEX_NAME)
        info.size = len(index)
        tar.addfile(info, io.BytesIO(index))
        for gid, data in tiles:
            info = tarfile.TarInfo(tile_name(gid))
            info.size = len(data)
            tar.addfile(info, io.BytesIO(data))
    return dict(tiles)


def test_tile_names_and_cells_follow_valhalla():
    assert tile_name(graph_id(0, 529)) == "0/000/529.gph"
    assert tile_name(graph_id(1, 49377)) == "1/049/377.gph"
    assert tile_name(graph_id(2, 792229)) == "2/000/792/229.gph"
    assert {level0_cell(gid) for gid in SEATTLE} == {3074}
    assert level0_cell(graph_id(2, 1036799)) == 4049  # the last tile is in the last cell
    with pytest.raises(PublishError):
        tile_name(graph_id(3, 1))


STATES = {}


def state_at(path):
    """One State per file, as one run has: a second connection would wait on its transaction."""
    if path not in STATES:
        STATES[path] = State(path)
    return STATES[path]


def dir_publisher(tmp_path, dry_run=False):
    return Publisher(DirTarget(tmp_path / "bucket"), "releases", state_at(tmp_path / "state.sqlite"), 4, dry_run)


def test_routing_publishes_tiles_loose_with_an_index_and_reruns_cleanly(tmp_path):
    tar = tmp_path / "tiles.tar"
    tiles = write_tar(tar, SEATTLE + ELSEWHERE)
    release = routing.run(dir_publisher(tmp_path), tar, "2026-11-11", "test", "abc")
    root = tmp_path / "bucket/releases/routing/2026-11-11"
    for gid, data in tiles.items():
        assert (root / "tiles" / tile_name(gid)).read_bytes() == data
    assert release["valhalla_build_id"] == 4060
    assert release["index_cells"] == [529, 3074]
    assert release["levels"] == {"0": 2, "1": 1, "2": 2}
    shard = json.loads(gzip.decompress((root / "index/3074.json").read_bytes()))
    assert [entry["path"] for entry in shard] == sorted("tiles/" + tile_name(gid) for gid in SEATTLE)
    meta = json.loads((tmp_path / "bucket/.meta/releases/routing/2026-11-11/index/3074.json.json").read_text())
    assert (meta["content_type"], meta["content_encoding"]) == ("application/json", "gzip")
    on_disk = json.loads((root / "release.json").read_text())
    assert on_disk["tiles"] == 5

    # A rerun uploads nothing and accepts the release it finds.
    before = {p: p.stat().st_mtime_ns for p in root.rglob("*")}
    routing.run(dir_publisher(tmp_path), tar, "2026-11-11", "test", "abc")
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before

    # Other tiles under a published date are refused, and nothing is overwritten.
    other = tmp_path / "other.tar"
    write_tar(other, SEATTLE + ELSEWHERE, fill=b"y")
    with pytest.raises(PublishError, match="next release of the day"):
        routing.run(dir_publisher(tmp_path), other, "2026-11-11", "test", "abc")
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before
    routing.run(dir_publisher(tmp_path), other, "2026-11-11.1", "test", "abc")


def test_routing_resumes_and_refuses_leftovers(tmp_path):
    tar = tmp_path / "tiles.tar"
    write_tar(tar, SEATTLE)
    # An interrupted run left some tiles, and one with other bytes.
    root = tmp_path / "bucket/releases/routing/2026-11-11/tiles"
    first = root / tile_name(SEATTLE[0])
    first.parent.mkdir(parents=True)
    first.write_bytes(b"truncated")
    publisher = dir_publisher(tmp_path)
    routing.run(publisher, tar, "2026-11-11", None, None)
    assert first.read_bytes() == tile_bytes(SEATTLE[0], 4060, 200)

    # A tile left by a run of other inputs blocks release.json.
    stray = tmp_path / "bucket/releases/routing/2026-11-12/tiles/0/000/001.gph"
    stray.parent.mkdir(parents=True)
    stray.write_bytes(b"old")
    with pytest.raises(PublishError, match="aren't part of this release"):
        routing.run(dir_publisher(tmp_path), tar, "2026-11-12", None, None)
    assert not (tmp_path / "bucket/releases/routing/2026-11-12/release.json").exists()


def test_routing_checks_the_tarball(tmp_path):
    tar = tmp_path / "mixed.tar"
    write_tar(tar, SEATTLE)
    # Restamp one tile with another build ID.
    raw = bytearray(tar.read_bytes())
    at = raw.index(tile_bytes(SEATTLE[1], 4060, 210))
    struct.pack_into("<Q", raw, at + routing.HEADER_CHECKSUM_OFFSET, 77 << 48)
    tar.write_bytes(bytes(raw))
    with pytest.raises(PublishError, match="build IDs"):
        routing.run(dir_publisher(tmp_path), tar, "2026-11-11", None, None)
    assert not (tmp_path / "bucket/releases/routing/2026-11-11/release.json").exists()


def test_dry_run_writes_nothing(tmp_path):
    tar = tmp_path / "tiles.tar"
    write_tar(tar, SEATTLE)
    routing.run(dir_publisher(tmp_path, dry_run=True), tar, "2026-11-11", None, None)
    assert not (tmp_path / "bucket").exists()


def fake_release(publisher, kind, date, **fields):
    from cardinal_publish.common import Upload

    publisher.put(Upload.of_plain_json(f"{kind}/{date}/release.json", {"kind": kind, "date": date, **fields}, "x"))


def test_latest_refuses_transit_on_other_routing(tmp_path):
    publisher = dir_publisher(tmp_path)
    fake_release(publisher, "routing", "2026-11-11", valhalla_build_id=1)
    fake_release(publisher, "routing", "2026-11-12", valhalla_build_id=2)
    fake_release(publisher, "transit", "2026-11-11", valhalla_build_id=1, routing_release="2026-11-11")
    fake_release(publisher, "map", "2026-11-11")
    assert latest.run(publisher, {"map": "2026-11-11", "routing": "2026-11-11", "transit": "2026-11-11"}) == {
        "map": "2026-11-11", "routing": "2026-11-11", "transit": "2026-11-11"
    }
    with pytest.raises(PublishError, match="Valhalla build 1"):
        latest.run(publisher, {"map": None, "routing": "2026-11-12", "transit": None})
    with pytest.raises(PublishError, match="isn't published"):
        latest.run(publisher, {"map": "2026-11-13", "routing": None, "transit": None})
    document = json.loads((tmp_path / "bucket/releases/latest.json").read_text())
    assert document["routing"] == "2026-11-11"


def test_canary_seeds_from_latest_then_advances_independently(tmp_path):
    from cardinal_publish import cli

    publisher = dir_publisher(tmp_path)
    target = ["--target", f"dir:{tmp_path / 'bucket'}", "--state", str(tmp_path / "cli-state.sqlite")]
    assert cli.main(["canary", *target]) == 1
    assert publisher.get_json("canary.json") is None
    for date in ("2026-11-11", "2026-11-12"):
        fake_release(publisher, "map", date)
    fake_release(publisher, "routing", "2026-11-11", valhalla_build_id=1)
    fake_release(publisher, "routing", "2026-11-12", valhalla_build_id=2)
    fake_release(publisher, "transit", "2026-11-11", valhalla_build_id=1, routing_release="2026-11-11")
    public = latest.run(publisher, {"map": "2026-11-11", "routing": "2026-11-11", "transit": "2026-11-11"})

    assert cli.main(["canary", *target, "--map", "2026-11-12", "--dry-run"]) == 0
    assert publisher.get_json("canary.json") is None
    assert cli.main(["canary", *target, "--routing", "2026-11-12"]) == 1
    assert publisher.get_json("canary.json") is None
    # Seed with the same releases so a test phone can download an area before the update.
    assert cli.main(["canary", *target]) == 0
    assert publisher.get_json("canary.json") == public
    assert cli.main(["canary", *target, "--map", "2026-11-12"]) == 0
    staged = {**public, "map": "2026-11-12"}
    assert publisher.get_json("canary.json") == staged
    assert publisher.get_json("latest.json") == public
    meta = json.loads((tmp_path / "bucket/.meta/releases/canary.json.json").read_text())
    assert meta["cache_control"] == "public, max-age=60"

    assert cli.main(["canary", *target, "--map", "2026-11-13"]) == 1
    assert publisher.get_json("canary.json") == staged
    fake_release(publisher, "poi", 101)
    assert cli.main(["latest", *target, "--poi", "101"]) == 0
    assert cli.main(["canary", *target, "--routing", "2026-11-11"]) == 0
    assert publisher.get_json("canary.json") == staged
    assert publisher.get_json("latest.json") == {**public, "poi": 101}


def write_pmtiles(path: Path, size, tile_type=6, compression=2):
    header = bytearray(127)
    header[:8] = b"PMTiles\x03"
    header[98], header[99], header[100], header[101] = compression, tile_type, 0, 14
    body = bytes(range(256)) * (size // 256 + 1)
    path.write_bytes(bytes(header) + body[: size - 127])


def test_map_refuses_an_unknown_tile_type(tmp_path):
    pmtiles = tmp_path / "planet.pmtiles"
    write_pmtiles(pmtiles, 1000, tile_type=0, compression=1)
    with pytest.raises(PublishError, match="unknown tile type"):
        mapfile.publish(dir_publisher(tmp_path), pmtiles, "2026-11-11", None, None, 1 << 20)


@pytest.fixture
def s3(tmp_path):
    moto_server = pytest.importorskip("moto.server")
    server = moto_server.ThreadedMotoServer(port=0, verbose=False)
    server.start()
    host, port = server.get_host_and_port()
    endpoint = f"http://{host}:{port}"
    target = S3Target("bucket", endpoint, "us-east-1", "test", "test", 4)
    # moto can't resolve virtual-host addressing on 127.0.0.1.
    import boto3
    from botocore.config import Config

    target.client = boto3.client(
        "s3", endpoint_url=endpoint, region_name="us-east-1", aws_access_key_id="test",
        aws_secret_access_key="test", config=Config(s3={"addressing_style": "path"}),
    )
    target.client.create_bucket(Bucket="bucket")
    yield target
    server.stop()


def test_routing_and_map_on_s3(tmp_path, s3):
    tar = tmp_path / "tiles.tar"
    tiles = write_tar(tar, SEATTLE + ELSEWHERE)
    publisher = Publisher(s3, "releases", state_at(tmp_path / "state.sqlite"), 4, False)
    routing.run(publisher, tar, "2026-11-11", None, None)
    head = s3.client.head_object(Bucket="bucket", Key="releases/routing/2026-11-11/index/3074.json")
    assert head["ContentEncoding"] == "gzip" and head["ContentType"] == "application/json"
    gid = SEATTLE[2]
    obj = s3.client.get_object(Bucket="bucket", Key=f"releases/routing/2026-11-11/tiles/{tile_name(gid)}")
    assert obj["Body"].read() == tiles[gid]
    assert obj["Metadata"]["sha256"] == __import__("hashlib").sha256(tiles[gid]).hexdigest()

    # Without its local state, a rerun still skips by the objects' own SHA-256 headers.
    fresh = Publisher(s3, "releases", state_at(tmp_path / "other.sqlite"), 4, False)
    routing.run(fresh, tar, "2026-11-11", None, None)

    # The map's multipart upload resumes one a previous run left.
    pmtiles = tmp_path / "planet.pmtiles"
    write_pmtiles(pmtiles, 11 << 20)
    part = 5 << 20
    state = state_at(tmp_path / "map.sqlite")
    key = "releases/map/2026-11-11/planet.pmtiles"
    upload_id = s3.client.create_multipart_upload(Bucket="bucket", Key=key)["UploadId"]
    with open(pmtiles, "rb") as file:
        s3.client.upload_part(Bucket="bucket", Key=key, UploadId=upload_id, PartNumber=1, Body=file.read(part))
    stat = pmtiles.stat()
    state.set_multipart(s3.describe(), key, f"{stat.st_size}:{int(stat.st_mtime)}:{part}", upload_id)
    sent = []
    original = s3.client.upload_part
    s3.client.upload_part = lambda **kwargs: (sent.append(kwargs["PartNumber"]), original(**kwargs))[1]
    release = mapfile.publish(Publisher(s3, "releases", state, 2, False), pmtiles, "2026-11-11", None, None, part)
    assert sorted(sent) == [2, 3]
    body = s3.client.get_object(Bucket="bucket", Key=key)["Body"].read()
    assert body == pmtiles.read_bytes()
    assert release["sha256"] == __import__("hashlib").sha256(body).hexdigest()
    assert release["tile_type"] == "mlt"
    # Publishing again sends nothing.
    sent.clear()
    mapfile.publish(Publisher(s3, "releases", state, 2, False), pmtiles, "2026-11-11", None, None, part)
    assert sent == []


def write_transit_build(root: Path, build_id=4060):
    """A two-feed transit build and its feed index, as valinor-transit-build writes them."""
    import hashlib

    def put(relative, data):
        path = root / "build" / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)
        return hashlib.sha256(data).hexdigest()

    feeds = []
    for index, feed_id in enumerate(["a", "b"]):
        timetable = f"timetables/{feed_id}.timetable"
        sha = put(timetable, feed_id.encode() * 50)
        snaps = {mode: {"file": f"transfers/snaps/{mode}/{index}.bin",
                        "sha256": put(f"transfers/snaps/{mode}/{index}.bin", f"{mode}{index}".encode())}
                 for mode in ("walking", "cycling")}
        feeds.append({"id": feed_id, "timetable": timetable, "timetable_bytes": 50, "timetable_sha256": sha,
                      "stop_count": 3, "stop_snaps": snaps, "transfer_tiles": {"walking": [[2624, 5721]]}})
    tiles = {}
    for mode in ("walking", "cycling"):
        data = mode.encode() * 10
        put(f"transfers/{mode}/14/2624/5721.bin.zst", data)
        tiles[mode] = [{"x": 2624, "y": 5721, "bytes": len(data)}]
    manifest = {"manifest_id": "00ff", "valhalla_build_id": build_id, "tile_format_version": 1, "zoom": 14,
                "feeds": feeds, "tiles": tiles}
    put("transfers/manifest.json", json.dumps(manifest).encode())
    staging = root / "staging"
    (staging / "index/10").mkdir(parents=True)
    (staging / "feed-index.json").write_text(json.dumps(
        {"manifest_id": "00ff", "feeds": 2, "uncompiled": 0, "index_files": 1}))
    (staging / "feeds.json").write_text("{}")
    (staging / "realtime.json").write_text('{"feeds":[]}')
    (staging / "index/10/22.json").write_text('{"tile":[10,22],"feeds":[]}')
    return root / "build", staging


@pytest.fixture(scope="session")
def pack_bin():
    """cardinal-pack, built from this checkout."""
    import subprocess

    crates = Path(__file__).resolve().parents[2] / "crates"
    subprocess.run(["cargo", "build", "--release", "-q", "-p", "offline_map", "--bin", "cardinal-pack"],
                   cwd=crates, check=True)
    return transit.default_pack_bin()


def read_archive_tile(archive: bytes, z, x, y):
    """A tile's bytes from an archive cardinal-pack wrote (no leaf directories)."""
    import gzip as gz

    def varints(data):
        value = shift = 0
        for byte in data:
            value |= (byte & 0x7F) << shift
            shift += 7
            if not byte & 0x80:
                yield value
                value = shift = 0

    root_offset, root_length = struct.unpack_from("<QQ", archive, 8)
    data_offset = struct.unpack_from("<Q", archive, 56)[0]
    numbers = list(varints(gz.decompress(archive[root_offset:root_offset + root_length])))
    n = numbers[0]
    ids, runs, lengths, offsets = (numbers[1 + i * n:1 + (i + 1) * n] for i in range(4))
    tile_ids = [sum(ids[:i + 1]) for i in range(n)]

    def hilbert(z, x, y):
        acc = ((1 << (2 * z)) - 1) // 3
        d, s = 0, 1 << (z - 1)
        while s > 0:
            rx, ry = int(x & s > 0), int(y & s > 0)
            d += s * s * ((3 * rx) ^ ry)
            if ry == 0:
                if rx == 1:
                    x, y = s - 1 - (x & (s - 1)), s - 1 - (y & (s - 1))
                x, y = y, x
            s >>= 1
        return acc + d

    at, position = 0, {}
    for i in range(n):
        at = at if offsets[i] == 0 and i > 0 else offsets[i] - 1
        position[tile_ids[i]] = (at, lengths[i])
        at += lengths[i]
    start, length = position[hilbert(z, x, y)]
    return archive[data_offset + start:data_offset + start + length]


def test_transit_publishes_against_its_routing_release(tmp_path, pack_bin):
    build, staging = write_transit_build(tmp_path)
    publisher = dir_publisher(tmp_path)
    work = tmp_path / "work"

    def publish(date, routing_date, commit, publisher=publisher):
        return transit.run(publisher, build, staging, date, routing_date, commit, work, pack_bin)

    with pytest.raises(PublishError, match="isn't published"):
        publish("2026-11-11", "2026-11-11", None)
    fake_release(publisher, "routing", "2026-11-10", valhalla_build_id=99)
    with pytest.raises(PublishError, match="Valhalla build 4060"):
        publish("2026-11-11", "2026-11-10", None)
    fake_release(publisher, "routing", "2026-11-11", valhalla_build_id=4060)
    release = publish("2026-11-11", "2026-11-11", "abc")
    assert release["routing_release"] == "2026-11-11" and release["valhalla_build_id"] == 4060
    root = tmp_path / "bucket/releases/transit/2026-11-11"
    assert (root / "timetables/a.timetable").read_bytes() == b"a" * 50
    assert (root / "snaps/cycling/1.bin").read_bytes() == b"cycling1"
    # Transfer tiles are in one archive per mode, not loose.
    assert not (root / "transfers/walking/14").exists()
    archive = (root / "transfers/walking.pmtiles").read_bytes()
    assert archive[:8] == b"PMTiles\x03" and archive[98:100] == bytes([1, 0])
    assert read_archive_tile(archive, 14, 2624, 5721) == b"walking" * 10
    assert release["transfer_archives"]["walking"] == {
        "path": "transfers/walking.pmtiles", "bytes": len(archive),
        "sha256": __import__("hashlib").sha256(archive).hexdigest(), "tiles": 1,
    }
    meta = json.loads((tmp_path / "bucket/.meta/releases/transit/2026-11-11/transfers/walking.pmtiles.json").read_text())
    assert meta["content_type"] == "application/vnd.pmtiles"
    assert json.loads(gzip.decompress((root / "index/10/22.json").read_bytes()))["tile"] == [10, 22]
    assert json.loads(gzip.decompress((root / "manifest/manifest.json").read_bytes()))["manifest_id"] == "00ff"
    # A rerun reuses the packed archives and uploads nothing.
    before = {p: p.stat().st_mtime_ns for p in root.rglob("*")}
    packed = {p: p.stat().st_mtime_ns for p in work.rglob("*")}
    publish("2026-11-11", "2026-11-11", "abc", dir_publisher(tmp_path))
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before
    assert {p: p.stat().st_mtime_ns for p in work.rglob("*")} == packed

    # A dry run of another date packs (reusing the work) but uploads nothing.
    publish("2026-11-13", "2026-11-11", None, dir_publisher(tmp_path, dry_run=True))
    assert not (tmp_path / "bucket/releases/transit/2026-11-13").exists()

    # A transfer tile that isn't the size the manifest gives is refused when packing.
    tile = build / "transfers/cycling/14/2624/5721.bin.zst"
    tile.write_bytes(b"short")
    for path in work.rglob("cycling.*"):
        path.unlink()
    with pytest.raises(PublishError, match="manifest says"):
        publish("2026-11-12", "2026-11-11", None, dir_publisher(tmp_path))
    tile.write_bytes(b"cycling" * 10)

    # A timetable that isn't the one the manifest names is refused.
    (build / "timetables/b.timetable").write_bytes(b"c" * 50)
    with pytest.raises(PublishError, match="SHA-256"):
        publish("2026-11-12", "2026-11-11", None, dir_publisher(tmp_path))


# The poi steps.

from datetime import datetime, timedelta, timezone

from cardinal_publish import poi

T0 = datetime(2026, 10, 5, tzinfo=timezone.utc)


def poi_release(kind, sequence, snapshot, files, previous=True):
    checksum = f"{sequence:064x}"
    return {
        "format": 1, "kind": kind, "sequence": sequence,
        "timestamp": (T0 + timedelta(days=sequence - 100)).isoformat().replace("+00:00", "Z"),
        "next_poi_id": 1000 + sequence, "checksum": checksum,
        "previous": ({"sequence": sequence - 1, "next_poi_id": 999 + sequence, "checksum": f"{sequence - 1:064x}"}
                     if previous else None),
        "snapshot": snapshot, "ruleset": 3, "planet_timestamp": "2026-10-05T00:00:03Z",
        "replication_url": "https://planet.openstreetmap.org/replication/day/", "files": files, "counts": {},
    }


def stage_dir(directory: Path, kind, sequence, snapshot, contents, previous=True):
    import hashlib

    directory.mkdir(parents=True)
    files = {}
    for name, data in contents.items():
        (directory / name).write_bytes(data)
        files[name] = {"size": len(data), "sha256": hashlib.sha256(data).hexdigest()}
    release = poi_release(kind, sequence, snapshot, files, previous)
    (directory / "release.json").write_text(json.dumps(release, indent=2))
    return release


def stage_poi(staging: Path, sequences, snapshot_every=7, first=100):
    """A staging directory as `poi_service export` leaves it: the planet's checkpoint, a delta per
    later one, and a snapshot every `snapshot_every` checkpoints."""
    for sequence in sequences:
        snapshot = first + (sequence - first) // snapshot_every * snapshot_every
        if snapshot == sequence:
            stage_dir(staging / "snapshots" / str(sequence), "snapshot", sequence, sequence, {
                "versions.bin.zst": b"v" * sequence, "pois.bin.zst": b"p" * sequence,
                "status.bin.zst": b"s" * sequence, "checkpoints.json": b"[]",
            }, previous=False)
        if sequence == first:
            stage_dir(staging / str(sequence), "planet", sequence, snapshot, {}, previous=False)
        else:
            stage_dir(staging / str(sequence), "delta", sequence, snapshot, {"delta.bin.zst": b"d" * sequence})


def test_poi_publishes_staged_releases_and_reruns_cleanly(tmp_path):
    staging = tmp_path / "staging"
    stage_poi(staging, range(100, 103))
    # An export in progress is ignored.
    (staging / ".103.partial").mkdir()
    publisher = dir_publisher(tmp_path)
    assert poi.run(publisher, staging, True, 1 << 20) == 102
    bucket = tmp_path / "bucket/releases"
    assert json.loads((bucket / "latest.json").read_text()) == {"poi": 102}
    assert (bucket / "poi/snapshots/100/pois.bin.zst").read_bytes() == b"p" * 100
    assert (bucket / "poi/102/delta.bin.zst").read_bytes() == b"d" * 102
    assert json.loads((bucket / "poi/100/release.json").read_text())["kind"] == "planet"
    meta = json.loads((tmp_path / "bucket/.meta/releases/poi/101/delta.bin.zst.json").read_text())
    assert (meta["content_type"], meta["content_encoding"]) == ("application/octet-stream", None)
    meta = json.loads((tmp_path / "bucket/.meta/releases/poi/101/release.json.json").read_text())
    assert meta["cache_control"] == "public, max-age=300"

    # A rerun uploads nothing; more checkpoints go up on their own.
    before = {p: p.stat().st_mtime_ns for p in bucket.rglob("*") if p.is_file() and "latest" not in p.name}
    stage_poi(staging, range(103, 105), first=100)
    assert poi.run(publisher, staging, False, 1 << 20) == 104
    assert all(p.stat().st_mtime_ns == t for p, t in before.items())
    assert json.loads((bucket / "latest.json").read_text()) == {"poi": 102}

    # Staging that disagrees with what's published is refused.
    release = json.loads((staging / "101/release.json").read_text())
    release["checksum"] = "0" * 64
    (staging / "101/release.json").write_text(json.dumps(release))
    with pytest.raises(PublishError, match="other contents"):
        poi.run(publisher, staging, False, 1 << 20)


def test_poi_needs_the_snapshot_and_previous_checkpoint(tmp_path):
    staging = tmp_path / "staging"
    stage_poi(staging, range(100, 104))
    import shutil

    shutil.rmtree(staging / "snapshots/100")
    with pytest.raises(PublishError, match="snapshot 100"):
        poi.run(dir_publisher(tmp_path), staging, False, 1 << 20)
    staging = tmp_path / "staging2"
    stage_poi(staging, [100, 101, 103])
    with pytest.raises(PublishError, match="follows 102"):
        poi.run(dir_publisher(tmp_path / "other"), staging, False, 1 << 20)


def test_poi_dry_run_writes_nothing(tmp_path):
    staging = tmp_path / "staging"
    stage_poi(staging, range(100, 103))
    poi.run(dir_publisher(tmp_path, dry_run=True), staging, True, 1 << 20)
    assert not (tmp_path / "bucket").exists()


def published_poi(bucket: Path):
    root = bucket / "releases/poi"
    dailies = sorted(int(p.name) for p in root.iterdir() if p.name.isdigit())
    snapshots = sorted(int(p.name) for p in (root / "snapshots").iterdir())
    return dailies, snapshots


def test_poi_prune_keeps_four_weeks_and_their_snapshots(tmp_path):
    staging = tmp_path / "staging"
    stage_poi(staging, range(100, 145))  # 45 days, snapshots at 100, 107, ..., 142
    publisher = dir_publisher(tmp_path)
    poi.run(publisher, staging, False, 1 << 20)
    latest.run(publisher, {"poi": 110})

    # A dry run deletes nothing.
    doomed = poi.prune(dir_publisher(tmp_path, dry_run=True), 28)
    assert published_poi(tmp_path / "bucket") == (list(range(100, 145)), list(range(100, 143, 7)))
    assert "poi/100/" in doomed and "poi/110/" not in doomed

    poi.prune(publisher, 28)
    dailies, snapshots = published_poi(tmp_path / "bucket")
    # 144 is the newest; 116 is 28 days older, and restores from snapshot 114
    # with delta 115. 110 is what latest.json names, restored from 107 with
    # 108 and 109.
    assert dailies == [108, 109, 110] + list(range(115, 145))
    assert snapshots == [107, 114, 121, 128, 135, 142]
    # Every checkpoint left can be restored: its snapshot and every delta after it are there.
    for sequence in dailies:
        release = json.loads((tmp_path / f"bucket/releases/poi/{sequence}/release.json").read_text())
        assert release["snapshot"] in snapshots
        assert set(range(release["snapshot"] + 1, sequence + 1)) <= set(dailies), sequence
    assert not (tmp_path / "bucket/releases/poi/100").exists()
    assert not (tmp_path / "bucket/.meta/releases/poi/100").exists()
    # Pruning again changes nothing.
    assert poi.prune(publisher, 28) == []


def test_poi_prune_keeps_the_canary_restore_chain(tmp_path):
    staging = tmp_path / "staging"
    stage_poi(staging, range(100, 115))
    publisher = dir_publisher(tmp_path)
    poi.run(publisher, staging, False, 1 << 20)
    latest.run(publisher, {"poi": 114})
    latest.run(publisher, {"poi": 102}, canary=True)
    poi.prune(publisher, 1)
    dailies, snapshots = published_poi(tmp_path / "bucket")
    assert 100 in snapshots
    assert {101, 102} <= set(dailies)
    assert 103 not in dailies


def test_poi_prune_works_on_a_staging_directory(tmp_path):
    staging = tmp_path / "staging"
    stage_poi(staging, range(100, 140))
    publisher = Publisher(DirTarget(staging), "", None, 4, False)
    poi.prune(publisher, 28, base="")
    dailies = sorted(int(p.name) for p in staging.iterdir() if p.name.isdigit())
    # 111 is 28 days before 139, and restores from 107.
    assert dailies == list(range(108, 140))
    assert sorted(int(p.name) for p in (staging / "snapshots").iterdir()) == [107, 114, 121, 128, 135]


def test_latest_names_a_poi_checkpoint_without_pairing(tmp_path):
    publisher = dir_publisher(tmp_path)
    fake_release(publisher, "map", "2026-11-11")
    stage_poi(tmp_path / "staging", range(100, 102))
    poi.run(publisher, tmp_path / "staging", False, 1 << 20)
    assert latest.run(publisher, {"map": "2026-11-11", "poi": "101"}) == {"map": "2026-11-11", "poi": 101}
    with pytest.raises(PublishError, match="isn't published"):
        latest.run(publisher, {"poi": "102"})
    with pytest.raises(PublishError, match="replication sequence"):
        latest.run(publisher, {"poi": "2026-11-11"})


def test_poi_on_s3(tmp_path, s3):
    staging = tmp_path / "staging"
    stage_poi(staging, range(100, 140))
    publisher = Publisher(s3, "releases", state_at(tmp_path / "state.sqlite"), 4, False)
    # Snapshot files this big go up as a multipart upload.
    big = staging / "snapshots/135/pois.bin.zst"
    big.write_bytes(b"P" * (6 << 20))
    release = json.loads((staging / "snapshots/135/release.json").read_text())
    import hashlib

    release["files"]["pois.bin.zst"] = {"size": 6 << 20, "sha256": hashlib.sha256(big.read_bytes()).hexdigest()}
    (staging / "snapshots/135/release.json").write_text(json.dumps(release))
    old_large = poi.LARGE_FILE
    poi.LARGE_FILE = 1 << 20
    try:
        # S3's smallest part is 5 MiB.
        assert poi.run(publisher, staging, True, 5 << 20) == 139
    finally:
        poi.LARGE_FILE = old_large
    body = s3.client.get_object(Bucket="bucket", Key="releases/poi/snapshots/135/pois.bin.zst")["Body"].read()
    assert body == b"P" * (6 << 20)
    poi.prune(publisher, 28)
    keys = s3.list("releases/poi/")
    assert "releases/poi/107/release.json" not in keys and "releases/poi/108/delta.bin.zst" in keys
    assert not any(k.startswith("releases/poi/snapshots/100/") for k in keys)
    assert "releases/poi/snapshots/107/versions.bin.zst" in keys


from cardinal_publish import geocoder


def write_sqfs(path: Path, size=200_000, fill=b"z"):
    """Enough of a SquashFS image for the steps' check: its magic and major version 4."""
    data = bytearray(fill * size)
    data[0:4] = b"hsqs"
    data[28:30] = (4).to_bytes(2, "little")
    path.write_bytes(bytes(data))
    return bytes(data)


def test_routing_publishes_its_image_beside_the_loose_tiles(tmp_path):
    import hashlib

    tar = tmp_path / "tiles.tar"
    write_tar(tar, SEATTLE)
    image = tmp_path / "routing.sqfs"
    data = write_sqfs(image)
    release = routing.run(dir_publisher(tmp_path), tar, "2026-11-11", None, None, image, 1 << 16)
    root = tmp_path / "bucket/releases/routing/2026-11-11"
    assert (root / "routing.sqfs").read_bytes() == data
    assert release["image"] == {
        "file": "routing.sqfs", "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest(),
    }
    assert (root / "tiles" / tile_name(SEATTLE[0])).exists()

    # A rerun checks the image too, and needs it to.
    routing.run(dir_publisher(tmp_path), tar, "2026-11-11", None, None, image, 1 << 16)
    with pytest.raises(PublishError, match="pass --image"):
        routing.run(dir_publisher(tmp_path), tar, "2026-11-11", None, None)
    other = tmp_path / "other.sqfs"
    write_sqfs(other, fill=b"y")
    with pytest.raises(PublishError, match="next release of the day"):
        routing.run(dir_publisher(tmp_path), tar, "2026-11-11", None, None, other, 1 << 16)
    assert (root / "routing.sqfs").read_bytes() == data


def test_routing_refuses_an_image_that_isnt_squashfs(tmp_path):
    tar = tmp_path / "tiles.tar"
    write_tar(tar, SEATTLE)
    # Not named as an image.
    misnamed = tmp_path / "routing.btrfs"
    write_sqfs(misnamed)
    with pytest.raises(PublishError, match=r"pass the build's routing.sqfs"):
        routing.run(dir_publisher(tmp_path), tar, "2026-11-11", None, None, misnamed, 1 << 16)
    # Named as one, but without the magic.
    other = tmp_path / "other.sqfs"
    other.write_bytes(b"x" * 200_000)
    with pytest.raises(PublishError, match="no superblock magic"):
        routing.run(dir_publisher(tmp_path), tar, "2026-11-11", None, None, other, 1 << 16)
    # SquashFS 3.
    old = tmp_path / "old.sqfs"
    data = bytearray(write_sqfs(old))
    data[28:30] = (3).to_bytes(2, "little")
    old.write_bytes(bytes(data))
    with pytest.raises(PublishError, match="SquashFS 3, not 4"):
        routing.run(dir_publisher(tmp_path), tar, "2026-11-11", None, None, old, 1 << 16)
    # Nothing was uploaded: the image is checked before the tiles.
    assert not (tmp_path / "bucket/releases/routing/2026-11-11").exists()


def test_geocoder_archive_publishes_exact_ranges_without_changing_phone_releases(tmp_path):
    import hashlib

    path = tmp_path / "planet.tar"
    parts = {"pack/CURRENT": b"v1\n", "pack/generations/v1/pack.ogp": b"places" * 12000,
             "pack/generations/v1/pack.ogp.places": b"table", "catalog.sqfs": b"hsqs" + bytes(32)}
    with tarfile.open(path, "w") as tar:
        for name, content in parts.items():
            info = tarfile.TarInfo(name)
            info.size = len(content)
            tar.addfile(info, io.BytesIO(content))

    def publish():
        return geocoder.run(dir_publisher(tmp_path), None, None, "2026-12-23", None, None,
                            1 << 16, archive=path)

    release = publish()
    folder = tmp_path / "bucket/releases/geocoder/2026-12-23"
    raw = (folder / "geocoder.tar").read_bytes()
    assert raw == path.read_bytes()
    assert "image" not in release and "tagger" not in release
    archive = json.loads((folder / "release.json").read_text())["archive"]
    assert archive["format"] == "cardinal-geocoder-v1"
    assert archive["sha256"] == hashlib.sha256(raw).hexdigest()
    assert archive["bytes"] == len(raw)
    assert set(archive["members"]) == set(parts)
    for name, entry in archive["members"].items():
        start = entry["offset"]
        assert raw[start:start + entry["bytes"]] == parts[name]
        assert entry["sha256"] == hashlib.sha256(parts[name]).hexdigest()
    publish()
    path.write_bytes(raw.replace(b"table", b"other"))
    with pytest.raises(PublishError, match="next release"):
        publish()
    assert (folder / "geocoder.tar").read_bytes() == raw


def test_geocoder_archive_rejects_mixed_formats_and_links(tmp_path):
    path = tmp_path / "planet.tar"
    with tarfile.open(path, "w") as tar:
        link = tarfile.TarInfo("pack/CURRENT")
        link.type = tarfile.SYMTYPE
        link.linkname = "../other"
        tar.addfile(link)
    with pytest.raises(PublishError, match="invalid geocoder archive"):
        geocoder.run(dir_publisher(tmp_path), None, None, "2026-12-23", None, None, 1 << 16, archive=path)
    with pytest.raises(PublishError, match="cannot be combined"):
        geocoder.run(dir_publisher(tmp_path), path, path, "2026-12-23", None, None, 1 << 16, archive=path)
    assert not (tmp_path / "bucket/releases/geocoder").exists()


def test_geocoder_publishes_the_image_with_its_schema_version(tmp_path):
    image = tmp_path / "geocoder.sqfs"
    data = write_sqfs(image)
    metadata = tmp_path / "geocoder.json"
    metadata.write_text(json.dumps({"schema_version": 7}))
    release = geocoder.run(dir_publisher(tmp_path), image, metadata, "2026-11-14", "planet-261005", "abc", 1 << 16)
    root = tmp_path / "bucket/releases/geocoder/2026-11-14"
    assert (root / "geocoder.sqfs").read_bytes() == data
    assert release["schema_version"] == 7
    on_disk = json.loads((root / "release.json").read_text())
    assert on_disk["image"]["bytes"] == len(data)

    before = {p: p.stat().st_mtime_ns for p in root.rglob("*")}
    geocoder.run(dir_publisher(tmp_path), image, metadata, "2026-11-14", "planet-261005", "abc", 1 << 16)
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before

    other = tmp_path / "other.sqfs"
    write_sqfs(other, fill=b"y")
    with pytest.raises(PublishError, match="next release of the day"):
        geocoder.run(dir_publisher(tmp_path), other, metadata, "2026-11-14", "planet-261005", "abc", 1 << 16)


def test_geocoder_refuses_what_isnt_a_squashfs_image(tmp_path):
    metadata = tmp_path / "geocoder.json"
    metadata.write_text(json.dumps({"schema_version": 7}))
    image = tmp_path / "geocoder.sqfs"
    image.write_bytes(b"x" * 200_000)
    with pytest.raises(PublishError, match="isn't a SquashFS image"):
        geocoder.run(dir_publisher(tmp_path), image, metadata, "2026-11-14", None, None, 1 << 16)
    write_sqfs(image)
    metadata.write_text("{}")
    with pytest.raises(PublishError, match="schema_version"):
        geocoder.run(dir_publisher(tmp_path), image, metadata, "2026-11-14", None, None, 1 << 16)
    assert not (tmp_path / "bucket/releases/geocoder").exists()


def test_images_on_s3(tmp_path, s3):
    tar = tmp_path / "tiles.tar"
    write_tar(tar, SEATTLE)
    image = tmp_path / "routing.sqfs"
    write_sqfs(image, size=12 << 20)
    publisher = Publisher(s3, "releases", state_at(tmp_path / "state.sqlite"), 4, False)
    # moto's buckets outlive each test's server, so this uses a date no other test does.
    routing.run(publisher, tar, "2026-11-20", None, None, image, 5 << 20)
    body = s3.client.get_object(Bucket="bucket", Key="releases/routing/2026-11-20/routing.sqfs")["Body"].read()
    assert body == image.read_bytes()


def write_models(root: Path, languages=("eng", "deu"), fill=b"m"):
    """A build's tagger.model and categories/ of LANG.amcats, each with its own bytes."""
    tagger = root / "tagger.model"
    tagger.write_bytes(b"tagger" + fill * 3000)
    categories = root / "categories"
    categories.mkdir(exist_ok=True)
    for i, language in enumerate(languages):
        (categories / f"{language}.amcats").write_bytes(language.encode() + fill * (1000 + i))
    return tagger, categories


def test_geocoder_publishes_phone_models_loose_beside_the_image(tmp_path):
    import hashlib

    image = tmp_path / "geocoder.sqfs"
    write_sqfs(image)
    metadata = tmp_path / "geocoder.json"
    metadata.write_text(json.dumps({"schema_version": 8}))
    tagger, categories = write_models(tmp_path)

    def run(**overrides):
        args = {"image": image, "metadata": metadata, "tagger": tagger, "categories": categories, **overrides}
        return geocoder.run(dir_publisher(tmp_path), args["image"], args["metadata"], "2026-11-14", "planet",
                            "abc", 1 << 16, args["tagger"], args["categories"])

    release = run()
    bucket = tmp_path / "bucket"
    root = bucket / "releases/geocoder/2026-11-14"
    for key, path in (("tagger.model", tagger), ("categorical/eng.amcats", categories / "eng.amcats"),
                      ("categorical/deu.amcats", categories / "deu.amcats")):
        assert (root / key).read_bytes() == path.read_bytes()
        meta = json.loads((bucket / ".meta/releases/geocoder/2026-11-14" / (key + ".json")).read_text())
        assert meta["sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()
        assert meta["content_type"] == "application/octet-stream" and meta["content_encoding"] is None
    assert release["tagger"] == {"file": "tagger.model", "bytes": tagger.stat().st_size,
                                 "sha256": hashlib.sha256(tagger.read_bytes()).hexdigest()}
    assert sorted(release["categorical"]) == ["deu", "eng"]
    assert release["categorical"]["eng"]["file"] == "categorical/eng.amcats"
    assert release["schema_version"] == 8 and release["image"]["file"] == "geocoder.sqfs"
    assert json.loads((root / "release.json").read_text())["categorical"] == release["categorical"]

    # A rerun only checks, and needs the models to.
    before = {p: p.stat().st_mtime_ns for p in root.rglob("*")}
    run()
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before
    with pytest.raises(PublishError, match="pass --tagger"):
        run(tagger=None, categories=None)
    with pytest.raises(PublishError, match="pass --image"):
        run(image=None, metadata=None)
    (categories / "eng.amcats").write_bytes(b"retrained")
    with pytest.raises(PublishError, match="next release of the day"):
        run()
    (categories / "fra.amcats").write_bytes(b"new language")
    with pytest.raises(PublishError, match="next release of the day"):
        run()
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before


def test_geocoder_models_alone_and_their_checks(tmp_path):
    tagger, categories = write_models(tmp_path)
    publisher = dir_publisher(tmp_path)
    with pytest.raises(PublishError, match="needs --image and --metadata, or --tagger"):
        geocoder.run(publisher, None, None, "2026-11-14", None, None, 1 << 16)
    with pytest.raises(PublishError, match="--categories needs --tagger"):
        geocoder.run(publisher, None, None, "2026-11-14", None, None, 1 << 16, None, categories)
    with pytest.raises(PublishError, match="go together"):
        geocoder.run(publisher, tmp_path / "geocoder.sqfs", None, "2026-11-14", None, None, 1 << 16, tagger)
    (categories / "README").write_text("not a model")
    with pytest.raises(PublishError, match="isn't a categorical model"):
        geocoder.run(publisher, None, None, "2026-11-14", None, None, 1 << 16, tagger, categories)
    (categories / "README").unlink()
    assert not (tmp_path / "bucket/releases/geocoder").exists()

    # The tagger alone is a release a phone can use, without categorical models.
    release = geocoder.run(publisher, None, None, "2026-11-14", None, None, 1 << 16, tagger)
    assert release["categorical"] == {} and "image" not in release
    root = tmp_path / "bucket/releases/geocoder/2026-11-14"
    assert sorted(p.name for p in root.iterdir()) == ["release.json", "tagger.model"]


def test_geocoder_dry_run_writes_nothing(tmp_path):
    tagger, categories = write_models(tmp_path)
    release = geocoder.run(dir_publisher(tmp_path, dry_run=True), None, None, "2026-11-14", None, None, 1 << 16,
                           tagger, categories)
    assert sorted(release["categorical"]) == ["deu", "eng"]
    assert not (tmp_path / "bucket").exists()


def test_latest_names_a_geocoder_release_with_models_and_keeps_the_other_keys(tmp_path):
    publisher = dir_publisher(tmp_path)
    fake_release(publisher, "map", "2026-11-11")
    fake_release(publisher, "poi", "101")
    latest.run(publisher, {"map": "2026-11-11", "poi": "101"})
    image = tmp_path / "geocoder.sqfs"
    write_sqfs(image)
    metadata = tmp_path / "geocoder.json"
    metadata.write_text(json.dumps({"schema_version": 8}))
    geocoder.run(publisher, image, metadata, "2026-11-14", None, None, 1 << 16)
    with pytest.raises(PublishError, match="no phone models"):
        latest.run(publisher, {"geocoder": "2026-11-14"})
    with pytest.raises(PublishError, match="isn't published"):
        latest.run(publisher, {"geocoder": "2026-11-15"})
    tagger, categories = write_models(tmp_path)
    geocoder.run(publisher, image, metadata, "2026-11-14.1", None, None, 1 << 16, tagger, categories)
    expected = {"map": "2026-11-11", "poi": 101, "geocoder": "2026-11-14.1"}
    assert latest.run(publisher, {"geocoder": "2026-11-14.1"}) == expected
    assert json.loads((tmp_path / "bucket/releases/latest.json").read_text()) == expected
    # Naming another kind later keeps the geocoder.
    fake_release(publisher, "map", "2026-11-12")
    assert latest.run(publisher, {"map": "2026-11-12"})["geocoder"] == "2026-11-14.1"


def test_geocoder_models_on_s3_carry_their_sha256(tmp_path, s3):
    import hashlib

    tagger, categories = write_models(tmp_path)
    publisher = Publisher(s3, "releases", state_at(tmp_path / "state.sqlite"), 4, False)
    # moto's buckets outlive each test's server, so this uses a date no other test does.
    geocoder.run(publisher, None, None, "2026-11-21", None, None, 5 << 20, tagger, categories)
    for key, path in (("tagger.model", tagger), ("categorical/eng.amcats", categories / "eng.amcats")):
        head = s3.client.head_object(Bucket="bucket", Key=f"releases/geocoder/2026-11-21/{key}")
        assert head["ContentLength"] == path.stat().st_size
        assert head["Metadata"]["sha256"] == hashlib.sha256(path.read_bytes()).hexdigest()
        assert head["ContentType"] == "application/octet-stream"
    latest.run(publisher, {"geocoder": "2026-11-21"})
    assert json.loads(s3.get("releases/latest.json"))["geocoder"] == "2026-11-21"


from cardinal_publish import wof


def write_wof(path: Path, filler=0, label="a"):
    """A SQLite database with the tables wof_service reads, and `filler` bytes of padding."""
    import sqlite3

    connection = sqlite3.connect(path)
    connection.executescript(
        "CREATE TABLE place (source, id, class, type); CREATE TABLE property (source, id, key, value);"
        "CREATE TABLE name (source, id, lang, tag, abbr, name);"
        "CREATE TABLE hierarchy (parent_source, parent_id, child_source, child_id, depth, branch);"
        "CREATE TABLE geometry (source, id, role, geom); CREATE TABLE shard (source, id, role, element, geom);"
        "CREATE VIRTUAL TABLE idx_geometry_geom USING rtree(pkid, xmin, xmax, ymin, ymax);"
        "CREATE VIRTUAL TABLE idx_shard_geom USING rtree(pkid, xmin, xmax, ymin, ymax);"
        "CREATE TABLE filler (data BLOB);"
    )
    connection.execute("INSERT INTO place VALUES ('wof', '1', 'common', ?)", (label,))
    if filler:
        connection.execute("INSERT INTO filler VALUES (randomblob(?))", (filler,))
    connection.commit()
    connection.close()
    return path.read_bytes()


def test_wof_publishes_the_database_and_reruns_cleanly(tmp_path):
    import hashlib

    database = tmp_path / "whosonfirst-data-admin-latest.spatial.db"
    data = write_wof(database, filler=300_000)
    release = wof.run(dir_publisher(tmp_path), database, "2026-11-17", "whosonfirst-data-admin-latest", 1 << 16)
    bucket = tmp_path / "bucket"
    root = bucket / "releases/wof/2026-11-17"
    assert (root / "whosonfirst-data-admin.spatial.db").read_bytes() == data
    expected = {"file": "whosonfirst-data-admin.spatial.db", "bytes": len(data),
                "sha256": hashlib.sha256(data).hexdigest()}
    assert release["database"] == expected
    on_disk = json.loads((root / "release.json").read_text())
    assert (on_disk["kind"], on_disk["date"], on_disk["database"]) == ("wof", "2026-11-17", expected)
    meta = json.loads((bucket / ".meta/releases/wof/2026-11-17/whosonfirst-data-admin.spatial.db.json").read_text())
    assert (meta["content_type"], meta.get("content_encoding")) == ("application/octet-stream", None)
    # Nothing names a wof release in latest.json: servers pin one.
    assert not (bucket / "releases/latest.json").exists()

    before = {p: p.stat().st_mtime_ns for p in root.rglob("*")}
    wof.run(dir_publisher(tmp_path), database, "2026-11-17", "whosonfirst-data-admin-latest", 1 << 16)
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before

    other = tmp_path / "other.spatial.db"
    write_wof(other, filler=300_000, label="b")
    with pytest.raises(PublishError, match="next release of the day"):
        wof.run(dir_publisher(tmp_path), other, "2026-11-17", "whosonfirst-data-admin-latest", 1 << 16)
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before
    wof.run(dir_publisher(tmp_path), other, "2026-11-17.1", "whosonfirst-data-admin-latest", 1 << 16)


def test_wof_refuses_what_isnt_a_wof_database(tmp_path):
    import sqlite3

    database = tmp_path / "wof.spatial.db"
    with pytest.raises(PublishError, match="no database"):
        wof.run(dir_publisher(tmp_path), database, "2026-11-17", None, 1 << 16)
    database.write_bytes(b"BZh91AY&SY" + b"x" * 1000)  # a .bz2 that wasn't decompressed
    with pytest.raises(PublishError, match="isn't a SQLite database"):
        wof.run(dir_publisher(tmp_path), database, "2026-11-17", None, 1 << 16)
    database.unlink()
    connection = sqlite3.connect(database)
    connection.execute("CREATE TABLE place (id)")
    connection.close()
    with pytest.raises(PublishError, match="has no property, name"):
        wof.run(dir_publisher(tmp_path), database, "2026-11-17", None, 1 << 16)
    assert not (tmp_path / "bucket/releases/wof").exists()


def test_wof_dry_run_writes_nothing(tmp_path):
    database = tmp_path / "wof.spatial.db"
    write_wof(database)
    release = wof.run(dir_publisher(tmp_path, dry_run=True), database, "2026-11-17", None, 1 << 16)
    assert release["database"]["bytes"] == database.stat().st_size
    assert not (tmp_path / "bucket/releases/wof").exists()


def test_wof_on_s3_records_the_sha256_of_a_multipart_upload(tmp_path, s3):
    import hashlib

    database = tmp_path / "wof.spatial.db"
    data = write_wof(database, filler=12 << 20)
    publisher = Publisher(s3, "releases", state_at(tmp_path / "state.sqlite"), 4, False)
    wof.run(publisher, database, "2026-11-22", None, 5 << 20)
    key = "releases/wof/2026-11-22/whosonfirst-data-admin.spatial.db"
    assert s3.client.get_object(Bucket="bucket", Key=key)["Body"].read() == data
    release = json.loads(s3.get("releases/wof/2026-11-22/release.json"))
    assert release["database"]["sha256"] == hashlib.sha256(data).hexdigest()


# The image step.

from cardinal_publish import server_image


def test_image_publishes_a_routing_image_on_its_own(tmp_path):
    import hashlib

    publisher = dir_publisher(tmp_path)
    image = tmp_path / "routing.sqfs"
    data = write_sqfs(image)
    with pytest.raises(PublishError, match="isn't published"):
        server_image.run(publisher, "routing", image, "2026-12-03", "2026-11-11", "abc", 1 << 16)
    fake_release(publisher, "routing", "2026-11-11", valhalla_build_id=57897)
    release = server_image.run(publisher, "routing", image, "2026-12-03", "2026-11-11", "abc", 1 << 16)
    root = tmp_path / "bucket/releases/routing-image/2026-12-03"
    assert sorted(p.name for p in root.iterdir()) == ["release.json", "routing.sqfs"]
    assert (root / "routing.sqfs").read_bytes() == data
    assert release["kind"] == "routing-image" and release["routing_release"] == "2026-11-11"
    assert release["valhalla_build_id"] == 57897
    assert release["image"] == {"file": "routing.sqfs", "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
    # The routing release it came from is untouched.
    assert not (tmp_path / "bucket/releases/routing/2026-11-11/tiles").exists()

    # A rerun checks; another image on the same date is refused.
    before = {p: p.stat().st_mtime_ns for p in root.rglob("*")}
    server_image.run(dir_publisher(tmp_path), "routing", image, "2026-12-03", "2026-11-11", "abc", 1 << 16)
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before
    other = tmp_path / "other.sqfs"
    write_sqfs(other, fill=b"y")
    with pytest.raises(PublishError, match="next release of the day"):
        server_image.run(dir_publisher(tmp_path), "routing", other, "2026-12-03", "2026-11-11", "abc", 1 << 16)


def test_image_pairs_a_transit_image_with_its_routing_release(tmp_path):
    publisher = dir_publisher(tmp_path)
    fake_release(publisher, "transit", "2026-11-12", manifest_id="00ff", valhalla_build_id=57897,
                 routing_release="2026-11-11")
    image = tmp_path / "transit.sqfs"
    write_sqfs(image)
    release = server_image.run(publisher, "transit", image, "2026-12-03", "2026-11-12", None, 1 << 16)
    assert release["transit_release"] == "2026-11-12" and release["routing_release"] == "2026-11-11"
    assert release["manifest_id"] == "00ff" and release["valhalla_build_id"] == 57897
    # The image must be named for its kind.
    misnamed = tmp_path / "transit.img"
    write_sqfs(misnamed)
    with pytest.raises(PublishError, match="pass the build's transit.sqfs"):
        server_image.run(publisher, "transit", misnamed, "2026-12-04", "2026-11-12", None, 1 << 16)
    with pytest.raises(PublishError, match="only routing, transit"):
        server_image.run(publisher, "geocoder", image, "2026-12-04", "2026-11-12", None, 1 << 16)


# The schedule-priors steps.

from cardinal_publish import priors


def write_priors_run(root: Path, published="2026-12-05", regions=(2984, 3074), previous=None, label="a"):
    """A run directory as `valinor-schedule-priors image` leaves it, packed with mksquashfs."""
    import shutil
    import subprocess

    if not shutil.which("mksquashfs") or not shutil.which("unsquashfs"):
        pytest.skip("needs mksquashfs and unsquashfs (squashfs-tools)")
    tree = root / "image"
    (tree / "regions").mkdir(parents=True)
    for region in regions:
        (tree / f"regions/{region}.json").write_text(json.dumps({"region": region, "label": label}))
    manifest = {
        "format": "valinor_speed_profile_image", "version": 1, "profile_version": 4, "published": published,
        "rim_districts": 1, "description": "Traffic priors from static transit schedules",
        "source": {"job": "valinor-schedule-priors", "versions": {"fit": 4}, "tiles": "build-1",
                   "feed_set": {"feeds": 3, "sha256": "ab"}},
        "regions": [{"region": region, "file": f"regions/{region}.json"} for region in regions],
    }
    (tree / "manifest.json").write_text(json.dumps(manifest, indent=2))
    checks = {
        "published": published, "feed_set": {"feeds": 3, "sha256": "ab"},
        "files": [{"region": region, "rim": [], "bytes": 10} for region in regions], "loads": True,
        "self_sufficiency": {"regions": len(regions), "points": 8, "compared": 320, "mismatches": 0,
                             "first_mismatches": []},
        "held_out": {"covered_patterns": 50, "file": 0.1, "no_time_of_day": 0.14, "passes": True, "refusal": None},
        "previous": previous or {"status": "not_given"}, "refused": False, "refusals": [],
    }
    (root / "checks.json").write_text(json.dumps(checks))
    subprocess.run(["mksquashfs", str(tree), str(root / "priors.sqfs"), "-noappend", "-quiet", "-no-progress",
                    "-all-root", "-mkfs-time", "0", "-all-time", "0"], check=True, capture_output=True)
    return root


def edit_checks(run: Path, **fields):
    checks = json.loads((run / "checks.json").read_text())
    checks.update(fields)
    (run / "checks.json").write_text(json.dumps(checks))


def compared(published, flagged=()):
    return {"status": "compared", "published": published, "regions": 2, "gained": [], "lost": [],
            "depths_compared": 45, "depths_changed": len(flagged), "largest": list(flagged), "flag_above": 0.3,
            "flagged": list(flagged)}


def test_schedule_priors_publishes_the_image_and_points_at_it_on_its_own_step(tmp_path):
    import hashlib

    run = write_priors_run(tmp_path / "run")
    data = (run / "priors.sqfs").read_bytes()
    release = priors.run(dir_publisher(tmp_path), run, "2026-12-11", "abc", 1 << 16)
    bucket = tmp_path / "bucket/releases"
    root = bucket / "schedule-priors/2026-12-11"
    assert sorted(p.name for p in root.iterdir()) == ["priors.sqfs", "release.json"]
    assert (root / "priors.sqfs").read_bytes() == data
    assert release == json.loads((root / "release.json").read_text())
    assert release["image"] == {"file": "priors.sqfs", "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}
    assert (release["kind"], release["reference_date"], release["regions"]) == ("schedule-priors", "2026-12-05", 2)
    assert (release["image_version"], release["profile_version"], release["rim_districts"]) == (1, 4, 1)
    assert release["feed_set"] == {"feeds": 3, "sha256": "ab"} and release["tiles"] == "build-1"
    assert release["checks"] == {"speeds_compared": 320, "previous": {"status": "not_given"},
                                 "held_out": {"patterns": 50, "files": 0.1, "no_time_of_day": 0.14}}
    # Uploading points nothing anywhere, and phones' latest.json never names priors.
    assert not (bucket / "schedule-priors/latest.json").exists()
    assert not (bucket / "latest.json").exists()

    with pytest.raises(PublishError, match="isn't published"):
        priors.point(dir_publisher(tmp_path), "2026-12-10")
    pointer = priors.point(dir_publisher(tmp_path), "2026-12-11")
    # As valinor-sif's SpeedProfilePointer reads it: these keys and no others, the file relative.
    assert pointer == {"format": "valinor_speed_profile_pointer", "version": 1, "file": "2026-12-11/priors.sqfs"}
    assert json.loads((bucket / "schedule-priors/latest.json").read_text()) == pointer
    meta = json.loads((tmp_path / "bucket/.meta/releases/schedule-priors/latest.json.json").read_text())
    assert meta["cache_control"] == "public, max-age=60"

    # A rerun checks and changes nothing, though the release is now the latest; other contents
    # on the same date are refused.
    before = {p: p.stat().st_mtime_ns for p in (bucket / "schedule-priors").rglob("*")}
    priors.run(dir_publisher(tmp_path), run, "2026-12-11", "abc", 1 << 16)
    priors.point(dir_publisher(tmp_path), "2026-12-11")
    assert {p: p.stat().st_mtime_ns for p in (bucket / "schedule-priors").rglob("*")} == before
    other = write_priors_run(tmp_path / "other", label="b")
    with pytest.raises(PublishError, match="next release of the day"):
        priors.run(dir_publisher(tmp_path), other, "2026-12-11", "abc", 1 << 16, accept_uncompared=True)


def test_schedule_priors_refuses_what_the_jobs_checks_didnt_pass(tmp_path):
    publisher = dir_publisher(tmp_path)

    def refused(run, match):
        with pytest.raises(PublishError, match=match):
            priors.run(publisher, run, "2026-12-11", None, 1 << 16)

    refused(tmp_path / "missing", "no image at")
    # A refused run: its image and tree have other names.
    run = write_priors_run(tmp_path / "refused")
    (run / "priors.sqfs").rename(run / "priors.refused.sqfs")
    refused(run, "refused this run's image")
    # An image beside a refused one, as a copy by hand could leave it.
    (run / "priors.sqfs").write_bytes((run / "priors.refused.sqfs").read_bytes())
    refused(run, "refused this run's image")

    run = write_priors_run(tmp_path / "said-refused")
    edit_checks(run, refused=True, refusals=["x"])
    refused(run, "checks refused the image")
    run = write_priors_run(tmp_path / "held-out")
    edit_checks(run, held_out={"passes": False})
    refused(run, "held-out patterns")
    run = write_priors_run(tmp_path / "self")
    edit_checks(run, self_sufficiency={"compared": 0, "mismatches": 0})
    refused(run, "enough on its own")
    run = write_priors_run(tmp_path / "no-checks")
    (run / "checks.json").unlink()
    refused(run, "no checks at")
    run = write_priors_run(tmp_path / "old-checks")
    (run / "checks.json").write_text("{}")
    refused(run, "has no refused")

    # An image that isn't the tree's: another run's, copied in.
    run = write_priors_run(tmp_path / "mixed")
    other = write_priors_run(tmp_path / "mixed-other", regions=(2984, 2991))
    (run / "priors.sqfs").write_bytes((other / "priors.sqfs").read_bytes())
    refused(run, "aren't of one run")
    # Checks of another date than the tree's.
    run = write_priors_run(tmp_path / "dates")
    edit_checks(run, published="2026-11-28")
    refused(run, "aren't of one run")
    # Not an image at all.
    run = write_priors_run(tmp_path / "not-sqfs")
    (run / "priors.sqfs").write_bytes(b"x" * 100)
    refused(run, "isn't a SquashFS image")
    assert not (tmp_path / "bucket/releases/schedule-priors").exists()


def test_schedule_priors_wants_a_person_for_flags_and_for_an_image_not_compared(tmp_path):
    publisher = dir_publisher(tmp_path)
    first = write_priors_run(tmp_path / "first")
    priors.run(publisher, first, "2026-12-11", None, 1 << 16)

    # Until a release is the latest, there is nothing a run must have been compared with.
    second = write_priors_run(tmp_path / "second", published="2026-12-12")
    priors.run(publisher, second, "2026-12-12", None, 1 << 16)
    priors.point(publisher, "2026-12-11")

    # Once one is: a run not compared, or compared with an image of another date, is refused.
    third = write_priors_run(tmp_path / "third", published="2026-12-19")
    with pytest.raises(PublishError, match="wasn't compared with it"):
        priors.run(publisher, third, "2026-12-19", None, 1 << 16)
    edit_checks(third, previous=compared("2026-11-28"))
    with pytest.raises(PublishError, match="compared with an image of 2026-11-28.*is of 2026-12-05"):
        priors.run(publisher, third, "2026-12-19", None, 1 << 16)
    # A depth that moved far needs a person, whatever it was compared with.
    change = {"region": 3074, "class": "primary", "period": "weekday_pm", "previous": 0.2, "depth": 0.61,
              "change": 0.41}
    edit_checks(third, previous=compared("2026-12-05", [change]))
    with pytest.raises(PublishError, match="1 depths moved by more than 0.3.*region 3074 primary weekday_pm 0.2 to 0.61"):
        priors.run(publisher, third, "2026-12-19", None, 1 << 16)
    assert not (tmp_path / "bucket/releases/schedule-priors/2026-12-19").exists()
    release = priors.run(publisher, third, "2026-12-19", None, 1 << 16, accept_flagged=True)
    assert release["checks"]["previous"] == {"status": "compared", "reference_date": "2026-12-05", "gained": 0,
                                             "lost": 0, "depths_changed": 1, "flagged": 1}
    # Compared with the latest and nothing flagged: no flag needed.
    fourth = write_priors_run(tmp_path / "fourth", published="2026-12-26")
    edit_checks(fourth, previous=compared("2026-12-05"))
    priors.run(publisher, fourth, "2026-12-26", None, 1 << 16)
    # Not compared, and a person says so.
    fifth = write_priors_run(tmp_path / "fifth", published="2026-12-27")
    priors.run(publisher, fifth, "2026-12-27", None, 1 << 16, accept_uncompared=True)

    # The pointer moves forward and back, to any published release.
    priors.point(publisher, "2026-12-19")
    pointer = tmp_path / "bucket/releases/schedule-priors/latest.json"
    assert json.loads(pointer.read_text())["file"] == "2026-12-19/priors.sqfs"
    priors.point(publisher, "2026-12-11")
    assert json.loads(pointer.read_text())["file"] == "2026-12-11/priors.sqfs"


def test_schedule_priors_dry_run_writes_nothing(tmp_path):
    run = write_priors_run(tmp_path / "run")
    release = priors.run(dir_publisher(tmp_path, dry_run=True), run, "2026-12-11", None, 1 << 16)
    assert release["image"]["bytes"] == (run / "priors.sqfs").stat().st_size
    assert not (tmp_path / "bucket/releases/schedule-priors").exists()
    priors.run(dir_publisher(tmp_path), run, "2026-12-11", None, 1 << 16)
    priors.point(dir_publisher(tmp_path, dry_run=True), "2026-12-11")
    assert not (tmp_path / "bucket/releases/schedule-priors/latest.json").exists()


def test_schedule_priors_on_s3(tmp_path, s3):
    run = write_priors_run(tmp_path / "run")
    publisher = Publisher(s3, "releases", state_at(tmp_path / "state.sqlite"), 4, False)
    release = priors.run(publisher, run, "2026-12-11", None, 5 << 20)
    key = "releases/schedule-priors/2026-12-11/priors.sqfs"
    assert s3.client.get_object(Bucket="bucket", Key=key)["Body"].read() == (run / "priors.sqfs").read_bytes()
    assert json.loads(s3.get("releases/schedule-priors/2026-12-11/release.json")) == release
    priors.point(publisher, "2026-12-11")
    head = s3.client.head_object(Bucket="bucket", Key="releases/schedule-priors/latest.json")
    assert (head["ContentType"], head["CacheControl"]) == ("application/json", "public, max-age=60")
    assert json.loads(s3.get("releases/schedule-priors/latest.json"))["file"] == "2026-12-11/priors.sqfs"


from cardinal_publish import speech


def write_speech(root: Path, voices=None, fill=b"s", encoders=("eng",)):
    """A languages directory as the speech step takes it: each language's model, tokenizer,
    voices and, for those in `encoders`, encoder, each with its own bytes. `voices` maps
    languages to voice names."""
    voices = voices or {"eng": ("alba", "marius"), "deu": ("anna",)}
    root.mkdir(parents=True, exist_ok=True)
    for i, (language, names) in enumerate(voices.items()):
        directory = root / language
        (directory / "voices").mkdir(parents=True, exist_ok=True)
        (directory / "model.gguf").write_bytes(language.encode() + fill * (4000 + i))
        (directory / "tokenizer.json").write_bytes(b'{"model": "' + language.encode() + b'"}' + fill * (500 + i))
        if language in encoders:
            (directory / "encoder.gguf").write_bytes(b"encoder" + language.encode() + fill * (3000 + i))
        for j, name in enumerate(names):
            (directory / "voices" / f"{name}.safetensors").write_bytes(name.encode() + fill * (300 + j))
    return root


def test_speech_publishes_each_languages_files_loose_with_a_manifest(tmp_path):
    import hashlib

    languages = write_speech(tmp_path / "speech")

    def run(date="2026-12-11"):
        return speech.run(dir_publisher(tmp_path), languages, date, "english_18m_2026-10", "abc")

    release = run()
    bucket = tmp_path / "bucket"
    root = bucket / "releases/speech/2026-12-11"
    keys = sorted(str(p.relative_to(root)) for p in root.rglob("*") if p.is_file())
    assert keys == [
        "deu/model.gguf", "deu/tokenizer.json", "deu/voices/anna.safetensors",
        "eng/encoder.gguf", "eng/model.gguf", "eng/tokenizer.json", "eng/voices/alba.safetensors",
        "eng/voices/marius.safetensors", "release.json",
    ]
    for key in keys[:-1]:
        data = (languages / key).read_bytes()
        assert (root / key).read_bytes() == data
        meta = json.loads((bucket / ".meta/releases/speech/2026-12-11" / (key + ".json")).read_text())
        assert meta["sha256"] == hashlib.sha256(data).hexdigest()
        assert meta["content_type"] == "application/octet-stream" and meta["content_encoding"] is None

    def entry(key):
        data = (languages / key).read_bytes()
        return {"file": key, "bytes": len(data), "sha256": hashlib.sha256(data).hexdigest()}

    # The encoder is listed only for the language that has one.
    assert release["languages"] == {
        "deu": {
            "model": entry("deu/model.gguf"),
            "tokenizer": entry("deu/tokenizer.json"),
            "voices": [entry("deu/voices/anna.safetensors")],
        },
        "eng": {
            "model": entry("eng/model.gguf"),
            "tokenizer": entry("eng/tokenizer.json"),
            "encoder": entry("eng/encoder.gguf"),
            "voices": [entry("eng/voices/alba.safetensors"), entry("eng/voices/marius.safetensors")],
        },
    }
    assert release["kind"] == "speech" and release["source"] == "english_18m_2026-10"
    # The manifest a phone reads is release.json itself, plain, and briefly cached.
    assert json.loads((root / "release.json").read_text()) == release
    meta = json.loads((bucket / ".meta/releases/speech/2026-12-11/release.json.json").read_text())
    assert (meta["content_encoding"], meta["cache_control"]) == (None, "public, max-age=300")

    # A rerun only checks.
    before = {p: p.stat().st_mtime_ns for p in root.rglob("*")}
    run()
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before
    # Other files under a published date are refused, and nothing is overwritten.
    (languages / "eng/voices/alba.safetensors").write_bytes(b"re-recorded")
    with pytest.raises(PublishError, match="next release of the day"):
        run()
    (languages / "eng/voices/alba.safetensors").write_bytes(b"alba" + b"s" * 300)
    (languages / "eng/voices/cosette.safetensors").write_bytes(b"a new voice")
    with pytest.raises(PublishError, match="next release of the day"):
        run()
    assert {p: p.stat().st_mtime_ns for p in root.rglob("*")} == before
    assert run("2026-12-11.1")["languages"]["eng"]["voices"][1]["file"] == "eng/voices/cosette.safetensors"


def test_speech_enhanced_is_an_optional_pair(tmp_path):
    languages = write_speech(tmp_path / "speech")
    enhanced = languages / "eng/enhanced"
    enhanced.mkdir()
    (enhanced / "model.gguf").write_bytes(b"large")
    publisher = dir_publisher(tmp_path)
    with pytest.raises(PublishError, match="enhanced must hold exactly"):
        speech.run(publisher, languages, "2026-12-14", None, None)
    (enhanced / "tokenizer.json").write_bytes(b"tokens")
    release = speech.run(publisher, languages, "2026-12-14", None, None)
    pair = release["languages"]["eng"]["enhanced"]
    assert set(pair) == {"model", "tokenizer"}
    assert pair["model"]["file"] == "eng/enhanced/model.gguf"
    assert pair["tokenizer"]["file"] == "eng/enhanced/tokenizer.json"
    assert pair["model"]["bytes"] == 5
    assert "enhanced" not in release["languages"]["deu"]


def test_speech_uploads_only_its_own_release(tmp_path):
    tagger, categories = write_models(tmp_path)
    publisher = dir_publisher(tmp_path)
    geocoder.run(publisher, None, None, "2026-11-14", None, None, 1 << 16, tagger, categories)
    fake_release(publisher, "map", "2026-11-11")
    latest.run(publisher, {"map": "2026-11-11", "geocoder": "2026-11-14"})
    releases = tmp_path / "bucket/releases"
    before = {p: p.stat().st_mtime_ns for p in releases.rglob("*") if p.is_file()}
    speech.run(publisher, write_speech(tmp_path / "speech", {"eng": ("alba",)}), "2026-12-11", None, None)
    after = {p: p.stat().st_mtime_ns for p in releases.rglob("*") if p.is_file()}
    # Nothing else was written, latest.json included; only the speech release is new.
    assert {p: after[p] for p in before} == before
    assert {str(p.relative_to(releases)) for p in set(after) - set(before)} == {
        "speech/2026-12-11/eng/model.gguf", "speech/2026-12-11/eng/tokenizer.json",
        "speech/2026-12-11/eng/encoder.gguf", "speech/2026-12-11/eng/voices/alba.safetensors",
        "speech/2026-12-11/release.json",
    }


def test_speech_checks_its_input(tmp_path):
    publisher = dir_publisher(tmp_path)

    def refused(languages, match):
        with pytest.raises(PublishError, match=match):
            speech.run(publisher, languages, "2026-12-11", None, None)

    refused(tmp_path / "nowhere", "no languages directory")
    empty = tmp_path / "empty"
    empty.mkdir()
    refused(empty, "holds no languages")

    def fresh(name, **voices):
        return write_speech(tmp_path / name, voices or None)

    bad = fresh("named")
    (bad / "eng").rename(bad / "en")
    refused(bad, "isn't a language")
    bad = fresh("stray")
    (bad / "README").write_text("not a language")
    refused(bad, "isn't a language")
    bad = fresh("lacking")
    (bad / "eng/tokenizer.json").unlink()
    refused(bad, "it lacks tokenizer.json")
    bad = fresh("modelless")
    (bad / "deu/model.gguf").unlink()
    refused(bad, "it lacks model.gguf")
    bad = fresh("extra")
    (bad / "eng/model.bin").write_bytes(b"another model")
    refused(bad, "it also has model.bin")
    bad = fresh("misnamed")
    (bad / "eng/encoder.gguf").rename(bad / "eng/encoder.bin")
    refused(bad, "it also has encoder.bin")
    bad = fresh("json")
    (bad / "eng/voices/alba.json").write_text("{}")
    refused(bad, "isn't a voice")
    bad = fresh("voiceless")
    for voice in (bad / "deu/voices").iterdir():
        voice.unlink()
    refused(bad, "holds no voices")
    bad = fresh("hollow")
    (bad / "eng/model.gguf").write_bytes(b"")
    refused(bad, "is empty")
    bad = fresh("hollow encoder")
    (bad / "eng/encoder.gguf").write_bytes(b"")
    refused(bad, "is empty")
    assert not (tmp_path / "bucket/releases/speech").exists()


def test_speech_dry_run_writes_nothing(tmp_path):
    release = speech.run(dir_publisher(tmp_path, dry_run=True), write_speech(tmp_path / "speech"), "2026-12-11",
                         None, None)
    assert sorted(release["languages"]) == ["deu", "eng"]
    assert not (tmp_path / "bucket").exists()


def test_latest_names_a_speech_release_with_languages_and_keeps_the_other_keys(tmp_path):
    publisher = dir_publisher(tmp_path)
    fake_release(publisher, "map", "2026-11-11")
    latest.run(publisher, {"map": "2026-11-11"})
    fake_release(publisher, "speech", "2026-12-10", languages={})
    with pytest.raises(PublishError, match="lists no languages"):
        latest.run(publisher, {"speech": "2026-12-10"})
    with pytest.raises(PublishError, match="isn't published"):
        latest.run(publisher, {"speech": "2026-12-12"})
    speech.run(publisher, write_speech(tmp_path / "speech"), "2026-12-11", None, None)
    expected = {"map": "2026-11-11", "speech": "2026-12-11"}
    assert latest.run(publisher, {"speech": "2026-12-11"}) == expected
    assert json.loads((tmp_path / "bucket/releases/latest.json").read_text()) == expected
    # Naming another kind later keeps speech.
    fake_release(publisher, "map", "2026-11-12")
    assert latest.run(publisher, {"map": "2026-11-12"})["speech"] == "2026-12-11"


def test_speech_on_s3_carries_each_files_sha256(tmp_path, s3):
    import hashlib

    languages = write_speech(tmp_path / "speech", {"eng": ("alba", "marius")})
    publisher = Publisher(s3, "releases", state_at(tmp_path / "state.sqlite"), 4, False)
    # moto's buckets outlive each test's server, so this uses a date no other test does.
    release = speech.run(publisher, languages, "2026-12-21", None, None)
    for key in ("eng/model.gguf", "eng/tokenizer.json", "eng/encoder.gguf", "eng/voices/alba.safetensors",
                "eng/voices/marius.safetensors"):
        head = s3.client.head_object(Bucket="bucket", Key=f"releases/speech/2026-12-21/{key}")
        data = (languages / key).read_bytes()
        assert head["ContentLength"] == len(data)
        assert head["Metadata"]["sha256"] == hashlib.sha256(data).hexdigest()
        assert head["ContentType"] == "application/octet-stream"
        # Stored as it is, the tokenizer's JSON included, so its bytes are those hashed.
        assert head.get("ContentEncoding") is None
    assert json.loads(s3.get("releases/speech/2026-12-21/release.json")) == release
    latest.run(publisher, {"speech": "2026-12-21"})
    assert json.loads(s3.get("releases/latest.json"))["speech"] == "2026-12-21"


def test_speech_and_latest_from_the_command_line(tmp_path):
    from cardinal_publish import cli

    languages = write_speech(tmp_path / "speech", {"eng": ("alba",)})
    target = ["--target", f"dir:{tmp_path / 'bucket'}", "--state", str(tmp_path / "cli-state.sqlite")]
    assert cli.main(["speech", *target, "--languages", str(languages), "--date", "2026-12-11",
                     "--source", "english_18m_2026-10"]) == 0
    root = tmp_path / "bucket/releases/speech/2026-12-11"
    assert json.loads((root / "release.json").read_text())["languages"]["eng"]["voices"][0]["file"] == (
        "eng/voices/alba.safetensors"
    )
    assert cli.main(["latest", *target, "--speech", "2026-12-11"]) == 0
    assert json.loads((tmp_path / "bucket/releases/latest.json").read_text()) == {"speech": "2026-12-11"}
    assert cli.main(["speech", *target, "--languages", str(tmp_path / "nowhere"), "--date", "2026-12-12"]) == 1
