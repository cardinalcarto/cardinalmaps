# Cardinal offline search packs

This server-side builder generates one Open Geocode pack per XYZ z8 cell.
Each pack contains its own Who's On First (WOF) administrative data.
The phone and server use the shared reader in `airmail/regional`. The server
combines regional suggestions with full global Airmail records. It needs no
basemap tiles at runtime.

## Default offline behavior

Cardinal builds **one Open Geocode index on the device** across all ready
areas. It reads z14 features from the existing basemap in coordinate order,
skips duplicate tiles, joins streets, and combines completed WOF downloads.
The shared writer is in `crates/geocoder_flutter/src/pack_builder/`.
Both local and prebuilt packs support the same category model, public IDs,
addresses and tile-backed POI details.

On upgrade the existing Airmail index stays available. The first sync
builds from the tiles and cached WOF responses without fetching missing
data for existing areas. A region with no cached WOF can still search its
tiles. Later syncs retry missing WOF as usual. New regions fetch WOF once
when configured. Adding or removing regions rebuilds the combined index.
The app opens the staged generation and its place table before atomically
replacing `search/current.json`. The manifest's `engine` field marks the
migration complete. Allow space for the old index and the build at once.

If migration fails with the same coverage, the app keeps using the old
generation and retries at the next sync. If new coverage cannot be indexed,
it tries the Airmail writer. The reader continues to support both formats.
To test prebuilt cells explicitly, set `CARDINAL_SEARCH_PACKS_URL` to the
geocoder API base including the proxy path (for example
`https://api.cardinalmaps.co/geocoder`). Leave it empty for local builds.
The ordinary online geocoder URL does not enable pack downloads.

### Compare local builds

From `crates/`, use an MBTiles extract and a directory of unpacked WOF
responses. An empty directory exercises the tile-only path. Use fresh
output paths. Supply the same models, locale, focus and flags for both.

```sh
cargo build --release --locked -p geocoder_flutter --example offline_index
bin=target/release/examples/offline_index
"$bin" build --tiles "$TILES" --wof "$AREAS" --out baseline
"$bin" build --tiles "$TILES" --wof "$AREAS" --out device --pack
for index in baseline device; do
  "$bin" search --index "$index" --tagger "$TAGGER" --categories "$CATEGORIES" \
    --lang en --focus -122.342,47.613 --limit 5 --prefix --typos \
    seattle 'space nee' '400 broad st' 'banh mi'
done
```

A Seattle smoke benchmark used 140 z14 tiles spanning two z8 cells,
188 searchable WOF places and 219,318 documents. The device index adds
13,191 address aliases. The same coverage would require about 154 MB of
full z8 downloads before filtering. The local build needs no pack download.

| Linux x86-64, four logical CPUs | Airmail | Local Open Geocode |
| --- | ---: | ---: |
| Index including place table where applicable | 37.3 MB | 27.4 MB |
| Median build time over three runs | 4.38 s | 4.48 s |
| Median peak process memory during build | 161 MiB | 193 MiB |
| Open with pruned English models | 146 ms | 177 ms |
| Peak search process memory | 109 MiB | 128 MiB |
| Warm median / p95 | 1.0 / 1.6 ms | 0.8 / 1.7 ms |

The search run used 30 names, addresses, prefixes and categories repeated
ten times after one warmup pass, with the options above. Times include
native result conversion, excluding Dart, tile hydration and rendering.
Files were on a memory filesystem. These figures are specific to the
extract and host. The ID list and compressed records grow with the build,
and searches without a category model may initialize the upstream
multilingual catalogue. Measure memory on target phones with larger areas
before rollout.

## Build a release

Run these commands in `search_packs/` with the Rust toolchain used by
Cardinal. Set `MAP` to the local Cardinal MLT PMTiles file, `WOF` to the
matching WOF SpatiaLite database and `RELEASE` to the map release ID.
Use immutable snapshots. The builder stamps the supplied ID into the pack.
It cannot infer whether two separately supplied inputs belong together.

```sh
cargo build --release --locked
export RAYON_NUM_THREADS=4
target/release/cardinal-search-packs build \
  --map "$MAP" --wof "$WOF" --release "$RELEASE" \
  --cell 40/89 --cell 41/89 --squashfs --output search.sqfs
```

The example covers both sides of Seattle. Give each cell as `X/Y`.
Use `--all` in place of the cell list to enumerate the z8 grid.
The builder reads all available z14 children in column order, including
sparse tiles. It skips cells with no z14 input or no indexable records.
A cell with only WOF records can still produce a pack.

The build processes one cell at a time and reuses the WOF database and
PMTiles file. It stages the complete tree beside the destination. Budget
for that tree, the current writer's scratch space, and the compressed image.
A failure aborts the build. An existing release is never updated in place.
There is no job resumption or parallelism across cells yet.

With `--squashfs`, install `mksquashfs` and `unsquashfs` from squashfs-tools.
The image uses Cardinal's zstd level 3 and 128 KiB blocks. Without that flag,
`--output` names a fresh directory with the same contents.

## Build the combined server image

Use the same map snapshot, POI ID ledger and WOF data as the global server
index. Use the map **release date including its suffix** as `RELEASE`, exactly
as pinned by the app. The server release can have a different date.
Set `GLOBAL` to the read-only mount or extracted root of the existing
data pipeline's geocoder image. It must contain `index/`, `categories/` and
`tagger.model` for the current schema. Keep the pipeline's `geocoder.json`.

```sh
bin=target/release/cardinal-search-packs
"$bin" build --map "$MAP" --wof "$WOF" --release "$RELEASE" --all --output regional
"$bin" bundle --packs regional --geocoder "$GLOBAL" --output geocoder.sqfs
unsquashfs -s geocoder.sqfs
```

The second command checks each pair's digests, release and coordinates before
packing the server files and `8/` and `manifest.json` together. A mounted
standalone search.sqfs works as the input too. Use the existing
[geocoder publisher](../publish/README.md#geocoder) with the combined
image, original schema metadata and models. Publish a new immutable date.
Only one image goes to object storage for all search cells.

## Inspect downloaded data

```sh
unsquashfs -d sample search.sqfs manifest.json 8/40/89.ogp 8/40/89.ogp.places
bin=target/release/cardinal-search-packs
"$bin" verify sample/8/40/89.ogp
"$bin" inspect sample/8/40/89.ogp --text '400 Broad St'
"$bin" inspect sample/8/40/89.ogp --id wof:101730401
"$bin" inspect sample/8/40/89.ogp --tag cuisine=vietnamese --limit 5
```

The verifier checks the native pack and place-table fingerprint, walks every
Cardinal record and checks reverse ID lookups, tile ownership, address links
and the ordering and ranges of category postings. It does not read the original
map tiles. The inspector resolves public IDs and shows WOF parents.
Text mode runs native suggestions. Tag mode shows the candidates for an exact
Airmail term in record order. A query like `banh mi` will need the category
model to supply `cuisine=vietnamese` in addition to text matches. The inspector
does not predict tags or combine results across regions.

## Release and identity contract

Publish one image per release. The geocoder serves
`GET /v1/packs/MAP_RELEASE/8/X/Y.json` (metadata for one cell),
`Y.ogp` and `Y.ogp.places` (range-capable files). Older map pins get
HTTP 404 when the deployed image lacks that release. The manifest
contains a schema version, the map release, region counts and SHA-256 hashes
and lengths for both files of each cell. Download both files as a pair,
verify them against a trusted release manifest and switch generations together.
SquashFS compression saves space on the server. The mounted files are
uncompressed by the filesystem before HTTP delivery.

- Administrative places, aliases, labels, bounds and containment come from
  WOF. The builder uses the same WOF IDs the map pipeline puts on tiles and
  falls back to WOF point-in-polygon tests. The full local service response,
  including simplified boundaries and ancestor-only records, is retained in
  `cardinal/wof`. Ancestor-only entries support display and are excluded from
  standalone suggestions. Open Geocode has a fixed number of hierarchy levels,
  so the catalogue also retains each feature's complete list of WOF IDs.
- `cardinal/ids` maps Cardinal IDs to local rows. `cardinal/records` and
  `cardinal/offsets` resolve a row from a compressed block of 32 records.
  Address matches for businesses lead back to the primary POI. Repeated stable
  POI or WOF IDs fail a build. Local IDs follow the current offline document
  rules and may change when a street is rejoined across different tile sets.
  Open Geocode does not have a WOF source type. Its internal negative source
  keys only serve the native codec. Use the catalogue for any public result.
- A stable POI points to its z14 feature for full metadata. A downloaded z8
  cell may cover more than the user's map. The client must handle missing
  tiles and must never hydrate against an unrelated release. Non-pointer
  feature metadata is retained in the pack.
- `cardinal/categories` uses Airmail's category, cuisine and diet terms.
  `cardinal/region` ties the pack to an XYZ cell and a release. The low-level
  Open Geocode API is pinned in Cargo.toml. Review pack compatibility and
  rebuild tests before upgrading.

## Checks

```sh
cargo test --release --locked
cargo clippy --release --locked --all-targets --no-deps -- -D warnings
cargo fmt --check
```

Tests construct local fixtures. Before rolling out, also exercise a full
planet build, high-density cells, cross-cell ranking and duplicate handling,
deletion and replacement of installed regions, stable links across map
releases, and on-device memory and latency. See [server rollout](../deploy/geocoder/README.md).
