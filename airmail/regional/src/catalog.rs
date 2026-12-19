//! Cardinal identities are independent of Open Geocode's pack-local record numbers.
//! Resolve a hit by decompressing one block. The reverse FST supports reopening saved places.
use airmail::index::LOCAL_ID_TAG;
use airmail::poi::{Kind, PlaceId, TileId, ToIndexPoi};
use anyhow::{Context, Result, ensure};
use og::pack::{self, Reader, SealedPack};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use tantivy_fst::{Map, MapBuilder};

pub const VERSION: u32 = 2;
const BLOCK: u64 = 32;
const IDS: &str = "cardinal/ids";
const DATA: &str = "cardinal/records";
const OFFSETS: &str = "cardinal/offsets";
const TAGS: &str = "cardinal/categories";
pub const WOF: &str = "cardinal/wof";
pub const REGION: &str = "cardinal/region";

#[derive(Serialize, Deserialize, Debug)]
pub struct Details {
    pub kind: Kind,
    pub importance: f64,
    pub id: String,
    pub tile: Option<TileId>,
    pub admins: Vec<u64>,
    pub tags: Vec<(String, String)>,
    pub shape: Option<geojson::Geometry>,
    pub osm: Option<airmail::poi::OsmRef>,
}

#[derive(Serialize, Deserialize)]
// Almost every row is a feature. Boxing each one adds an allocation on every read.
#[allow(clippy::large_enum_variant)]
enum Stored {
    Feature(Details),
    AddressOf(u64),
}

pub fn identity(doc: &ToIndexPoi) -> Result<String> {
    if let Some(id) = doc.poi_id() {
        ensure!(doc.tile.is_some(), "poi:{id} has no source tile");
        Ok(PlaceId::Poi(id).to_string())
    } else if let Some(a) = &doc.wof {
        Ok(PlaceId::Wof(a.id).to_string())
    } else if let Some(o) = doc.osm {
        Ok(PlaceId::Osm(o.osm_type, o.id).to_string())
    } else if let Some(key) = doc.tag("cardinal:postcode_id") {
        Ok(PlaceId::Postcode(key.to_owned()).to_string())
    } else {
        Ok(format!(
            "local:{}",
            doc.tag(LOCAL_ID_TAG).context("missing local id")?
        ))
    }
}

#[derive(Default)]
pub struct Catalog {
    rows: u64,
    ids: Vec<(String, u64)>,
    tags: BTreeMap<String, Vec<u64>>,
    pending: Vec<Stored>,
    offsets: Vec<u8>,
    data: Vec<u8>,
}

impl Catalog {
    pub fn is_empty(&self) -> bool {
        self.rows == 0
    }

    pub fn len(&self) -> u64 {
        self.rows
    }

    pub fn add(&mut self, doc: &ToIndexPoi, alias: bool) -> Result<()> {
        let row = self.rows;
        let id = identity(doc)?;
        self.ids.push((id.clone(), row));
        if doc.kind == Kind::Poi {
            for key in airmail::index::indexed_tags(&doc.tags) {
                self.tags.entry(key).or_default().push(row);
            }
        }
        // Keep short autocomplete postings separate from category keys. The
        // native completer does not enumerate arbitrary one/two-letter prefixes.
        for name in &doc.names {
            let key = airmail::index::name_key(name);
            if key.is_empty() {
                continue;
            }
            if doc.kind == Kind::Postcode {
                self.post(format!("post:{key}"), row);
            } else if doc.kind != Kind::Address {
                let mut prefix = String::from("prefix:");
                for c in key.chars().take(2) {
                    prefix.push(c);
                    self.post(prefix.clone(), row);
                }
            }
        }
        // The WOF response retains its boundaries and localized names. Stable POIs
        // are hydrated from the matching map release, as in the current phone index.
        let shape = if doc.tile.is_none() && doc.wof.is_none() {
            match geojson::GeometryValue::from(&doc.geometry) {
                geojson::GeometryValue::Point { .. } => None,
                other => Some(geojson::Geometry::new(other)),
            }
        } else {
            None
        };
        self.push(Stored::Feature(Details {
            kind: doc.kind,
            importance: doc.importance,
            id,
            tile: doc.tile,
            admins: doc.admin_ids.clone(),
            tags: if doc.tile.is_some() {
                doc.tags
                    .iter()
                    .filter(|(k, _)| k.contains("name"))
                    .cloned()
                    .collect()
            } else {
                doc.tags.clone()
            },
            shape,
            osm: doc.osm,
        }))?;
        if alias {
            self.push(Stored::AddressOf(row))?;
        }
        Ok(())
    }
    fn post(&mut self, key: String, row: u64) {
        let rows = self.tags.entry(key).or_default();
        if rows.last() != Some(&row) {
            rows.push(row);
        }
    }

    fn push(&mut self, value: Stored) -> Result<()> {
        self.pending.push(value);
        self.rows += 1;
        if self.rows.is_multiple_of(BLOCK) {
            self.flush()?
        }
        Ok(())
    }
    fn flush(&mut self) -> Result<()> {
        if self.pending.is_empty() {
            return Ok(());
        }
        self.offsets.extend((self.data.len() as u64).to_le_bytes());
        let mut encoder = zstd::Encoder::new(&mut self.data, 3)?;
        std::io::Write::write_all(&mut encoder, &serde_json::to_vec(&self.pending)?)?;
        encoder.finish()?;
        self.pending.clear();
        Ok(())
    }

    pub fn write(mut self, pack: &mut SealedPack, wof: &[u8]) -> Result<()> {
        self.flush()?;
        self.offsets.extend((self.data.len() as u64).to_le_bytes());
        self.ids.sort_unstable();
        let mut fst = MapBuilder::memory();
        for same_id in self.ids.chunk_by(|a, b| a.0 == b.0) {
            let (key, row) = &same_id[0];
            // An OSM element can have multiple features. Retain all their forward
            // mappings and use the first for lookup. A stable POI must be unique.
            ensure!(
                same_id.len() == 1 || !key.starts_with("poi:") && !key.starts_with("wof:"),
                "duplicate {key}"
            );
            fst.insert(key, *row)?;
        }
        pack.add_section(IDS, VERSION, &fst.into_inner()?)?;
        pack.add_section(OFFSETS, VERSION, &self.offsets)?;
        pack.add_section(DATA, VERSION, &self.data)?;
        pack.add_section(
            TAGS,
            VERSION,
            &zstd::encode_all(&serde_json::to_vec(&self.tags)?[..], 3)?,
        )?;
        pack.add_section(WOF, VERSION, &zstd::encode_all(wof, 3)?)?;
        Ok(())
    }
}

fn index(pack: &Reader) -> Result<Map<og::container::Bytes>> {
    let fst = tantivy_fst::raw::Fst::new(pack.container().section(IDS, VERSION)?)?;
    Ok(Map::from(fst))
}

pub fn lookup(pack: &Reader, id: &str) -> Result<Option<u64>> {
    Ok(index(pack)?.get(id))
}

pub fn categories(pack: &Reader) -> Result<BTreeMap<String, Vec<u64>>> {
    let bytes = pack.container().section(TAGS, VERSION)?;
    Ok(serde_json::from_reader(zstd::Decoder::new(
        bytes.as_slice(),
    )?)?)
}

fn block(pack: &Reader, row: u64) -> Result<Vec<Stored>> {
    ensure!(row < pack.records().record_count(), "row outside pack");
    let offsets = pack.container().section(OFFSETS, VERSION)?;
    let data = pack.container().section(DATA, VERSION)?;
    let start = usize::try_from(row / BLOCK)? * 8;
    let offset = |i: usize| -> Result<usize> {
        let raw = offsets.get(i..i + 8).context("missing block offset")?;
        Ok(usize::try_from(u64::from_le_bytes(raw.try_into()?))?)
    };
    let bytes = data
        .get(offset(start)?..offset(start + 8)?)
        .context("invalid block")?;
    let records: Vec<Stored> = serde_json::from_slice(&zstd::decode_all(bytes)?)?;
    let first = row / BLOCK * BLOCK;
    ensure!(
        records.len() as u64 == BLOCK.min(pack.records().record_count() - first),
        "bad block length at {first}"
    );
    Ok(records)
}

fn stored(pack: &Reader, row: u64) -> Result<Stored> {
    block(pack, row)?
        .into_iter()
        .nth((row % BLOCK) as usize)
        .context("missing row")
}

pub fn resolve(pack: &Reader, row: u64) -> Result<(u64, Details)> {
    match stored(pack, row)? {
        Stored::Feature(data) => Ok((row, data)),
        Stored::AddressOf(parent) => {
            ensure!(parent.checked_add(1) == Some(row), "invalid address link");
            let Stored::Feature(data) = stored(pack, parent)? else {
                anyhow::bail!("nested address link")
            };
            Ok((parent, data))
        }
    }
}

/// Check the stored links in one sequential pass. The native pack checks its
/// own section checksums but cannot validate how Cardinal interprets them.
pub fn verify(path: &std::path::Path) -> Result<()> {
    let pack = Reader::open(path)?;
    pack.verify()?;
    pack::places::Reader::open(
        &pack::places::sidecar_path(path),
        pack.container().fingerprint(),
    )?;
    let region: serde_json::Value =
        serde_json::from_slice(&pack.container().section(REGION, VERSION)?)?;
    let device = region["device"] == true && region.get("z").is_none();
    ensure!(device || region["z"] == 8, "unexpected cell zoom");
    let mut wof = crate::wof::WofPlaces::new();
    wof.add_response(&zstd::decode_all(
        pack.container().section(WOF, VERSION)?.as_slice(),
    )?)?;
    let ids = index(&pack)?;
    let count = pack.records().record_count();
    let mut previous = None;
    let mut pointers = 0;
    let mut aliases = 0;
    let mut keys = 0;
    for start in (0..count).step_by(BLOCK as usize) {
        for (slot, stored) in block(&pack, start)?.into_iter().enumerate() {
            let row = start + slot as u64;
            match stored {
                Stored::Feature(d) => {
                    let first = ids
                        .get(&d.id)
                        .with_context(|| format!("missing {}", d.id))?;
                    if first == row {
                        keys += 1;
                    } else {
                        ensure!(
                            first < row
                                && !d.id.starts_with("wof:")
                                && !d.id.starts_with("poi:")
                                && resolve(&pack, first)?.1.id == d.id,
                            "bad reverse lookup for {}",
                            d.id
                        );
                    }
                    if let Some(tile) = d.tile {
                        ensure!(
                            tile.z == 14
                                && (device
                                    || (region["x"] == tile.x >> 6 && region["y"] == tile.y >> 6)),
                            "tile {tile} outside pack"
                        );
                        ensure!(d.id.starts_with("poi:"), "invalid tile pointer");
                        pointers += 1;
                    } else if let Some(id) = d.id.strip_prefix("wof:") {
                        ensure!(wof.record(id.parse()?).is_some(), "missing {}", d.id);
                    } else {
                        ensure!(!d.id.starts_with("poi:"), "missing tile for {}", d.id);
                    }
                    previous = Some(row);
                }
                Stored::AddressOf(parent) => {
                    ensure!(previous.take() == Some(parent), "broken link at {row}");
                    let a = pack.record_summary(row)?.address;
                    let b = pack.record_summary(parent)?.address;
                    ensure!(
                        a.housenumber == b.housenumber && a.street == b.street,
                        "mismatched address at {row}"
                    );
                    aliases += 1;
                }
            }
        }
    }
    ensure!(keys == ids.len(), "unexpected keys in ID index");
    for (term, rows) in categories(&pack)? {
        ensure!(
            rows.last().is_some_and(|&id| id < count) && rows.windows(2).all(|p| p[0] < p[1]),
            "invalid postings for {term}"
        );
    }
    println!(
        "{count} records, {keys} distinct IDs, {pointers} tile pointers, {aliases} linked addresses"
    );
    Ok(())
}
