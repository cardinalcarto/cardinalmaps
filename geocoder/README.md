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

### Offline Explore

Building the phone's Airmail index also indexes Explore from the downloaded
[z14 basemap](../planetiler-openmaptiles/README.md#offline-explore). Both
`poi` and `geocoder` need stable IDs and `cardinal:explore=1`. For each
pointer, the builder evaluates the vocabulary against the source tags
and indexes the matching concepts. It stores opening hours separately so
the reader can check the local time at the place. Unnamed facilities are
available for Explore and ID lookup without appearing in autocomplete.

Airmail intersects the chip postings with the existing S2 covering and
checks exact viewport bounds. It computes refinement counts on all matches
before limiting results to the ten nearest the viewport center. Only these
pointers need tile reads, grouped by tile. The index also contains a packed
coverage file (`explore-tiles-v1`, four bytes per z14 tile). Missing coverage
and older maps are reported separately from a valid search with no results.

The device rebuilds older indexes from local downloads while text search
continues to use the previous index. When changing predicate definitions,
bump the Explore revision in `flutter/cardinal/lib/geocoder/search_index.dart`
to trigger a rebuild. New source keys also require a versioned tile update.

## Planet release

From the repository root, use `geocoder/planet.py` for the OG server
release. The [planet guide](../data_pipeline/PLANET.md) covers the input
downloads, environment variables and POI database. Its Dagger geocoder
step builds the older Airmail image.

### Prepare the inputs

Use one immutable set of files throughout. Record the OSM date, POI
checkpoint, WOF and QRank snapshots and the Git commit with the build log.
Install Rust, Python 3.11+, osmium-tool and squashfs-tools with zstd support.
Allow outbound downloads for Cargo and OG's typed queries and admin areas.

| Argument | Required input |
| --- | --- |
| `--og-pbf` | Original planet with element versions, Wikidata tags and all nodes. OG needs even the untagged way nodes. |
| `--pbf` | The same planet patched with versioned Cardinal POI IDs and locations on ways. Use the same POI checkpoint as the map. |
| `--wof-db` | Full Who’s On First admin SpatiaLite database. The script streams its places, boundaries and ancestors to `wof.json`. |
| `--qrank` | [QRank CSV or CSV.gz](https://qrank.toolforge.org/download/qrank.csv.gz). Supply the same file to the POI patch and OG. The patch's importance tags alone cannot populate OG's ranking data. |

Reuse the [POI patch](../poi_service/README.md#adding-identifiers-to-an-extract)
`--locations-output` if available. Otherwise, on the host with the POI
database, prepare it in a fresh directory using the planet guide's variables.
Run these commands in a shell that stops on errors.

```sh
set -eu
work="$CARDINAL_OUT/geocoder-$RELEASE_DATE"
mkdir "$work"
export PATCHED_PBF="$work/planet-low-ids.osm.pbf"
DATABASE_URL="$POI_DATABASE_URL" "$POI_SERVICE" covers --input "$PLANET_PBF"
osmium add-locations-to-ways --keep-member-nodes -i "dense_file_array,$work/nodes.idx" \
  -o "$work/planet-low.osm.pbf" "$PLANET_PBF"
DATABASE_URL="$POI_DATABASE_URL" "$POI_SERVICE" patch \
  --input "$PLANET_PBF" --output "$work/planet-ids.osm.pbf" \
  --locations "$work/planet-low.osm.pbf" --locations-output "$PATCHED_PBF" \
  --qrank "$QRANK"
```

### Build, check and recover

Put the work directory and SQLite temporary files on a large disk.
The earlier planet smoke test used about 137 GB for the raw OSM catalog
alone. Allow additional space for the pack, OG scratch, WOF export,
area catalog, SQLite indexes, temporary SquashFS image and final tar.
Preparing the patched PBF also needs the disk-backed node index and
three PBF outputs. OG defaults here to 16 threads and a 24 GiB budget.
Override with `RAYON_NUM_THREADS` and `--memory-mib`. Peak memory can
exceed that budget.

```sh
export TMPDIR="$CARDINAL_OUT"
build="$CARDINAL_OUT/og-$RELEASE_DATE"
archive="$CARDINAL_OUT/geocoder-$RELEASE_DATE.tar"
python3 -B geocoder/planet.py --og-pbf "$PLANET_PBF" --pbf "$PATCHED_PBF" \
  --wof-db "$WOF_DB" --qrank "$QRANK" --dir "$build" --output "$archive" --level 3
```

Append `--check` for a preflight without writing output. It checks the
tools, input files, matching replication timestamps, way-location header,
WOF place table and the first QRank row. Confirm both PBFs cover the same
area. Header checks cannot prove this or verify the POI checkpoint.

The build exports WOF, builds the OG pack and both SQLite catalogs, then
packages the tar. Check the log for stable POIs, WOF polygons and ranked
places. Keep `pack/generations/<generation>/audit/build-report.json` with
the build records. Packaging checks this report for nonzero QRank items
and ranked places. A pack built without QRank needs a fresh build.
The standalone packager's `--allow-unranked` is for test data only.

If interrupted during OSM catalog import, keep all inputs and the binary
unchanged. Resume the catalog and then package it. If only packaging
failed, rerun just the second command. Earlier stages require a fresh
directory.

```sh
cargo run --release --locked --manifest-path geocoder/Cargo.toml -- \
  resume-catalog --pbf "$PATCHED_PBF" --dir "$build"
python3 geocoder/package.py "$build" "$archive" --level 3
```

Run the [checks](#checks) and [mount the archive](#single-release-archive)
before [publishing](#production-rollout). The script stops after packaging.

## Build and run

For a regional experiment, the example below uses a single immutable
OSM PBF with element versions, all nodes, way locations and the POI tags
from [poi_service patch](../poi_service/README.md#adding-identifiers-to-an-extract).
Run `osmium add-locations-to-ways -n` on a patched full extract to keep
all nodes. Supply the corresponding wof_service JSON response with a
top-level `places` array and boundaries. For prominence ranking, pass
the QRank CSV or gzipped CSV used by Cardinal's POI pipeline. OG reads the file directly, using Wikidata IDs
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

Package a finished, immutable build with `mksquashfs` installed. The tar
keeps the OG pack uncompressed for memory mapping and stores both SQLite
files in one zstd SquashFS image with 16 KiB blocks. Build caches, audit
files and optional POI status data stay behind. The builder needs space
for the temporary catalog image and the tar at the same time.

```sh
python3 geocoder/package.py planet planet.tar --level 3
```

For a local smoke test, use a trusted tar and a fresh destination on
Linux with Python 3.11 or newer. The installer checks the archive layout,
copies and verifies the four members, and creates the database symlinks.
Omit `--mount` to unpack without privileges.

```sh
sudo python3 geocoder/unpack.py planet.tar release --mount
geocoder/target/release/cardinal-geocoder serve --dir release --bind 127.0.0.1:8080
# After stopping the server
sudo umount release/data
```

## Production rollout

1. Choose a new immutable release date (`YYYY-MM-DD` or `YYYY-MM-DD.N`).
   Set `RELEASE` to that date and `BUILD_COMMIT` to the commit used to build
   the data. From the repository root, use the [publisher](../publish/README.md#geocoder)
   with the bucket credentials in the environment.

   ```sh
   uv run --project publish --locked cardinal-publish geocoder \
     --target s3://cardinal-carto-public --archive planet.tar \
     --date "$RELEASE" --build-commit "$BUILD_COMMIT"
   ```

   Check that `releases/geocoder/$RELEASE/release.json` is available and
   the origin serves single byte ranges of `geocoder.tar` with HTTP 206.
   Leave the phone model release in `latest.json` unchanged.
2. Wait for the Images workflow on main to publish `cardinal-geocoder`.
   Check that each site can pull the image and has room for the new
   snapshot alongside retained releases. In **one** `cardinal_backend`
   change, set `GEOCODER_RELEASE` in `base/geocoder/release.env` to the new
   date and update the existing image mapping in `base/kustomization.yaml`.
   Keep the `name` key matching the Deployment and substitute the built tag.

   ```yaml
   - name: cardinal-airmail-flyio
     newName: ghcr.io/cardinalcarto/cardinal-geocoder
     newTag: sha-<seven-character-commit>
   ```

3. Watch the Flux rollout and check `/geocoder/health` through each site's
   public route. Verify search, stable ID lookup and Explore against the
   release. Roll back by reverting the paired pins together.

The existing privileged Deployment runs `base/geocoder/download.sh` first.
It handles retention and loop devices. The new manifest uses `archive`,
so the wrapper skips its legacy `image` download and hands off to
`/usr/local/bin/geocoder-entrypoint`. The entrypoint reads the pinned
manifest from `GEOCODER_RELEASES_URL` and downloads each member directly
into `/data/.snapshot.partial` by byte range. A node needs only one copy
of the new data. Interrupted transfers resume at the file's current size.

The installer verifies every member's size and SHA-256 before renaming
the directory to `/data/snapshot`. It loop-mounts the catalog read-only at
`snapshot/data` and starts the server on port 3000. Restarts recheck the
files and reuse an intact snapshot. A mismatch in a completed snapshot
stops startup so a pod sharing the release can keep serving its files.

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
