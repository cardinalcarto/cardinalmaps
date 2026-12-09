#!/usr/bin/env python3
"""Applies a live traffic scenario to a Valhalla traffic.tar, in place.

Like set-live-speed.py, this deliberately does not use Valinor:
it writes the layout in mainline's baldr/traffictile.h (3.9.1) directly,
so that mainline's answers over the result can serve as a reference for Valinor.

Layout of each traffic tile inside the tar:
    TrafficTileHeader (32 bytes: tile_id u64, last_update u64,
                       directed_edge_count u32, traffic_tile_version u32, 2 x u32 spare)
    directed_edge_count x TrafficSpeed (8 bytes each, little endian bitfield, LSB first):
        overall_encoded_speed:7, encoded_speed1:7, encoded_speed2:7, encoded_speed3:7,
        breakpoint1:8, breakpoint2:8, congestion1:6, congestion2:6, congestion3:6,
        has_incidents:1, spare:1

The scenario is a JSON object:
    {
      "name": "...", "description": "...",          (optional, copied to the sidecar)
      "last_update": 1765000000,                    (optional, unix seconds)
      "edges": [
        {"edge": "<level>/<tile>/<index>",
         "overall": 0-127, "speed1": 0-127, "speed2": 0-127, "speed3": 0-127,
         "breakpoint1": 0-255, "breakpoint2": 0-255,
         "congestion1": 0-63, "congestion2": 0-63, "congestion3": 0-63,
         "has_incidents": 0/1,
         "note": "..."}                             (optional, ignored)
      ]
    }

Fields are the raw encoded values (speeds are kph / 2; 127 is "unknown"),
so every record mainline can read is expressible, valid or not.
Omitted fields are zero, which is what a zeroed record holds.
A bare list of edge objects is accepted too.

Every record of every tile is first reset to zero (all-zero means "no data":
breakpoint1 = 0 makes the record invalid), so scenarios cannot leak into each other.
--no-reset keeps the records already there.

`last_update`, when given, is written to the header of EVERY tile in the tar,
touched by the scenario or not; without it the headers are left alone.
Mainline 3.9.1 does not read last_update when routing,
so this only matters to readers that do.

The server maps the file, so it is updated in place (never replaced):
a running valhalla_service sees the new records on its next request.

--sidecar writes the scenario back out with the final 64-bit value of each record
(`records`: [{"edge", "value" (decimal string), "hex"}]),
so another writer can produce identical bytes.

Usage: live-traffic-write.py <traffic.tar> <scenario.json> [--no-reset] [--sidecar <out.json>]
"""

import argparse
import json
import struct
import sys
import tarfile

HEADER_SIZE = 32
SPEED_SIZE = 8
# Tile levels use 3-digit path groups; level 2 tile ids need more digits than levels 0 and 1.
LEVEL_DIGITS = {0: 6, 1: 6, 2: 9}
# Field name and width, in bit order from the least significant bit.
FIELDS = (
    ("overall", 7),
    ("speed1", 7),
    ("speed2", 7),
    ("speed3", 7),
    ("breakpoint1", 8),
    ("breakpoint2", 8),
    ("congestion1", 6),
    ("congestion2", 6),
    ("congestion3", 6),
    ("has_incidents", 1),
)
IGNORED_KEYS = {"edge", "note"}


def tile_member_name(level: int, tile: int) -> str:
    digits = f"{tile:0{LEVEL_DIGITS[level]}d}"
    groups = [digits[i : i + 3] for i in range(0, len(digits), 3)]
    return f"{level}/" + "/".join(groups) + ".gph"


def encode(record: dict) -> int:
    unknown = set(record) - IGNORED_KEYS - {name for name, _ in FIELDS}
    if unknown:
        raise ValueError(f"unknown fields {sorted(unknown)} in {record}")
    value = 0
    shift = 0
    for name, bits in FIELDS:
        field = int(record.get(name, 0))
        if not 0 <= field < (1 << bits):
            raise ValueError(f"{name} = {field} does not fit in {bits} bits ({record})")
        value |= field << shift
        shift += bits
    # The top bit is spare and stays zero.
    assert shift == 63
    return value


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("tar")
    parser.add_argument("scenario")
    parser.add_argument("--no-reset", action="store_true")
    parser.add_argument("--sidecar")
    args = parser.parse_args()

    with open(args.scenario) as f:
        scenario = json.load(f)
    if isinstance(scenario, list):
        scenario = {"edges": scenario}
    apply(args.tar, scenario, reset=not args.no_reset)
    if args.sidecar:
        with open(args.sidecar, "w") as f:
            json.dump(with_records(scenario), f, indent=2)
            f.write("\n")


def with_records(scenario: dict) -> dict:
    """The scenario plus the final 64-bit value of each record it writes."""
    out = dict(scenario)
    out["records"] = [
        {"edge": record["edge"], "value": str(encode(record)), "hex": f"0x{encode(record):016x}"}
        for record in scenario.get("edges", [])
    ]
    return out


def apply(tar_path: str, scenario: dict, reset: bool = True) -> None:
    tiles = {}
    with tarfile.open(tar_path, "r:") as tar:
        for member in tar.getmembers():
            if member.name.endswith(".gph"):
                tiles[member.name] = (member.offset_data, member.size)

    # Validate everything before touching the file, so a bad spec never leaves it half written.
    writes = []
    with open(tar_path, "r+b") as f:
        counts = {}
        for name, (offset, size) in tiles.items():
            f.seek(offset)
            _tile_id, _last_update, count, _version = struct.unpack("<QQII", f.read(24))
            if HEADER_SIZE + count * SPEED_SIZE > size:
                sys.exit(f"tile {name} is truncated ({size} bytes for {count} edges)")
            counts[name] = count
        for record in scenario.get("edges", []):
            level, tile, index = (int(part) for part in record["edge"].split("/"))
            name = tile_member_name(level, tile)
            if name not in tiles:
                sys.exit(f"no tile {name} in {tar_path} (edge {record['edge']})")
            if index >= counts[name]:
                sys.exit(f"edge {record['edge']} out of range: tile {name} has {counts[name]} edges")
            writes.append((tiles[name][0] + HEADER_SIZE + index * SPEED_SIZE, encode(record)))

        if reset:
            for name, (offset, _size) in tiles.items():
                f.seek(offset + HEADER_SIZE)
                f.write(bytes(counts[name] * SPEED_SIZE))
        if scenario.get("last_update") is not None:
            for offset, _size in tiles.values():
                f.seek(offset + 8)
                f.write(struct.pack("<Q", int(scenario["last_update"])))
        for position, value in writes:
            f.seek(position)
            f.write(struct.pack("<Q", value))
        # The server reads through a shared mapping of the same pages; flushing is enough.
        f.flush()


if __name__ == "__main__":
    main()
