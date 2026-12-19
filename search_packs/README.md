# Cardinal offline search packs

This server-side builder generates one Open Geocode pack per XYZ z8 cell.
Each pack contains its own Who's On First (WOF) administrative data.
The phone and server use the shared reader in `airmail/regional`. The server
combines regional suggestions with full global Airmail records. It needs no
basemap tiles at runtime.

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
