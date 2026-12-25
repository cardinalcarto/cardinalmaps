# From business websites to a patched planet

The crawler reads a Cardinal geocoder catalog, visits the listed websites,
and exports observations. The POI service imports a complete snapshot into
PostgreSQL. Its next database-backed patch writes the map and geocoder PBFs.
No edits are sent to OpenStreetMap.

**Keep pilot snapshots away from the production database.** Import replaces
the entire private enrichment snapshot, even if the file covers only two
businesses. A successful fetch also doesn't establish that the hours are
right. See the [pilot results](#pilot-results) before enabling publication.

## 1. Prepare the inputs

Start in this directory on Linux with Python 3.12+, uv and the SQLite CLI.
Use absolute paths. Set `CATALOG` to the [geocoder build](../geocoder/README.md#planet-release)'s
`catalog.sqlite` and `CONTACT` to a public URL where a site owner can reach
the operator. Choose a new local work directory per sweep. Keep it between runs.

```sh
set -eu
: "${CATALOG:?set the path to catalog.sqlite}" "${CONTACT:?set the public contact URL}"
work="$HOME/cardinal-sweeps/$(date -u +%Y%m%d)"
mkdir -p "$work"
state="$work/sweep.sqlite"
uv sync --locked
sqlite3 -readonly "$CATALOG" 'SELECT generation FROM meta;'
```

The catalog supplies stable POI IDs, element versions, coordinates and tags.
It must use the same POI identities as the patch database. Use the planet
catalog for a global shared-URL check. A regional extract cannot identify a
distant duplicate outside its coverage. For a first build without a catalog,
[build one](../geocoder/README.md#prepare-the-inputs) from an identity-patched
extract before starting the first sweep.

## 2. Create the queue

```sh
uv run --locked python -m crawler "$state" seed "$CATALOG"
sqlite3 -readonly "$state" 'SELECT generation,cursor,phase FROM sweep;
  SELECT state,count(*) FROM sites GROUP BY state;'
```

Seed scans the read-only catalog in ID order. It checkpoints every 100,000
catalog IDs. Repeat the command after interruption with the same catalog.
The phase changes from `seed` to `pages` when the inventory is complete.

- Include stable POIs with `website` or `contact:website`, even without hours.
- Queue each normalized URL once. Ignore scheme, www, trailing slashes,
  fragments and common tracking parameters. Keep branch paths and query values.
- Exclude the whole URL if any pair of OSM centers is over 500 m apart.
  Repeat the check on final redirect destinations before export and media.
- Reject a POI if an extracted website coordinate is over 500 m away.
  Website coordinates are discarded after that check.

### Optional transfer to a different machine

Only the seed step needs the large catalog. Stop the writer and make a
consistent standalone SQLite copy, including committed WAL data. Use an
unused destination filename and allow space for the copy.

```sh
(cd "$work" && sqlite3 sweep.sqlite "VACUUM INTO 'transfer.sqlite';")
sqlite3 -readonly "$work/transfer.sqlite" 'PRAGMA quick_check;'
```

Transfer that file and the crawler checkout to the crawl host. Set `work`,
`state` (to the transferred file) and `CONTACT` there. Continue on one copy
only. The crawler needs no PostgreSQL credentials. Send the completed
snapshot back to the build host in step 5.

## 3. Run a pilot and resume

The crawler reads one page per listed website URL after redirects.
It extracts links as metadata without crawling their destinations.
This also applies when the page has a link named for the exact branch.
Exporting an older queue uses only evidence from the listed URLs.

### Optional local Qwen extraction

Use `--qwen` on every page run, including resumes, to extract qualified
hours and service notes. The crawler expects an OpenAI-compatible chat
server at `http://localhost:8731/v1/chat/completions`. The default model is
`halogen-qwen4-35b-a3b`. Pass `--qwen MODEL` to specify a different name.
The server must accept `reasoning_effort=low`. The crawler never loads
the model itself.

```sh
uv run --locked python -m crawler "$state" run --contact "$CONTACT" \
  --qwen --pages-only --limit 4
sqlite3 -readonly "$state" "SELECT final_url,json_extract(evidence,'$.qwen')
  FROM sites WHERE state='done' LIMIT 20;"
```

Qwen gets the branch identity, page URL, date, short text excerpts and
structured schedules. It receives no existing OSM hours. Only a page with
one eligible target and hours or access clues goes to the model. At most four local
requests run at once. The same location and shared-URL checks still govern
publication. If the server goes down, restart it and repeat the run command.

The model supplies named weekdays and intervals. The crawler validates
the intervals, checks comments against the page text, and renders the
[OSM opening hours grammar](https://wiki.openstreetmap.org/wiki/Key:opening_hours/specification).
The following are examples of individual rules.

| Rule | Meaning |
| --- | --- |
| `Sa "By appointment"` | Saturday has unknown walk-in availability. No appointment times were given. |
| `Th 11:00-17:00, Th 17:00-22:00 "Reservations required"` | Walk-ins until 5 pm, then unknown with the restriction attached. |
| `Sa 21:00-23:00 open "Bar service only"` | Open with limited service. |
| `Su off "Private event"` | Closed with a reason. |

Only explicitly open or ordinary unqualified intervals count as open.
A comma adds a rule on the same day or preserves an overnight interval.
The crawler preserves mapped hours that it cannot interpret as an ordinary
week, including calendar exceptions such as `easter -2 days off`. An OSM time
range alone applies every day. In a weekday schedule an omitted day is closed.
Website schedules still need to account for the whole week.
A website interval of `00:00-00:00` denotes a closed day. In existing
OSM hours the same interval spans 24 hours. Appointment restrictions from
a previous crawl can be refreshed when patching the original PBF. The
patcher keeps any quoted restrictions already present in that file, even
when a mapper supplied a website as the source.
A null or invalid public week suppresses a schedule update from that page.
The model can still misread the day, time or scope of a real quote.

Cardinal uses `opening_hours:notes` for practical information about visiting
the business. Examples include call-ahead requests, after-hours entry
instructions, kitchen schedules, different cutoffs by weekday and Pizza Pi's
final half hour of slices only. The model can select other useful instructions.
Kitchen times do not shorten the public schedule. A call-ahead request
alone does not imply a booking requirement.

The crawler verifies excerpts against visible text, preserves the page's
capitalization and joins whole excerpts up to 255 characters. A note can
fill a missing field even when public hours already match or the page
gives no schedule. The patch adds `source:opening_hours:notes` alongside it.
When the model repeats structured hours that disagree with a single
complete visible week, the visible week wins.

### Start the crawl

To run a small pilot use

```sh
uv run --locked python -m crawler "$state" run --contact "$CONTACT" \
  --pages-only --host-rps 1 --total-rps 1 --limit 2
sqlite3 -readonly "$state" 'SELECT state,error,count(*) FROM sites GROUP BY state,error;
  SELECT rejected,count(*) FROM targets GROUP BY rejected;
  SELECT phase FROM sweep;'
```

The limit counts jobs started **this invocation**, excluding extra HTTP
requests for robots and redirects. Repeat to process the next two jobs.
A limited run on a full queue cannot export until all page jobs finish.
Check the state counts even if the command exited successfully. Failures
are recorded per job and stay terminal for this sweep. An interrupted
in-flight job may repeat. Start a new SQLite file to refresh completed sites.

To finish the page queue, omit the limit. This can visit millions of sites.

```sh
uv run --locked python -m crawler "$state" run --contact "$CONTACT" --pages-only
```

The defaults are `--host-rps 1 --total-rps 10` including robots requests,
redirects and media on the public web. Run one crawler per egress budget.
The user agent is `CardinalPOI/1.0` with the supplied contact. The crawler
checks robots rules for each origin, spaces requests and skips hosts on
backoff. After redirect checks and media queue creation the phase is `ready`.

### Inspect results and advertising

The extractor reads up to 2 MiB of static HTML per page.
It uses JSON-LD, common Microdata fields, links and English weekly schedules.
Complete visible hours take precedence over conflicting structured data.
A structured schedule alone can replace existing hours. Recognized holiday
and seasonal rules are preserved. Other updates fill missing contact,
action, reservation, payment and price fields. Existing social profiles
take precedence in both OSM spellings, such as `instagram` and
`contact:instagram`. A missing profile on a different network can still
be added.

Price tiers must be exactly `$`, `$$`, `$$$` or `$$$$`. For phones the
crawler removes the extra slashes in `tel://` links, checks formatting
and requires 6–15 digits. It checks the numbering plan for international
numbers starting with `+` and national numbers with an OSM `addr:country`
region code. Other national numbers get format checks only. Export
rechecks saved evidence, so re-export older queues before importing.
Malformed links are discarded during extraction and checked again at
export. A page with an invalid final URL cannot supply attributed fields.

To inspect the evidence for individual sites and sample flagged pages,
even during a crawl, run

```sh
sqlite3 -readonly "$state" "SELECT final_url,json_extract(evidence,'$.visible'),
  json_extract(evidence,'$.structured') FROM sites WHERE state='done' LIMIT 10;"
uv run --locked python -m crawler "$state" ads --limit 50
sqlite3 -readonly "$state" 'SELECT network,count(DISTINCT id) FROM ad_sites GROUP BY network;
  SELECT publisher,count(DISTINCT id) AS sites FROM ad_sites
  WHERE publisher IS NOT NULL GROUP BY publisher ORDER BY sites DESC LIMIT 50;'
```

The sample gives original and final URLs, timestamps, POI IDs and evidence
tuples (network, marker, publisher ID if available). Static AdSense, Google
Publisher Tag, Taboola and Outbrain markers are recorded for spot checks.
They do not block publication. Analytics and conversion tags alone do not
trigger them. The crawler never loads ads or executes scripts.

## 4. Optional media quarantine

Pages-only runs still record image candidates. To download them later,
use the same state file, a private bucket with public access disabled and
boto3 credentials restricted to writing the `poi-media/` prefix. The bucket
must support conditional PutObject with If-None-Match. Add `--endpoint` for
compatible S3 providers. This command finishes any remaining page jobs first.
The queue records the bucket and the SDK's resolved endpoint, including
environment overrides. Resume against the same destination. For legacy queues
with completed uploads and no endpoint record, page export still works.
To continue uploads, first verify where the existing objects were written
and set `sweep.endpoint` to that exact SDK endpoint without a trailing slash.
If the destination is unknown, start a new sweep.

```sh
uv run --locked python -m crawler "$state" run --contact "$CONTACT" --bucket "$PRIVATE_BUCKET"
sqlite3 -readonly "$state" 'SELECT count(*) AS queued,count(object_key) AS stored,
  count(error) AS failed FROM media;'
```

The crawler keeps up to two logos and four photo candidates per page.
It accepts JPEG, PNG, GIF and WebP signatures up to 8 MiB and stores original
bytes as opaque attachments keyed by SHA-256. Treat them as untrusted.
`media` and `site_media` link object keys to URLs, roles and sites.
Media uploads are independent of export. Media and ad signals stay out of
the POI snapshot.

## 5. Export a complete snapshot

```sh
test "$(sqlite3 -readonly "$state" 'SELECT phase FROM sweep;')" = ready
uv run --locked python -m crawler "$state" export > "$work/sweep.snapshot.partial"
tail -n 1 "$work/sweep.snapshot.partial"
mv "$work/sweep.snapshot.partial" "$work/sweep.snapshot"
(cd "$work" && sha256sum sweep.snapshot > sweep.snapshot.sha256)
```

With `set -e`, a failed export stops before the rename. The last line is
`END N`, where N counts POI observations including rows with no changes.
A missing trailer, count mismatch or empty snapshot fails import. Review
failure counts before replacing an earlier sweep. Keep the previous good
snapshot for rollback. If transferring hosts, copy both the snapshot and
its checksum and point `work` at their destination on the build host.

## 6. Import into the POI service

From the repository root on the build host, use Rust, PostgreSQL client
tools, osmium-tool and the [existing POI identity database](../data_pipeline/PLANET.md#how-poi-identifiers-reach-the-build).
Set `POI_DATABASE_URL` securely, `PLANET_PBF` to the original versioned
planet and `QRANK` to the same QRank CSV or gzip file as the geocoder.
Use a test database for a limited extract. Do not bootstrap an unrelated
set of identities for an existing catalog.

```sh
set -eu
: "${work:?set the sweep directory}" "${POI_DATABASE_URL:?set the POI database URL}"
: "${PLANET_PBF:?set the original planet path}" "${QRANK:?set the QRank path}"
cargo build --release --locked --manifest-path poi_service/Cargo.toml
POI_SERVICE="$PWD/poi_service/target/release/poi_service"
export DATABASE_URL="$POI_DATABASE_URL"
(cd "$work" && sha256sum -c sweep.snapshot.sha256)
"$POI_SERVICE" covers --input "$PLANET_PBF"
"$POI_SERVICE" checkpoint --with-enrichment > "$work/before.checkpoint"
```

If `covers` fails, bring the database up to the input timestamp using the
normal replication process. The following command **replaces the full
private enrichment snapshot**. Check the database target and sweep scope
before running it. Keep the same database for patching.

```sh
"$POI_SERVICE" import-enrichment --input "$work/sweep.snapshot"
"$POI_SERVICE" checkpoint --with-enrichment > "$work/build.checkpoint"
cat "$work/build.checkpoint"
```

Check the import log's matched count against the trailer. Only active rows
matching the stable ID, OSM type, element ID and version qualify. A partial
match can commit. Failed imports roll back. A later OSM version needs a new
observation. The private snapshot persists until replaced. The ordinary
identity checksum stays unchanged. The extended checkpoint includes a digest
of the matched rows in POI ID order. Reimporting the same file can produce a
new digest when the set of active matching versions has changed.

## 7. Patch both planet files

Use a fresh output directory with space for a disk-backed node index,
the locations input and both outputs. If an unpatched locations file from
this exact planet already exists, reuse it and skip the osmium step.
For a tiny test extract use `-i sparse_mem_array` instead of the dense disk
index, which scales with the largest node ID even for two nodes.

```sh
build="$work/patched"
mkdir "$build"
osmium add-locations-to-ways --keep-member-nodes -i "dense_file_array,$build/nodes.idx" \
  -o "$build/planet-low.osm.pbf" "$PLANET_PBF"
POI_SERVICE_CHECKPOINT="$(cat "$work/build.checkpoint")" "$POI_SERVICE" patch \
  --input "$PLANET_PBF" --output "$build/planet-ids.osm.pbf" \
  --locations "$build/planet-low.osm.pbf" \
  --locations-output "$build/planet-low-ids.osm.pbf" --qrank "$QRANK"
"$POI_SERVICE" checkpoint --with-enrichment > "$work/after.checkpoint"
cmp "$work/build.checkpoint" "$work/after.checkpoint"
```

Exit 75 means the expected checkpoint changed before the patch began.
Capture a fresh checkpoint and retry. If the checkpoint changed during the build, identify which input advanced
and repeat from a consistent snapshot. For a rollback, reimport the retained
good snapshot and patch the original files again. Public `patch --releases`
has no private corrections.

**Client cache limitation.** Rebuilding the files withdraws a correction from
the new release. An existing Cardinal client can keep a cached field or its
source when it merges a record with the same OSM version. A client update
needs to handle same-version withdrawals before a rollback can reliably
remove those values from saved places.

| File | Consumer |
| --- | --- |
| Original `$PLANET_PBF` | OpenGeocode pack, `--og-pbf` |
| `planet-ids.osm.pbf` | Map tiles |
| `planet-low-ids.osm.pbf` | [Cardinal geocoder catalog](../geocoder/README.md#planet-release), `--pbf` |

Both patched outputs carry a final page URL in `source:<field>` alongside
each applied value. These URLs become public. The PostgreSQL OSM tags stay
unchanged. Check the same known changed element in both files. The example
uses Lost Lake Cafe. On a planet these lookups may entail large scans.

```sh
osmium fileinfo "$build/planet-low-ids.osm.pbf" | grep LocationsOnWays
for file in "$build/planet-ids.osm.pbf" "$build/planet-low-ids.osm.pbf"; do
  osmium getid "$file" n2158750446 -f osm | grep -E 'k="(opening_hours|source:|cardinal:)'
done
```

## Pilot results

### Single page

On 2026-12-24 a test used two real version-7 Seattle nodes, an isolated
catalog, and a disposable PostgreSQL database populated with those two
identity mappings. Each run processed one page job. Early export failed,
resume completed the queue, and importing a deliberately truncated file
left the previous digest intact. Both PBFs contained 11 changes with their
sources. No media was downloaded.

| POI | Observed result |
| --- | --- |
| Lost Lake Cafe, `n2158750446` | Six fields. The visible weekly schedule superseded both OSM's `24/7` and the stale metadata. |
| Pizza Pi, `n2323851976` | Five fields. The homepage metadata incorrectly moved Thursday opening from 11 am to 4 pm. The visible [Restaurant page](https://www.pizzapivegan.com/restaurant) agreed with OSM. |

The Pizza Pi example illustrates the limitation of using only the listed
page. When a business publishes its correct hours and service notes on
another page, the crawler can miss those details and propose stale hours.

### Local Qwen replay

In a replay of cached Seattle pages, Ironman and Granlund retained their
mapped appointment comments. Ironman gained a call-ahead note.

Eight additional synthetic cases exercised new reservation and appointment
comments, limited bar service, differing kitchen cutoffs, call-ahead requests
and after-hours entry through both patch outputs. These selected cases
test the format and pipeline only.

For the offline suite, run `uv run --locked python -m unittest discover`
from this directory.
