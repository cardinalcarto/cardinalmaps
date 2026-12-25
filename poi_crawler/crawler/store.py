"""One SQLite file per catalog generation and sweep, with one writer."""

import itertools
import json
import math
import re
from pathlib import Path
import sqlite3
import time

from . import hours
from .extract import PRICE_RANGE, SOCIAL, valid_phone
from .web import absolute, site_key

URL_FIELDS = {"website", "website:menu", "website:orders", "website:reservation"}
URL_FIELDS.update("contact:" + network for network in SOCIAL.values())

SCHEMA = """
CREATE TABLE IF NOT EXISTS sweep(generation TEXT PRIMARY KEY, cursor INTEGER, phase TEXT, bucket TEXT, endpoint TEXT);
CREATE TABLE IF NOT EXISTS sites(
 id INTEGER PRIMARY KEY, key TEXT UNIQUE, url TEXT, final_url TEXT, destination TEXT,
 state TEXT DEFAULT 'pending', error TEXT, observed INTEGER, evidence TEXT
);
CREATE INDEX IF NOT EXISTS pending ON sites(id) WHERE state='pending';
CREATE TABLE IF NOT EXISTS targets(
 site INTEGER, poi INTEGER, osm TEXT, version INTEGER, x REAL, y REAL, tags TEXT, rejected TEXT,
 PRIMARY KEY(site,poi)
) WITHOUT ROWID;
CREATE TABLE IF NOT EXISTS ads(
 site INTEGER, network TEXT, marker TEXT, publisher TEXT,
 PRIMARY KEY(site,network,marker,publisher)
) WITHOUT ROWID;
CREATE VIEW IF NOT EXISTS ad_sites AS
 SELECT s.id,s.url,s.final_url,s.observed,a.network,a.marker,nullif(a.publisher,'') publisher
 FROM ads a JOIN sites s ON s.id=a.site;
CREATE TABLE IF NOT EXISTS media(
 id INTEGER PRIMARY KEY, url TEXT UNIQUE, object_key TEXT, error TEXT
);
CREATE INDEX IF NOT EXISTS downloads ON media(id) WHERE object_key IS NULL AND error IS NULL;
CREATE TABLE IF NOT EXISTS site_media(
 site INTEGER, media INTEGER, kind TEXT, PRIMARY KEY(site,media)
) WITHOUT ROWID;
"""


def connect(path):
    db = sqlite3.connect(path)
    db.execute("PRAGMA journal_mode=WAL")
    db.executescript(SCHEMA)
    if "endpoint" not in {row[1] for row in db.execute("PRAGMA table_info(sweep)")}:
        db.execute("ALTER TABLE sweep ADD COLUMN endpoint TEXT")
    return db


def distant(a, b):
    x, y = map(math.radians, a)
    u, v = map(math.radians, b)
    return (
        math.sin((y - v) / 2) ** 2
        + math.cos(y) * math.cos(v) * math.sin((x - u) / 2) ** 2
        > math.sin(250 / 6371008.8) ** 2
    )


def spread(points):
    seen = set()
    for p in points:
        if any(distant(p, q) for q in seen):
            return True
        seen.add(p)
    return False


def exclude_shared(db, redirects):
    # Compare all pairs, not just each point with the first. Most sites are singletons.
    if redirects:
        db.execute("CREATE INDEX IF NOT EXISTS destinations ON sites(destination)")
        groups = db.execute("""SELECT destination FROM sites WHERE destination IS NOT NULL
          GROUP BY destination HAVING count(*)>1 OR destination<>min(key)""")
        for (key,) in groups:
            sites = [
                i
                for (i,) in db.execute(
                    "SELECT id FROM sites WHERE destination=? OR key=?", (key, key)
                )
            ]
            if len(sites) < 2:
                continue
            if spread(
                p
                for i in sites
                for p in db.execute("SELECT x,y FROM targets WHERE site=?", (i,))
            ):
                db.executemany(
                    "UPDATE sites SET state='shared' WHERE id=?", [(i,) for i in sites]
                )
    else:
        for (i,) in db.execute(
            "SELECT site FROM targets GROUP BY site HAVING count(*)>1"
        ):
            if spread(db.execute("SELECT x,y FROM targets WHERE site=?", (i,))):
                db.execute("UPDATE sites SET state='shared' WHERE id=?", (i,))


def seed(db, path):
    source = sqlite3.connect(Path(path).resolve().as_uri() + "?mode=ro", uri=True)
    try:
        (generation,) = source.execute("SELECT generation FROM meta").fetchone()
        db.execute(
            "INSERT OR IGNORE INTO sweep(generation,cursor,phase) VALUES(?,0,'seed')",
            (generation,),
        )
        if db.execute("SELECT count(*) FROM sweep").fetchone()[0] != 1:
            db.rollback()
            raise ValueError("use a separate state file per catalog generation")
        cursor, phase = db.execute("SELECT cursor,phase FROM sweep").fetchone()
        if phase != "seed":
            return
        end = source.execute("SELECT max(id) FROM objects").fetchone()[0] or 0
        while cursor < end:
            stop = cursor + 100000
            # Scan the catalog in row order. Skip decoding non-website tag blobs.
            for poi, osm, version, x, y, raw in source.execute(
                """
              SELECT poi,osm,version,x,y,tags FROM objects NOT INDEXED
              WHERE id>? AND id<=? AND poi IS NOT NULL AND instr(tags,'website"')>0""",
                (cursor, stop),
            ):
                tags = dict(json.loads(raw))
                for k in ("website", "contact:website"):
                    for value in tags.get(k, "").split(";"):
                        url = absolute(value)
                        if not url:
                            continue
                        key = site_key(url)
                        db.execute(
                            "INSERT OR IGNORE INTO sites(key,url) VALUES(?,?)",
                            (key, url),
                        )
                        db.execute(
                            """INSERT OR IGNORE INTO targets(site,poi,osm,version,x,y,tags)
                         SELECT id,?,?,?,?,?,? FROM sites WHERE key=?""",
                            (
                                poi,
                                osm,
                                version,
                                x,
                                y,
                                json.dumps(tags, ensure_ascii=False),
                                key,
                            ),
                        )
            db.execute("UPDATE sweep SET cursor=?", (stop,))
            db.commit()
            cursor = stop
        exclude_shared(db, False)
        db.execute("UPDATE sweep SET phase='pages'")
        db.commit()
    finally:
        source.close()


def save(db, i, final, info, signals):
    with db:
        for poi, x, y in db.execute("SELECT poi,x,y FROM targets WHERE site=?", (i,)):
            if any(distant((x, y), point) for point in info["points"]):
                db.execute(
                    "UPDATE targets SET rejected='distance' WHERE site=? AND poi=?",
                    (i, poi),
                )
        # Website coordinates never leave the location check.
        db.execute(
            """UPDATE sites SET state='done',final_url=?,destination=?,observed=?,evidence=?
                    WHERE id=?""",
            (
                final,
                site_key(final),
                int(time.time()),
                json.dumps({k: v for k, v in info.items() if k != "points"}),
                i,
            ),
        )
        db.executemany(
            "INSERT OR IGNORE INTO ads VALUES(?,?,?,?)",
            [(i, *s) for s in signals],
        )


def finish(db):
    # No media or export until all redirect destinations have been reconciled.
    if db.execute("SELECT 1 FROM sites WHERE state='pending' LIMIT 1").fetchone():
        return
    with db:
        exclude_shared(db, True)
        for (
            i,
            evidence,
        ) in db.execute("""SELECT id,evidence FROM sites WHERE state='done'
               AND EXISTS(SELECT 1 FROM targets WHERE site=sites.id AND rejected IS NULL)"""):
            for kind, url in json.loads(evidence)["images"]:
                db.execute("INSERT OR IGNORE INTO media(url) VALUES(?)", (url,))
                db.execute(
                    "INSERT INTO site_media SELECT ?,id,? FROM media WHERE url=?",
                    (i, kind, url),
                )
        db.execute("CREATE INDEX IF NOT EXISTS by_poi ON targets(poi)")
        db.execute("UPDATE sweep SET phase='ready'")


def hours_fields(page):
    # A null model week can be a holiday/branch veto. Do not resurrect it
    # from structured metadata. A supported note can stand on its own.
    fields = {
        k: page["qwen"][k]
        for k in ("opening_hours", "opening_hours:notes")
        if k in page["qwen"]
    }
    # A model can repeat stale metadata even when a complete, conflicting
    # week is printed on the page. Keep the visible week in that case.
    if len(page["visible"]) == 1 and fields.get("opening_hours") in page["structured"]:
        fields["opening_hours"] = page["visible"][0]
    return fields


def observations(db):
    if db.execute("SELECT phase FROM sweep").fetchone() != ("ready",):
        raise ValueError("complete the page crawl before export")
    # Multiple distinct OSM website URLs may disagree. Only emit unambiguous facts.
    rows = db.execute("""SELECT poi,osm,version,tags,observed,final_url,evidence FROM targets
          JOIN sites ON id=site WHERE rejected IS NULL AND state='done' ORDER BY poi""")
    for poi, group in itertools.groupby(rows, lambda row: row[0]):
        facts = {}
        sources = []
        for _, osm, version, raw, observed, url, evidence in group:
            if not url or absolute(url) != url:
                continue
            tags = dict(json.loads(raw))
            info = json.loads(evidence)
            sources.append(
                {
                    "url": url,
                    "observed": observed,
                    "visible": info["visible"],
                    "structured": info["structured"],
                }
            )
            page_facts = info["facts"]
            if "qwen" in info:
                page_facts.pop("opening_hours", None)
                page_facts.update(hours_fields(info))
            for k, v in page_facts.items():
                # Resumed sweeps may contain older evidence. Only the target
                # knows the country for a national phone number.
                if k in URL_FIELDS and absolute(v) != v:
                    continue
                if k == "contact:phone" and not valid_phone(
                    v, tags.get("addr:country", "")
                ):
                    continue
                if k == "price_range" and not PRICE_RANGE.fullmatch(v):
                    continue
                facts.setdefault(k, {}).setdefault(v, url)
        if not sources:
            continue
        fields = {k: next(iter(v)) for k, v in facts.items() if len(v) == 1}
        for key in list(fields):
            # A catalog from a previous enriched build can already have the
            # same observation. Re-emit it so the next raw PBF retains it.
            previously_sourced = tags.get("source:" + key, "").startswith(
                ("https://", "http://")
            )
            if key == "opening_hours":
                old = tags.get(key, "")
                # An enriched catalog can contain our own quoted restrictions.
                # The patcher checks the original PBF for mapper comments.
                if previously_sourced and (old == fields[key] or '"' in old):
                    continue
                if (
                    (not previously_sourced and hours.matches(old, fields[key]))
                    or (old and hours.parse(old, osm=True) is None)
                    or re.search(
                        r'(?i)\b(?:PH|SH|week|Jan|Feb|Mar|Apr|May|Jun|Jul|Aug|Sep|Oct|Nov|Dec|sunrise|sunset|unknown)\b|[\["|+]',
                        old,
                    )
                ):
                    del fields[key]
            elif not previously_sourced and (
                key in tags
                or key.removeprefix("contact:") in tags
                or "contact:" + key in tags
            ):
                del fields[key]
        yield {
            "poi_id": poi,
            "osm": osm,
            "version": version,
            "sources": sources,
            "fields": {
                k: {"value": v, "source": facts[k][v]} for k, v in fields.items()
            },
        }
