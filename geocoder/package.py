"""Bundle a finished immutable build with a raw OG pack and compressed catalogs."""

import argparse
import json
import re
import sqlite3
import subprocess
import tarfile
import tempfile
from contextlib import closing
from pathlib import Path


def check_qrank(pack: Path):
    report = pack / "audit/build-report.json"
    if not report.is_file():
        raise ValueError(f"cannot verify QRank without {report}")
    qrank = json.loads(report.read_text()).get("qrank")
    if not qrank or qrank.get("items", 0) <= 0 or qrank.get("ranked_places", 0) <= 0:
        raise ValueError("OG reported no QRank matches. Rebuild the pack with --qrank.")
    print(f'QRank: {qrank["items"]:,} items, {qrank["ranked_places"]:,} ranked places', flush=True)


def package(directory: Path, output: Path, level: int, *, allow_unranked=False):
    current = directory / "pack/CURRENT"
    generation = current.read_text().strip()
    if not re.fullmatch(r"[a-zA-Z0-9_-]+", generation):
        raise ValueError("invalid pack generation")
    pack = current.parent / "generations" / generation
    if not allow_unranked:
        check_qrank(pack)
    files = [current, pack / "pack.ogp", pack / "pack.ogp.places"]
    for path in files:
        if not path.is_file():
            raise FileNotFoundError(path)
    catalogs = []
    for db, table in [("catalog.sqlite", "meta"), ("areas.sqlite", "link")]:
        path = directory / db
        with closing(sqlite3.connect(path.resolve().as_uri() + "?mode=ro", uri=True)) as conn:
            if conn.execute(f"SELECT generation FROM {table}").fetchall() != [(generation,)]:
                raise ValueError(f"{path} does not match the pack")
        catalogs.append(path)

    # Stage on the output filesystem so the final link is atomic and
    # refuses to replace an existing release.
    with tempfile.TemporaryDirectory(dir=output.parent) as tmp:
        image = Path(tmp) / "catalog.sqfs"
        subprocess.run(
            [
                "mksquashfs", *catalogs, image, "-noappend", "-no-xattrs",
                "-all-root", "-no-progress", "-comp", "zstd",
                "-Xcompression-level", str(level), "-b", "16384",
            ],
            check=True,
        )
        archive = Path(tmp) / "release.tar"
        with tarfile.open(archive, "x", dereference=True) as tar:
            for path in files:
                tar.add(path, arcname=path.relative_to(directory))
            tar.add(image, arcname=image.name)
        output.hardlink_to(archive)


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("directory", type=Path)
    parser.add_argument("output", type=Path)
    parser.add_argument("--level", type=int, default=3)
    parser.add_argument("--allow-unranked", action="store_true", help="package a test build without QRank")
    args = parser.parse_args()
    package(args.directory, args.output, args.level, allow_unranked=args.allow_unranked)
