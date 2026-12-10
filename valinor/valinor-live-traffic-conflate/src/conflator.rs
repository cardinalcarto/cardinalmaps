//! One cycle of conflation: from the documents as last fetched to the traffic extract.
//!
//! Every cycle works out, from scratch, the record every governed edge should have now,
//! writes those, and sets back to unknown every edge that was written before and
//! isn't any more. Nothing is left at its last value by default:
//!
//! - A reading older than [`crate::settings::Staleness::reading_max_age_s`] writes unknown.
//! - A document fetched longer ago than its expiry isn't used at all
//!   (its speeds or closures all go back to unknown).
//!   A document of events expires after
//!   [`crate::settings::Staleness::closure_document_max_age_s`] (half an hour), so that
//!   closures hold through a stalled feed; an event's own start and end times apply at every
//!   cycle. A document of readings expires after
//!   [`crate::settings::Staleness::document_max_age_s`]. Either expires after twice the
//!   document's own refresh interval instead if that is longer, so that a feed refreshed less
//!   often doesn't expire between its refreshes.
//!   A document that can no longer be fetched keeps its last values only until then.
//! - The header of every tile the cycle writes is stamped with the cycle's time,
//!   so that a router can tell that the conflator is alive: each tile holding a record
//!   written in the cycle (a speed or a closure, on an edge or a shortcut), and each tile
//!   with a record set back to unknown in it (so a tile that has just lost its last record
//!   is stamped once more, then left alone). A tile it never writes keeps its stamp
//!   (0 in a new extract): stamping it would tell a reader nothing, since it holds nothing,
//!   and on a planet would dirty some 210,000 pages (0.8 GB of writes) every cycle.
//!   So a cycle with nothing to write stamps nothing, and a router with a maximum age
//!   takes the extract as stale once that passes.
//! - On start, the whole extract is reset to unknown before the first write,
//!   so nothing survives from an earlier run with another match.
//!
//! A tile that can't be read (it is corrupt, or its storage failed; a tile missing from the
//! set is a dead end, not an error) costs only what needs it.
//! A readings feed whose static match fails is unused, and its report says why, until its
//! stations change: the same tiles would fail the same way. A closure that needs such a tile
//! is skipped ([`crate::closure::SkipReason::TilesUnreadable`]). Only an extract that can't
//! be written fails a cycle.
//!
//! Closures win over speeds. Where two feeds govern one edge, the first in the manifest wins.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;
use valhalla_graphtile::GraphId;
use valhalla_graphtile::tile_provider::{
    GraphTileProvider, GraphTileProviderError, TrafficTileProvider,
};
use valhalla_graphtile::traffic_tile::TrafficSpeed;
use valinor_live_traffic::{Document, FeedKind};

use crate::closure::{ClosureRecord, closure_key, is_active_closure, match_closures};
use crate::closure_lines::KnownLines;
use crate::extract::{ExtractError, TrafficExtract};
use crate::knowledge::{RoadKnowledge, knowledge_for};
use crate::progress::{Progress, elapsed};
use crate::settings::Settings;
use crate::source::Feed;
use crate::speeds::{RecordKind, ValueCounts, edge_record, shortcut_speed, station_values};
use crate::static_match::{
    StaticMatch, StaticMatchError, build_static_match, lines_for, match_key, read_cache,
    write_cache,
};

/// Why a feed wrote nothing in a cycle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Unused {
    /// Nothing is known about the provider's roads ([`RoadKnowledge`]).
    UnknownProvider,
    /// No document has been fetched since the conflator started;
    /// `failing` if the last request for it failed.
    Missing { failing: bool },
    /// The document was fetched `age_s` seconds ago, longer than its expiry allows.
    Expired { age_s: i64, expiry_s: i64 },
    /// The feed's static match failed, because a tile couldn't be read (see the module
    /// documentation).
    /// It is tried again when the feed's stations change.
    MatchFailed { error: String },
}

impl Unused {
    /// The reason, for a log line ("expired: fetched 412 s ago, expiry 300 s").
    pub fn describe(&self) -> String {
        match self {
            Self::UnknownProvider => "nothing is known about this provider's roads".to_owned(),
            Self::Missing { failing: true } => {
                "no document fetched yet, and the last request failed".to_owned()
            }
            Self::Missing { failing: false } => "no document fetched yet".to_owned(),
            Self::Expired { age_s, expiry_s } => {
                format!("expired: fetched {age_s} s ago, expiry {expiry_s} s")
            }
            Self::MatchFailed { error } => format!("its static match failed to {error}"),
        }
    }
}

/// What a readings feed did in a cycle.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ReadingsReport {
    pub feed: String,
    /// Whether the document was fresh enough to use.
    pub used: bool,
    /// Why it wasn't used, if it wasn't.
    pub unused: Option<Unused>,
    pub values: ValueCounts,
    /// Edges written, by how their record came out (`Unknown` is never written).
    pub edges: BTreeMap<RecordKind, usize>,
    /// Meters of edges with a speed, and of those, meters filled because neighbors agree.
    pub known_m: u64,
    pub agreed_m: u64,
    /// Edges whose record took its midpoint's value (more than three stretches).
    pub simplified: usize,
    /// Seconds spent making the static match this cycle, if it was made.
    pub static_match_s: Option<f64>,
    pub static_match_from_cache: bool,
}

/// What an events feed did in a cycle.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct EventsReport {
    pub feed: String,
    pub used: bool,
    /// Why it wasn't used, if it wasn't.
    pub unused: Option<Unused>,
    /// The closures in force, matched or skipped: one per closure, so an event that closes
    /// its road and a ramp, or several ramps, has several.
    pub closures: Vec<ClosureRecord>,
}

/// What a cycle did.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CycleReport {
    pub now: i64,
    pub readings: Vec<ReadingsReport>,
    pub events: Vec<EventsReport>,
    /// Edges holding a speed or a closure after the cycle.
    pub edges_written: usize,
    pub edges_closed: usize,
    /// The governed edges holding a speed after the cycle (not closed, and not shortcuts),
    /// by how their record came out.
    /// This is what the conflator meant, which a reader can't always tell from the record:
    /// a measured speed can be stored as just what a level means on the edge.
    pub speeds_by_kind: BTreeMap<RecordKind, usize>,
    /// Shortcut edges given a speed made from the edges they stand for (among the written),
    /// and shortcuts closed because an edge they stand for is.
    pub shortcuts_with_speed: usize,
    pub shortcuts_closed: usize,
    /// Edges set back to unknown.
    pub edges_cleared: usize,
    /// Tiles stamped with the cycle's time: those written in the cycle.
    pub tiles_stamped: usize,
    pub seconds: f64,
}

/// Conflation of a source's documents onto one tile set and extract.
pub struct Conflator<'p, P> {
    provider: &'p P,
    settings: Settings,
    tiles_fingerprint: String,
    cache_dir: Option<PathBuf>,
    threads: usize,
    extract: TrafficExtract,
    /// The static match of each readings feed, by `<provider>/<feed>`.
    matches: HashMap<String, StaticMatch>,
    /// The readings feeds whose static match failed, by `<provider>/<feed>`:
    /// the match's key, and the error.
    failed_matches: HashMap<String, (String, String)>,
    /// The carriageway lines of each readings feed with a static match, by `<provider>/<feed>`,
    /// for placing the same provider's closures by ([`crate::closure_lines`]).
    lines: HashMap<String, KnownLines>,
    /// The matched closures of each events feed: each event's (its road's and its ramps'),
    /// by [`closure_key`] and the keys of the static matches whose lines placed them.
    closures: HashMap<String, HashMap<String, Vec<ClosureRecord>>>,
    /// The record of every edge that holds something other than unknown,
    /// as last written.
    written: HashMap<u64, TrafficSpeed>,
    /// The stamp of every tile stamped since the reset, by the tile's base ID
    /// (every other tile's is zero).
    stamps: HashMap<GraphId, u64>,
    /// What is known about a provider's roads, by the provider's name.
    knowledge: fn(&str) -> Option<&'static dyn RoadKnowledge>,
}

impl<'p, P: GraphTileProvider + Sync> Conflator<'p, P> {
    /// A conflator writing `extract`, which is reset to unknown here.
    ///
    /// `cache_dir` is where static matches are kept between runs, if anywhere.
    ///
    /// # Errors
    ///
    /// Fails if the extract can't be reset.
    pub fn new(
        provider: &'p P,
        extract: TrafficExtract,
        tiles_fingerprint: String,
        settings: Settings,
        cache_dir: Option<PathBuf>,
        threads: usize,
    ) -> Result<Self, ExtractError> {
        extract.reset()?;
        Ok(Self {
            provider,
            settings,
            tiles_fingerprint,
            cache_dir,
            threads,
            extract,
            matches: HashMap::new(),
            failed_matches: HashMap::new(),
            lines: HashMap::new(),
            closures: HashMap::new(),
            written: HashMap::new(),
            stamps: HashMap::new(),
            knowledge: knowledge_for,
        })
    }

    /// The conflator, with another source of knowledge about providers' roads
    /// than [`knowledge_for`].
    #[must_use]
    pub fn with_knowledge(self, knowledge: fn(&str) -> Option<&'static dyn RoadKnowledge>) -> Self {
        Self { knowledge, ..self }
    }

    /// The extract being written.
    pub fn extract(&self) -> &TrafficExtract {
        &self.extract
    }

    /// The static match of a readings feed (`<provider>/<feed>`), once a cycle has made it.
    pub fn static_match(&self, feed: &str) -> Option<&StaticMatch> {
        self.matches.get(feed)
    }

    /// How old a feed's document may be and still be used, in seconds.
    fn expiry_s(&self, feed: &Feed) -> i64 {
        self.settings
            .staleness
            .document_expiry_s(feed.entry.kind, feed.entry.interval_s)
    }

    /// The feed's document, if it has one that is fresh enough at `now`.
    fn usable<'f>(&self, feed: &'f Feed, now: i64) -> Option<&'f Document> {
        feed.document
            .as_ref()
            .filter(|document| now.saturating_sub(document.fetched_at) <= self.expiry_s(feed))
    }

    /// Why the feed's document isn't usable at `now`, if it isn't.
    fn unused(&self, feed: &Feed, now: i64) -> Option<Unused> {
        if (self.knowledge)(&feed.entry.provider).is_none() {
            return Some(Unused::UnknownProvider);
        }
        let Some(document) = &feed.document else {
            return Some(Unused::Missing {
                failing: feed.failing,
            });
        };
        let age_s = now.saturating_sub(document.fetched_at);
        let expiry_s = self.expiry_s(feed);
        (age_s > expiry_s).then_some(Unused::Expired { age_s, expiry_s })
    }

    /// Makes sure the static match of a readings document is the one for its stations,
    /// from the cache or by matching. Returns the seconds it took and whether it was cached,
    /// if anything was done.
    ///
    /// A match that fails is remembered with its key, and isn't tried again until the key
    /// changes. Either way, the feed's earlier match, made for other stations, is dropped.
    ///
    /// # Errors
    ///
    /// Why the match for the document's stations failed, now or when it was tried.
    fn ensure_static_match(
        &mut self,
        name: &str,
        document: &Document,
    ) -> Result<Option<(f64, bool)>, String> {
        let Some(knowledge) = (self.knowledge)(&document.provider) else {
            return Ok(None);
        };
        let key = match_key(
            &document.provider,
            &document.readings,
            &self.tiles_fingerprint,
            &self.settings.matching,
        );
        if self.matches.get(name).is_some_and(|known| known.key == key) {
            return Ok(None);
        }
        if let Some((_, error)) = self
            .failed_matches
            .get(name)
            .filter(|(failed_key, _)| *failed_key == key)
        {
            return Err(error.clone());
        }
        self.matches.remove(name);
        self.lines.remove(name);
        match self.make_static_match(name, key.clone(), document, knowledge) {
            Ok((matched, lines, from_cache, seconds)) => {
                self.failed_matches.remove(name);
                self.lines.insert(name.to_owned(), lines);
                self.matches.insert(name.to_owned(), matched);
                Ok(Some((seconds, from_cache)))
            }
            Err(error) => {
                let error = error.to_string();
                tracing::warn!(
                    "static match of {name} failed: the feed is unused until its stations \
                     change: failed to {error}"
                );
                self.failed_matches
                    .insert(name.to_owned(), (key, error.clone()));
                Err(error)
            }
        }
    }

    /// Makes the static match of a readings document under `key`, from the cache or by
    /// matching: the match, its lines, whether it was cached, and the seconds it took.
    fn make_static_match(
        &self,
        name: &str,
        key: String,
        document: &Document,
        knowledge: &dyn RoadKnowledge,
    ) -> Result<(StaticMatch, KnownLines, bool, f64), StaticMatchError> {
        let started = Instant::now();
        let cached = self.cache_dir.as_deref().and_then(|directory| {
            let cached = read_cache(directory, &key);
            tracing::info!(
                "static match of {name}: {} in the cache in {} (key {})",
                if cached.is_some() {
                    "found"
                } else {
                    "not found"
                },
                elapsed(started.elapsed()),
                key.get(..12).unwrap_or(&key)
            );
            cached
        });
        let from_cache = cached.is_some();
        let (matched, lines) = if let Some(matched) = cached {
            // The lines aren't cached: they are built again, a fraction of the whole match.
            let lines = lines_for(
                self.provider,
                &document.readings,
                knowledge,
                &self.settings.matching,
                self.threads,
            )?;
            (matched, lines)
        } else {
            let (matched, detail) = build_static_match(
                name,
                self.provider,
                key,
                &document.readings,
                knowledge,
                &self.settings.matching,
                self.threads,
            )?;
            if let Some(directory) = self.cache_dir.as_deref() {
                // A cache that can't be written costs a rematch next start, no more.
                let writing = Instant::now();
                match write_cache(directory, &matched) {
                    Ok(()) => tracing::info!(
                        "static match of {name}: cached in {}",
                        elapsed(writing.elapsed())
                    ),
                    Err(error) => tracing::warn!("failed to {error}"),
                }
            }
            (matched, detail.lines)
        };
        let lines = KnownLines::new(&lines, &matched);
        Ok((matched, lines, from_cache, started.elapsed().as_secs_f64()))
    }

    /// Runs one cycle at `now` (Unix seconds) over the feeds as last fetched.
    ///
    /// # Errors
    ///
    /// Fails only if the extract can't be written, which leaves it partly written.
    /// A tile that can't be read leaves out what needs it instead (see the module
    /// documentation).
    #[expect(clippy::too_many_lines, reason = "one cycle, read top to bottom")]
    pub fn cycle(&mut self, feeds: &[Feed], now: i64) -> Result<CycleReport, ExtractError> {
        let started = Instant::now();
        let mut report = CycleReport {
            now,
            ..CycleReport::default()
        };
        let mut desired: HashMap<u64, TrafficSpeed> = HashMap::new();
        let mut kinds: HashMap<u64, RecordKind> = HashMap::new();
        // Milliseconds to cross each edge that has a live speed, for the shortcuts over them.
        let mut live_ms: HashMap<u64, u64> = HashMap::new();

        for feed in feeds {
            if feed.entry.kind != FeedKind::Readings {
                continue;
            }
            let name = format!("{}/{}", feed.entry.provider, feed.entry.feed);
            let mut feed_report = ReadingsReport {
                feed: name.clone(),
                unused: self.unused(feed, now),
                ..ReadingsReport::default()
            };
            if (self.knowledge)(&feed.entry.provider).is_none() {
                tracing::warn!("skipping {name}: nothing is known about this provider's roads");
            } else if let Some(document) = self.usable(feed, now) {
                match self.ensure_static_match(&name, document) {
                    Ok(Some((seconds, from_cache))) => {
                        feed_report.static_match_s = Some(seconds);
                        feed_report.static_match_from_cache = from_cache;
                    }
                    Ok(None) => {}
                    Err(error) => feed_report.unused = Some(Unused::MatchFailed { error }),
                }
                if let Some(matched) = self.matches.get(&name) {
                    feed_report.used = true;
                    let (values, counts) = station_values(matched, document, now, &self.settings);
                    feed_report.values = counts;
                    for plan in &matched.edges {
                        let record = edge_record(plan, &values, &self.settings);
                        if record.kind == RecordKind::Unknown || desired.contains_key(&plan.edge) {
                            continue;
                        }
                        desired.insert(plan.edge, record.speed);
                        kinds.insert(plan.edge, record.kind);
                        live_ms.insert(plan.edge, record.travel_ms);
                        *feed_report.edges.entry(record.kind).or_default() += 1;
                        feed_report.known_m += u64::from(record.known_m);
                        feed_report.agreed_m += u64::from(record.agreed_m);
                        feed_report.simplified += usize::from(record.simplified);
                    }
                }
            }
            report.readings.push(feed_report);
        }

        for feed in feeds {
            if feed.entry.kind != FeedKind::Events {
                continue;
            }
            let name = format!("{}/{}", feed.entry.provider, feed.entry.feed);
            let mut feed_report = EventsReport {
                feed: name.clone(),
                unused: self.unused(feed, now),
                ..EventsReport::default()
            };
            let known = self.closures.remove(&name).unwrap_or_default();
            let mut kept = HashMap::new();
            // The lines of the provider's readings feeds, in name order, and what they were
            // built from: a closure is matched again when they change.
            let prefix = format!("{}/", feed.entry.provider);
            let mut feed_lines: Vec<(&String, &KnownLines)> = self
                .lines
                .iter()
                .filter(|(readings, _)| readings.starts_with(&prefix))
                .collect();
            feed_lines.sort_unstable_by_key(|&(readings, _)| readings);
            let lines_key: String = feed_lines
                .iter()
                .filter_map(|(readings, _)| self.matches.get(*readings))
                .map(|matched| matched.key.as_str())
                .collect::<Vec<_>>()
                .join(",");
            let feed_lines: Vec<&KnownLines> =
                feed_lines.into_iter().map(|(_, lines)| lines).collect();
            if let (Some(document), Some(knowledge)) = (
                self.usable(feed, now),
                (self.knowledge)(&feed.entry.provider),
            ) {
                feed_report.used = true;
                for event in &document.events {
                    if !is_active_closure(event, now) {
                        continue;
                    }
                    // Matched once, and again only if the event's place or the lines change.
                    let key = format!("{}|{lines_key}", closure_key(event));
                    let records = match known.get(&key) {
                        Some(records) => records.clone(),
                        None => match_closures(
                            self.provider,
                            event,
                            knowledge,
                            &feed_lines,
                            &self.settings.matching,
                        ),
                    };
                    for edge in records.iter().flat_map(ClosureRecord::edges) {
                        desired.insert(edge, TrafficSpeed::closed());
                        kinds.remove(&edge);
                        live_ms.remove(&edge);
                    }
                    feed_report.closures.extend(records.iter().cloned());
                    kept.insert(key, records);
                }
            }
            self.closures.insert(name, kept);
            report.events.push(feed_report);
        }

        // A router reads a shortcut's speed and closure from the shortcut's own record only.
        for plan in report
            .readings
            .iter()
            .filter(|feed| feed.used)
            .filter_map(|feed| self.matches.get(&feed.feed))
            .flat_map(|matched| &matched.shortcuts)
        {
            if desired.contains_key(&plan.shortcut) {
                // Closed by a closure, or done for an earlier feed.
                continue;
            }
            let closed = plan.base.iter().any(|base| {
                desired
                    .get(&base.edge)
                    .is_some_and(TrafficSpeed::is_completely_closed)
            });
            if closed {
                desired.insert(plan.shortcut, TrafficSpeed::closed());
                report.shortcuts_closed += 1;
            } else if let Some((speed, congestion)) =
                shortcut_speed(plan, |edge| live_ms.get(&edge).copied())
            {
                desired.insert(
                    plan.shortcut,
                    TrafficSpeed::single_speed(speed, Some(congestion)),
                );
                report.shortcuts_with_speed += 1;
            }
        }

        // The tiles written in this cycle, to stamp.
        let mut touched: HashSet<GraphId> = HashSet::new();
        // Back to unknown first, so that an error partway leaves fewer stale records.
        // What is in the extract is tracked record by record as it is written or cleared,
        // so that a failure partway never loses track of a record that must later be cleared,
        // and so that `verify` knows exactly what every edge should hold.
        let stale: Vec<u64> = self
            .written
            .keys()
            .copied()
            .filter(|edge| !desired.contains_key(edge))
            .collect();
        for edge in stale {
            if let Ok(id) = GraphId::try_from_id(edge) {
                self.extract.write(id, TrafficSpeed::default())?;
                touched.insert(id.tile_base_id());
                report.edges_cleared += 1;
            }
            self.written.remove(&edge);
        }
        for (&edge, &speed) in &desired {
            let Ok(id) = GraphId::try_from_id(edge) else {
                continue;
            };
            self.extract.write(id, speed)?;
            touched.insert(id.tile_base_id());
            self.written.insert(edge, speed);
            report.edges_closed += usize::from(speed.is_completely_closed());
        }
        for kind in kinds.into_values() {
            *report.speeds_by_kind.entry(kind).or_default() += 1;
        }
        report.edges_written = self.written.len();
        let stamp = u64::try_from(now).unwrap_or(0);
        for &tile in &touched {
            self.extract.stamp([tile], stamp)?;
            self.stamps.insert(tile, stamp);
        }
        report.tiles_stamped = touched.len();
        self.extract.flush()?;
        report.seconds = started.elapsed().as_secs_f64();
        Ok(report)
    }

    /// Reads the whole extract back with a plain reader, mapped as a router maps it,
    /// and compares every record and every tile's stamp with what this conflator has
    /// written since its reset: each edge's last record (unknown if none, or cleared),
    /// and each tile's last stamp (zero if none).
    ///
    /// This is cumulative, as a router sees the extract: a record written in an earlier
    /// cycle and not cleared since must still be there, and nothing else may be.
    ///
    /// # Performance
    ///
    /// It reads every record (1.16 billion for a planet), and logs its progress
    /// ([`crate::progress`]).
    ///
    /// # Errors
    ///
    /// Fails if the extract can't be opened or read.
    pub fn verify(&self) -> Result<Verification, ExtractError> {
        let path = self.extract.path();
        let reader =
            TrafficTileProvider::new_readonly(path).map_err(|source| ExtractError::Open {
                path: path.to_owned(),
                source,
            })?;
        let tiles = self.extract.tiles();
        let mut verification = Verification {
            tiles: tiles.len(),
            ..Verification::default()
        };
        let mut progress = Progress::start("verifying the extract", tiles.len() as u64, "tiles");
        for (done, tile) in (0u64..).zip(tiles) {
            progress.update(done);
            let base = tile.id.tile_base_id();
            // SAFETY: This conflator is the extract's only writer (it holds the lock file),
            // and `&self` means no cycle is writing; records and stamps are stored whole,
            // and the extract is never truncated.
            let found = unsafe { reader.last_update(base) }?;
            let meant = self.stamps.get(&base).copied().unwrap_or(0);
            if found != meant {
                verification.note(Difference::Stamp {
                    tile: base,
                    meant,
                    found,
                });
            }
            for index in 0..u64::from(tile.directed_edge_count) {
                let edge = tile
                    .id
                    .with_feature_index(index)
                    .map_err(GraphTileProviderError::from)?;
                // SAFETY: As above.
                let found = unsafe { reader.get_speeds_for_edge(edge) }?;
                let meant = self.written.get(&edge.value()).copied().unwrap_or_default();
                verification.records += 1;
                if found != TrafficSpeed::default() {
                    verification.held += 1;
                    verification.closed += usize::from(found.is_completely_closed());
                }
                if found != meant {
                    verification.note(Difference::Record { edge, meant, found });
                }
            }
        }
        progress.finish("");
        Ok(verification)
    }
}

/// How many differences a [`Verification`] keeps, to show.
const EXAMPLES: usize = 20;

/// One way the extract differs from what the conflator has written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Difference {
    /// An edge's record isn't the one last written to it
    /// (unknown, for an edge not written since the reset, or cleared since).
    Record {
        edge: GraphId,
        meant: TrafficSpeed,
        found: TrafficSpeed,
    },
    /// A tile's stamp isn't the time of the last cycle that wrote to it
    /// (zero, if none has since the reset).
    Stamp {
        tile: GraphId,
        meant: u64,
        found: u64,
    },
}

impl core::fmt::Display for Difference {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::Record { edge, meant, found } => write!(
                f,
                "edge {} holds {:#018x}, not {:#018x}",
                edge.value(),
                u64::from(found.into_bits()),
                u64::from(meant.into_bits())
            ),
            Self::Stamp { tile, meant, found } => {
                write!(f, "tile {tile} is stamped {found}, not {meant}")
            }
        }
    }
}

/// What a plain reader finds in a whole extract, against what the conflator has written.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Verification {
    /// The tiles and records read: all of the extract's.
    pub tiles: usize,
    pub records: u64,
    /// Records that aren't unknown, and of those, the closed.
    pub held: usize,
    pub closed: usize,
    /// Records and stamps that differ from what was written.
    pub wrong_records: usize,
    pub wrong_stamps: usize,
    /// The first differences (up to 20), in the order of the extract's tiles.
    pub examples: Vec<Difference>,
}

impl Verification {
    /// Whether the extract holds exactly what was written: every record and every stamp.
    pub fn holds(&self) -> bool {
        self.wrong_records == 0 && self.wrong_stamps == 0
    }

    fn note(&mut self, difference: Difference) {
        match difference {
            Difference::Record { .. } => self.wrong_records += 1,
            Difference::Stamp { .. } => self.wrong_stamps += 1,
        }
        if self.examples.len() < EXAMPLES {
            self.examples.push(difference);
        }
    }
}
