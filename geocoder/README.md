# Cardinal geocoder experiment

The service embeds upstream OpenGeocode (OG) at the revision in Cargo.toml.
OG builds its own pack and ranks text candidates. Cardinal imports the
patched extract and WOF export into SQLite. The two artifacts have
different coverage by design.

* `GET /v1/search` uses Airmail's request parser and response serializer.
  It joins OG candidates by OSM type and ID. The catalog supplies the
  original tags, geometry, POI ID and OSM version. Search uses OG's public
  address and place searchers for both completed queries and suggestions.
  Street address matches include a search-only `matched_address` with
  `housenumber`, `street`, `unit` and `postcode`. The app displays it
  above the name when the match resolves to a POI. Multiple POIs at
  one address retain separate IDs. The canonical name and address stay
  the same when the user opens or saves the place.
* `GET /v1/place` accepts `poi:`, `osm:`, `wof:` and `postcode:` IDs. Map
  taps go straight to the catalog, including for unnamed objects OG never
  indexed. An optional `serve --poi-status PATH` enables Airmail's extended
  404s. The service never transfers an ID to a nearby feature.
* `POST /v1/explore` accepts one to sixteen chip strings, a bounding box
  and optional focus, language and limit. The grammar and vocabulary are
  shared with the Explore work in `airmail/airmail/src/explore`. Each chip
  may contain `&`, `|` and parentheses. Chips intersect. Results use
  Airmail's point representation, ordered by distance from focus or the
  viewport center. The default limit is 10 and the maximum is 50.

## Build and run

From the repository root, supply one immutable OSM PBF with element
versions, all nodes, way locations and the POI tags from
[poi_service patch](../poi_service/README.md#adding-identifiers-to-an-extract).
Use its `--locations-output` or run `osmium add-locations-to-ways -n` on
a patched extract. Supply the corresponding wof_service JSON response
with a top-level `places` array and boundaries. For prominence ranking, pass the QRank CSV or gzipped CSV used
by Cardinal's POI pipeline. OG reads the file directly, using Wikidata IDs
from the original extract. Omitting it leaves the pack without QRank
importance. Adding it later requires rebuilding the pack. OG may download
other build resources on first use.

```sh
cargo build --release --locked --manifest-path geocoder/Cargo.toml
bin=geocoder/target/release/cardinal-geocoder
RAYON_NUM_THREADS=10 "$bin" build --pbf wa.osm.pbf --wof wa.json --qrank qrank.csv.gz --dir wa
"$bin" serve --dir wa --bind 127.0.0.1:8080
```

If the patched PBF omits untagged nodes, pass the corresponding full
extract as `--og-pbf`. Both headers must have the same replication timestamp.
The operator must also ensure identical coverage. The OG memory budget
applies to the pack builder only. Catalog construction keeps relation
members in memory and allows up to 6 GiB for the SQLite page cache.

Use a fresh directory per build. After an interruption during OSM catalog
construction, use the same binary and unchanged files with
`"$bin" resume-catalog --pbf wa.osm.pbf --dir wa`. The reader rescans for
relation geometry and skips committed batches. The writer checkpoints
every 40 million objects and before building the secondary indexes.
Earlier stages require a fresh build if interrupted.

Keep `pack/`, `catalog.sqlite` and `areas.sqlite` together. The reader checks the OG generation against SQLite at startup
and on every new database connection. A server that needs additional
Explore tags rejects an older catalog. The WOF export is only needed at build time. Switch snapshots by starting a fresh
process. The service runs separately from Airmail.

```sh
curl 'http://127.0.0.1:8080/v1/search?q=400+broad+s&prefix=true&focus=-122.325,47.625'
curl 'http://127.0.0.1:8080/v1/place?id=poi:41525622'
curl 'http://127.0.0.1:8080/v1/explore' -H 'Content-Type: application/json' \
  -d '{"chips":["restaurant","vietnamese | thai"],"bbox":[-122.38,47.57,-122.29,47.66],"limit":10}'
```

## Single release archive

Keep the memory-mapped pack on the host filesystem and compress both
SQLite files together with 16 KiB SquashFS blocks. The archive omits
build caches, audit files and optional POI status data. Package only a
finished, immutable directory. Allow space for both the image and tar.

```sh
python3 geocoder/package.py wa wa.tar --level 3
mkdir -p release/data
tar xf wa.tar -C release
sudo mount -t squashfs -o loop,ro release/catalog.sqfs release/data
ln -s data/catalog.sqlite data/areas.sqlite release/
"$bin" serve --dir release
```

## Coverage and limits

* `cardinal:poi_id` is accepted only with an exact matching
  `cardinal:version`. A unique index enforces one current object per ID.
  Objects without a stable ID can still carry their OSM ID. Cardinal's
  internal tags are removed from the response.
* WOF containment uses the representative point and ancestor hierarchy.
  OG areas link to a containing WOF area by a shared source name. An
  exact placetype wins. Otherwise the match must be unique within the
  corresponding administrative band. OG districts can represent counties
  or boroughs. Postcodes need an agreeing country. Streets
  and merged POIs return the OG source object's shape. Records without
  a resolvable source are skipped. Clipped polygons can lack a usable
  shape. An explicit label or administrative seat can stand in for a
  missing boundary. Routes use member lines, node groups a member point.
  Nonpolygon groups made up entirely of relations use a representative
  point from the direct members with usable geometry. This is one hop,
  independent of source order. The group retains its own ID and tags.
  Deeper groups without a directly located member remain unresolved.
* OG ranks a bounded set before Cardinal filters by kind, tags, WOF area
  and shape. Selective filters can underfill. OG applies point bounds
  first, so a shape crossing the box may be absent. `typos=false`
  excludes candidates OG flags with edits. OG controls tokenization,
  expansions and scoring. Completed searches use OG's mixed suggestions.
  Autocomplete calls OG's place ranker with the caller's surrounding
  areas. Its private HTTP handling of categories, area-only queries and
  final feature grouping is not fully exposed by the library. Results
  can therefore differ from OG's native endpoints. The adapter uses no
  Airmail category model.
* When the map center and focus differ, two parallel searches retrieve
  candidates. The adapter merges the two OG lists by rank and breaks
  ties with the stronger of Airmail's viewport and focus boosts. Only
  `bbox` imposes hard bounds. Identical centers share one lookup.
* Explore enumerates indexed tag values in the viewport. It chooses the
  least frequent required set for AND and unions alternatives for OR,
  then checks the complete expression on original tags before limiting.
  The service scans north and south from the focus latitude. Once the
  requested number of places pass every filter, the distance to the
  farthest one bounds the remaining scan in each direction. Ties are
  retained for the ID tiebreaker. Sparse results can still require the
  full range. Opening hours use the feature's local time. Holiday
  calendars and pagination are unavailable.
* The server looks up WOF shapes and postcodes on disk. The pack and
  its place table are memory mapped. Warm serial loopback timings do
  not predict cold starts or concurrent performance.

## Checks

```sh
cargo test --locked --release --manifest-path geocoder/Cargo.toml
CARDINAL_WA_DIR="$PWD/wa" cargo test --locked --release --manifest-path geocoder/Cargo.toml -- --include-ignored
python3 -B geocoder/washington.py wa
cargo build --locked --release --manifest-path geocoder/Cargo.toml --example og_reference
python3 -B geocoder/evaluate.py wa --region wa --reference
python3 -B geocoder/evaluate.py planet --reference
```

The ignored test and Python probe use specific Washington identities.
Run the HTTP ranking checks on a QRank-enabled build. On a pack built
without QRank, a namesake POI can precede the city for the completed
Seattle query with both biases.
The test verifies that a map tap on unnamed bicycle parking resolves even
though no OG record has that primary OSM source. The probe starts a
temporary loopback server and checks ID round trips, filters and geometry.
It measures serial HTTP requests including JSON decoding on a warm
connection. For each input it takes the median of five calls, then reports
the median and nearest-rank p95 across inputs. The 78 prefix cases include
out-of-region and very short inputs. The place cases use all distinct IDs
from those results and a restaurant query. Explore repeats four chip
combinations. They measure latency only. Relevance and throughput need separate tests.


The evaluator runs the existing Airmail search corpus with its original
flags, then with prefix and typo handling enabled. Both runs request ten
point results. The expected name, kind, distance, tags and area come from
the same evaluator as Airmail. This measures server results before any
on-device ordering. The corpus includes category requests.

With `--reference` it also launches the pinned OG HTTP server on the same
pack and compares the 78 prefixes with and without a Seattle focus. There
is no viewport in this comparison since OG accepts a single focus. It
compares OSM source IDs, reports WOF and other incomparable identities
separately, and tries to reopen absent OG sources through the place
endpoint. Add `--verbose` for rows. The reference server is a test example
and is never launched by the Cardinal service.
