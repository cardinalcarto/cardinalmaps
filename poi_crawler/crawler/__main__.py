import argparse
import asyncio
import fcntl
import hashlib
import json
import math
from pathlib import Path

import aiohttp
import boto3
from botocore.exceptions import ClientError, BotoCoreError

from . import store, qwen
from .extract import extract
from .web import session, Web, Skip

PAGE_LIMIT = 2 * 1024**2
PAGE_ERRORS = (
    Skip,
    aiohttp.ClientError,
    TimeoutError,
    ValueError,
    UnicodeError,
    RecursionError,
)


def single_target(db, i):
    targets = db.execute(
        "SELECT x,y,tags FROM targets WHERE site=? LIMIT 2", (i,)
    ).fetchall()
    if len(targets) != 1:
        return
    x, y, raw = targets[0]
    return x, y, json.loads(raw)


def upload(client, bucket, data):
    if not (
        data.startswith((b"\xff\xd8\xff", b"\x89PNG\r\n\x1a\n", b"GIF87a", b"GIF89a"))
        or (data.startswith(b"RIFF") and data[8:12] == b"WEBP")
    ):
        raise Skip("unsupported media")
    key = "poi-media/" + hashlib.sha256(data).hexdigest()
    try:
        client.put_object(
            Bucket=bucket,
            Key=key,
            Body=data,
            ContentType="application/octet-stream",
            ContentDisposition="attachment",
            IfNoneMatch="*",
        )
    except ClientError as e:
        if e.response["ResponseMetadata"]["HTTPStatusCode"] != 412:
            raise
    return key


async def run(db, web, bucket=None, client=None, limit=None, model=None):
    phase, old, endpoint = db.execute(
        "SELECT phase,bucket,endpoint FROM sweep"
    ).fetchone() or (None, None, None)
    if phase not in ("pages", "ready"):
        raise ValueError("run seed first")
    if bucket and old and old != bucket:
        raise ValueError("use the same media bucket when resuming")
    if bucket:
        # Use the SDK's resolved URL, including endpoint overrides from the environment.
        destination = client.meta.endpoint_url.rstrip("/")
        if endpoint and endpoint != destination:
            raise ValueError("use the same media endpoint when resuming")
        if (
            endpoint is None
            and old
            and db.execute(
                "SELECT 1 FROM media WHERE object_key IS NOT NULL LIMIT 1"
            ).fetchone()
        ):
            raise ValueError(
                "legacy media uploads have no recorded endpoint; verify the destination before resuming"
            )
        with db:
            db.execute("UPDATE sweep SET bucket=?,endpoint=?", (bucket, destination))

    async def handle(i, url, media):
        try:
            final, response = await web.get(url, 8 * 1024**2 if media else PAGE_LIMIT)
            if media:
                key = await asyncio.to_thread(upload, client, bucket, response.body)
                with db:
                    db.execute("UPDATE media SET object_key=? WHERE id=?", (key, i))
            else:
                info, signals = await asyncio.to_thread(
                    extract, response, final, for_model=bool(model)
                )
                context = info.pop("context", None)
                if context and (target := single_target(db, i)):
                    x, y, tags = target
                    if not any(store.distant((x, y), p) for p in info["points"]):
                        info["qwen"] = await model.extract(tags, final, context)
                store.save(db, i, final, info, signals)
        except PAGE_ERRORS as e:
            reason = str(e) if isinstance(e, Skip) else type(e).__name__
            with db:
                if media:
                    db.execute("UPDATE media SET error=? WHERE id=?", (reason, i))
                else:
                    db.execute(
                        "UPDATE sites SET state='failed',error=? WHERE id=?",
                        (reason, i),
                    )

    async def drain(media):
        nonlocal limit
        query = (
            "SELECT id,url FROM media WHERE object_key IS NULL AND error IS NULL"
            if media
            else "SELECT id,url FROM sites WHERE state='pending'"
        )
        last = 0
        tasks = set()
        try:
            while limit is None or limit > 0:
                rows = db.execute(
                    query + " AND id>? ORDER BY id LIMIT ?",
                    (last, min(limit or 512, 512)),
                ).fetchall()
                if not rows:
                    break
                for last, url in rows:
                    if len(tasks) >= 32:
                        done, tasks = await asyncio.wait(
                            tasks, return_when=asyncio.FIRST_COMPLETED
                        )
                        await asyncio.gather(*done)
                    tasks.add(asyncio.create_task(handle(last, url, media)))
                    if limit is not None:
                        limit -= 1
            await asyncio.gather(*tasks)
        finally:
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)

    if phase == "pages":
        await drain(False)
        store.finish(db)
    if bucket and db.execute("SELECT phase FROM sweep").fetchone() == ("ready",):
        await drain(True)


async def crawl(db, args):
    # Keep the local inference endpoint separate from the public-web connector.
    async with (
        session(args.contact) as http,
        aiohttp.ClientSession(
            timeout=aiohttp.ClientTimeout(total=120),
            cookie_jar=aiohttp.DummyCookieJar(),
        ) as local,
    ):
        await run(
            db,
            Web(http, args.host_rps, args.total_rps),
            args.bucket,
            boto3.client("s3", endpoint_url=args.endpoint) if args.bucket else None,
            args.limit,
            model=qwen.Qwen(local, args.qwen) if args.qwen else None,
        )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("state", type=Path)
    commands = parser.add_subparsers(dest="command", required=True)
    commands.add_parser("seed").add_argument("catalog", type=Path)
    fetch = commands.add_parser("run")
    fetch.add_argument(
        "--contact", required=True, help="public contact URL for CardinalPOI/1.0"
    )
    fetch.add_argument("--host-rps", type=float, default=1)
    fetch.add_argument("--total-rps", type=float, default=10)
    fetch.add_argument("--limit", type=int, help="maximum queued jobs this invocation")
    media = fetch.add_mutually_exclusive_group(required=True)
    media.add_argument("--bucket", help="private S3 bucket for quarantined media")
    media.add_argument("--pages-only", action="store_true")
    fetch.add_argument("--endpoint", help="S3-compatible endpoint")
    fetch.add_argument(
        "--qwen",
        nargs="?",
        const=qwen.MODEL,
        metavar="MODEL",
        help="extract walk-in hours and service notes on localhost:8731",
    )
    commands.add_parser("export")
    spot = commands.add_parser("ads")
    spot.add_argument("--limit", type=int, default=50)
    args = parser.parse_args()
    if args.command == "run" and not all(
        math.isfinite(v) and v > 0 for v in (args.host_rps, args.total_rps)
    ):
        parser.error("request rates must be positive and finite")
    if args.command != "seed" and not args.state.exists():
        parser.error("run seed first")
    try:
        if args.command == "ads":
            # Read-only, including during a long-running crawl.
            import sqlite3

            db = sqlite3.connect(args.state.resolve().as_uri() + "?mode=ro", uri=True)
            for i, url, final, observed in db.execute(
                """SELECT id,url,final_url,observed FROM sites
               WHERE id IN (SELECT DISTINCT site FROM ads ORDER BY random() LIMIT ?)""",
                (args.limit,),
            ):
                print(
                    json.dumps(
                        dict(
                            url=url,
                            final_url=final,
                            observed=observed,
                            signals=db.execute(
                                "SELECT network,marker,publisher FROM ads WHERE site=?",
                                (i,),
                            ).fetchall(),
                            pois=[
                                poi
                                for (poi,) in db.execute(
                                    "SELECT poi FROM targets WHERE site=?", (i,)
                                )
                            ],
                        )
                    )
                )
            return
        with args.state.open("a") as lock:
            fcntl.flock(lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
            db = store.connect(args.state)
            if args.command == "seed":
                store.seed(db, args.catalog)
            if args.command == "run":
                asyncio.run(crawl(db, args))
            if args.command == "export":
                count = 0
                for count, row in enumerate(store.observations(db), 1):
                    print(json.dumps(row, allow_nan=False))
                print(f"END {count}")
    except (ValueError, OSError, RuntimeError, ClientError, BotoCoreError) as e:
        parser.error(str(e))


if __name__ == "__main__":
    main()
