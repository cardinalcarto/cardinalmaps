"""Bundle a finished immutable build with a raw OG pack and compressed catalogs."""

import argparse
import re
import sqlite3
import subprocess
import tarfile
import tempfile
from contextlib import closing
from pathlib import Path


def package(directory: Path, output: Path, level: int):
    current = directory / "pack/CURRENT"
    generation = current.read_text().strip()
    if not re.fullmatch(r"[a-zA-Z0-9_-]+", generation):
        raise ValueError("invalid pack generation")
    pack = current.parent / "generations" / generation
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
    args = parser.parse_args()
    package(args.directory, args.output, args.level)
