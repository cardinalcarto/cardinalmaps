//! One writer shared between on-device indexing and server-generated regions.
use crate::{
    documents::{document, drop_duplicate_addresses, give_local_id, place},
    extract::{ExtractedFeature, TileKey},
    region::FeatureSink,
    wof::WofPlaces,
};
use airmail::{poi::ToIndexPoi as Doc, postcodes::Postcodes};
use anyhow::{Context, Result, ensure};
use og::{
    country::CountryCode,
    geo::Extent,
    pack,
    record::{PlaceLayer, Record, context::RecordContext},
};
use serde::Serialize;
use std::{collections::HashMap, path::Path};

use crate::{
    build::{BuildCounts, BuildError, SeenTiles, kind_slot},
    region::RegionExtractor,
};
use cardinal_regional::catalog::{self, Catalog};
mod records;

#[derive(Debug, Serialize)]
pub struct Counts {
    pub records: u64,
    pub places: usize,
    pub pointers: u64,
    pub address_links: u64,
    #[serde(skip)]
    pub counts: BuildCounts,
}

struct Builder {
    counts: BuildCounts,
    wof: WofPlaces,
    admins: HashMap<u64, (u64, PlaceLayer)>,
    postcodes: Postcodes,
    catalog: Catalog,
    batch: Vec<(Record, Option<RecordContext>)>,
    writer: Option<pack::InGeneration<pack::Writer>>,
    links: u64,
}

impl Builder {
    fn new(path: &Path, response: &[u8]) -> Result<Self> {
        let mut wof = WofPlaces::new();
        wof.add_response(response)?;
        let mut writer = pack::Writer::create_with(
            path,
            &pack::WriterOptions {
                text_index_memory_bytes: 64_000_000,
                sorter_bytes: 8_000_000,
                ..Default::default()
            },
        )?;
        let mut admins = HashMap::new();
        let mut names = HashMap::new();
        let mut codes = HashMap::new();
        let mut translated = HashMap::new();
        let mut extents = Vec::new();
        // Reserve every WOF row before emitting its hierarchy. A parent can
        // follow a child in WOF ID order. Ancestor-only data stays in the WOF
        // section, without producing extra search hits outside the cell.
        let places: Vec<_> = wof.documents().collect();
        for (i, doc) in places.iter().enumerate() {
            let a = doc.wof.as_ref().context("missing WOF place")?;
            let row = i as u64;
            admins.insert(a.id, (row, records::tier(&a.placetype)));
            let own = wof.record(a.id).context("missing WOF source")?;
            let languages = airmail::wof::country(std::iter::once(&a.id).chain(&own.ancestors))
                .and_then(|country| wof.record(country))
                .map(|c| c.languages.as_slice())
                .unwrap_or_default();
            let (_, context) = airmail::wof::containing(
                [(a.id, own.placetype.as_str(), own.names.as_slice())],
                languages,
            );
            let mut aliases = vec![a.default_name.clone()];
            for (_, name) in context {
                if name != a.default_name {
                    aliases.push(name);
                }
            }
            names.insert(row, aliases);
            translated.insert(row, a.names.clone().into_iter().collect());
            if a.placetype == "country"
                && let Some(code) = doc.country_code.as_deref().and_then(CountryCode::parse)
            {
                codes.insert(row, code);
            }
            if let Some(bounds) = own.boundary.as_ref().and_then(airmail::geometry::bbox) {
                extents.push((
                    row,
                    Extent::from_sides(bounds.map(|d| (d * 1e7).round() as i32)),
                ));
            }
        }
        writer.set_country_codes(codes);
        writer.set_language_names(translated);
        writer.set_context_names(names);
        writer.set_extents(extents);
        let mut out = Self {
            counts: BuildCounts::default(),
            wof,
            admins,
            postcodes: Postcodes::default(),
            catalog: Catalog::default(),
            batch: vec![],
            writer: Some(writer),
            links: 0,
        };
        for doc in places {
            out.add(doc, None)?;
        }
        Ok(out)
    }

    fn prepare(&mut self, mut f: ExtractedFeature) -> Option<Doc> {
        let mut ids = std::mem::take(&mut f.admins);
        self.counts.features += 1;
        let Some(mut doc) = document(f) else {
            self.counts.unindexed += 1;
            return None;
        };
        // The map pipeline writes WOF IDs under cardinal:admin:*. A missing
        // area can occur on an edge tile. Keep its ID and supplement from WOF.
        if ids.is_empty()
            || ids
                .iter()
                .any(|(_, id)| self.wof.record(*id as u64).is_none())
        {
            let start = std::time::Instant::now();
            ids.extend(self.wof.admins_at(doc.center));
            self.counts.placed_by_point += 1;
            self.counts.placing_micros += start.elapsed().as_micros() as u64;
            ids.sort();
            ids.dedup();
        }
        place(&mut doc, &ids, &mut self.wof);
        Some(doc)
    }

    fn add(&mut self, mut doc: Doc, observations: Option<usize>) -> Result<()> {
        self.counts.documents[kind_slot(doc.kind)] += 1;
        self.counts.local_ids += u64::from(give_local_id(&mut doc));
        self.postcodes.add(&doc);
        let mut ctx = RecordContext::default();
        for id in &doc.admin_ids {
            if let Some(&(row, layer)) = self.admins.get(id)
                && row != self.catalog.len()
            {
                ctx.admin_context.set(layer, row);
            }
        }
        let (record, address) = records::project(&doc, observations)?;
        self.catalog.add(&doc, address.is_some())?;
        self.counts.pointers += u64::from(doc.poi_id().is_some());
        self.batch.push((record, Some(ctx.clone())));
        if let Some(a) = address {
            self.links += 1;
            self.batch.push((Record::Address(a), Some(ctx)));
        }
        if self.batch.len() >= 2048 {
            self.flush()?;
        }
        Ok(())
    }

    fn flush(&mut self) -> Result<()> {
        if !self.batch.is_empty() {
            let writer = self
                .writer
                .take()
                .context("writer unavailable after commit error")?;
            let batch = writer.preparer().prepare(std::mem::take(&mut self.batch))?;
            self.writer = Some(writer.map(|w, _| w.commit(batch))?);
        }
        Ok(())
    }

    fn finish(mut self, response: &[u8], region: &[u8]) -> Result<Option<Counts>> {
        if self.catalog.is_empty() {
            return Ok(None);
        }
        let mut postcodes: Vec<_> = std::mem::take(&mut self.postcodes)
            .into_counted_pois()
            .collect();
        postcodes.sort_unstable_by(|(a, _), (b, _)| {
            a.tag("cardinal:postcode_id")
                .cmp(&b.tag("cardinal:postcode_id"))
        });
        for (doc, n) in postcodes {
            self.add(doc, Some(n))?;
        }
        self.flush()?;
        let writer = self.writer.context("no pack writer")?;
        let records = writer.record_count();
        ensure!(
            records == self.catalog.len(),
            "record catalogue out of sync"
        );
        let (mut sealed, _) = writer.seal()?;
        self.catalog.write(&mut sealed, response)?;
        sealed.add_section(catalog::REGION, catalog::VERSION, region)?;
        sealed.publish()?;
        Ok(Some(Counts {
            records,
            places: self.admins.len(),
            pointers: self.counts.pointers,
            counts: self.counts,
            address_links: self.links,
        }))
    }
}

// The extraction callbacks are infallible. Retain the first write error and
// discard the unpublished generation rather than publishing a partial index.
pub struct Sink(Result<Builder>);
impl Sink {
    pub fn new(path: &Path, response: &[u8]) -> Result<Self> {
        Ok(Self(Ok(Builder::new(path, response)?)))
    }
    pub fn finish(self, response: &[u8], region: &[u8]) -> Result<Option<Counts>> {
        self.0?.finish(response, region)
    }
    fn add(&mut self, doc: Doc) {
        if let Ok(builder) = &mut self.0
            && let Err(e) = builder.add(doc, None)
        {
            self.0 = Err(e);
        }
    }
}
impl FeatureSink for Sink {
    fn feature(&mut self, f: ExtractedFeature) {
        if let Ok(builder) = &mut self.0
            && let Some(doc) = builder.prepare(f)
        {
            self.add(doc);
        }
    }
    fn tile_points(&mut self, _: TileKey, features: Vec<ExtractedFeature>) {
        if let Ok(builder) = &mut self.0 {
            let mut docs = features
                .into_iter()
                .filter_map(|f| builder.prepare(f))
                .collect();
            builder.counts.duplicate_addresses += drop_duplicate_addresses(&mut docs) as u64;
            for doc in docs {
                self.add(doc);
            }
        }
    }
}

/// A tile stream for one device generation. The caller installs the directory
/// only after the writer and the place table have both committed.
pub struct DeviceBuild {
    path: std::path::PathBuf,
    response: Vec<u8>,
    seen: SeenTiles,
    extractor: RegionExtractor,
    sink: Sink,
}

impl DeviceBuild {
    pub fn new(dir: &Path, response: Vec<u8>) -> Result<Self, BuildError> {
        crate::allocator::tune();
        let path = dir.join("device");
        let sink = Sink::new(&path, &response).map_err(BuildError::Index)?;
        Ok(Self {
            path,
            response,
            seen: SeenTiles::default(),
            extractor: RegionExtractor::new(),
            sink,
        })
    }

    pub fn wof_counts(&self) -> (usize, usize) {
        self.sink
            .0
            .as_ref()
            .map(|b| b.wof.len())
            .unwrap_or_default()
    }

    pub fn counts(&self) -> Result<&BuildCounts, BuildError> {
        self.sink
            .0
            .as_ref()
            .map(|b| &b.counts)
            .map_err(|e| BuildError::Index(anyhow::anyhow!("{e:#}")))
    }

    pub fn add_tile(&mut self, tile: TileKey, data: &[u8]) -> Result<(), BuildError> {
        let b = self
            .sink
            .0
            .as_mut()
            .map_err(|e| BuildError::Index(anyhow::anyhow!("{e:#}")))?;
        if !self.seen.insert(tile) {
            b.counts.repeated_tiles += 1;
            return Ok(());
        }
        b.counts.tiles += 1;
        b.counts.bytes += data.len() as u64;
        self.extractor.add_tile(tile, data, &mut self.sink)?;
        self.counts()?;
        Ok(())
    }

    pub fn finish(mut self) -> Result<BuildCounts, BuildError> {
        self.extractor.finish(&mut self.sink);
        drop(self.seen);
        let result = (|| -> Result<BuildCounts> {
            let counts = self
                .sink
                .finish(&self.response, br#"{"device":true}"#)?
                .context("no searchable records")?;
            let path = pack::resolve_pack_path(&self.path)?;
            pack::places::load(&pack::Reader::open(path)?)?;
            // Check that the on-disk index can be opened before the app switches.
            cardinal_regional::Region::device(&self.path)?;
            Ok(counts.counts)
        })();
        result.map_err(BuildError::Index)
    }
}
