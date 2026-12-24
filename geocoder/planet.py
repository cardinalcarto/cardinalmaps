"""Build a planet release from an immutable OSM snapshot and its patched companion."""

import argparse
from contextlib import closing
import gzip
import json
import os
from pathlib import Path
import re
import shutil
import sqlite3
import subprocess
import sys

from package import package

ROOT = Path(__file__).resolve().parents[1]


def header(path):
    info = json.loads(subprocess.check_output(["osmium", "fileinfo", "-j", path]))
    if info["header"]["with_history"]:
        raise ValueError(f"expected a snapshot, got history in {path}")
    return info["header"]["option"]


def check_inputs(original, patched, wof, qrank):
    for path in (original, patched, wof, qrank):
        if not path.is_file() or not path.stat().st_size:
            raise ValueError(f"missing or empty input: {path}")
    # Catch a failed download before the WOF export. OG parses the entire file.
    with qrank.open("rb") as source:
        compressed = source.read(2) == b"\x1f\x8b"
    with (gzip.open if compressed else open)(qrank, "rb") as source:
        if source.readline(128).strip() != b"Entity,QRank" or not re.fullmatch(
                rb"Q[0-9]+,[0-9]+", source.readline(128).strip()):
            raise ValueError(f"expected QRank CSV with data: {qrank}")
    timestamp = header(original).get("osmosis_replication_timestamp")
    companion = header(patched)
    if not timestamp or timestamp != companion.get("osmosis_replication_timestamp"):
        raise ValueError("both PBFs must have the same replication timestamp")
    if "LocationsOnWays" not in companion.values():
        raise ValueError("the patched PBF needs LocationsOnWays")
    with closing(sqlite3.connect(wof.resolve().as_uri() + "?mode=ro&immutable=1", uri=True)) as db:
        if not db.execute("SELECT 1 FROM place WHERE source='wof' LIMIT 1").fetchone():
            raise ValueError(f"empty WOF database: {wof}")
    print(f"OSM snapshot {timestamp}, QRank {qrank}, WOF {wof}", flush=True)


def run(project, *args):
    subprocess.run(["cargo", "run", "--release", "--locked", "--manifest-path",
                    ROOT / project / "Cargo.toml", "--", *args], check=True)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--og-pbf", type=Path, required=True, help="original planet with all nodes")
    parser.add_argument("--pbf", type=Path, required=True, help="patched planet with locations on ways")
    parser.add_argument("--wof-db", type=Path, required=True, help="WOF admin SpatiaLite database")
    parser.add_argument("--qrank", type=Path, required=True, help="QRank CSV or CSV.gz")
    parser.add_argument("--dir", type=Path, required=True, help="fresh build directory")
    parser.add_argument("--output", type=Path, required=True, help="new release tar")
    parser.add_argument("--memory-mib", type=int, default=24576, help="OG builder budget (default 24576)")
    parser.add_argument("--level", type=int, default=3, choices=range(1, 23), help="zstd compression level")
    parser.add_argument("--check", action="store_true", help="check inputs without starting the build")
    args = parser.parse_args()
    if args.dir.exists() or args.output.exists():
        parser.error("choose a new build directory and a new output file")
    if not args.output.parent.is_dir():
        parser.error("create the output parent directory first")
    if args.memory_mib <= 0:
        parser.error("--memory-mib must be positive")
    for tool in ("cargo", "osmium", "mksquashfs"):
        if not shutil.which(tool):
            parser.error(f"{tool} is required")
    check_inputs(args.og_pbf, args.pbf, args.wof_db, args.qrank)
    if args.check:
        return
    os.environ.setdefault("RAYON_NUM_THREADS", "16")
    args.dir.mkdir(parents=True)
    wof = args.dir / "wof.json"
    run("wof_service", "--db", args.wof_db, "--export", wof)
    run("geocoder", "build", "--og-pbf", args.og_pbf, "--pbf", args.pbf, "--wof", wof,
        "--qrank", args.qrank, "--dir", args.dir, "--memory-mib", str(args.memory_mib))
    package(args.dir, args.output, args.level)


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError, EOFError, sqlite3.Error, subprocess.CalledProcessError) as error:
        sys.exit(f"planet build: {error}")
