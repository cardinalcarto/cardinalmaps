//! Reads the parts of a feed the survey needs into compact tables.
//!
//! Only bus trips ([`is_road_bus`]) are kept. Files are streamed row by row; the one table
//! held whole is the bus stop times, as 28-byte rows, since a trip's stops can be anywhere in
//! `stop_times.txt`. Identifiers are interned to indices in the order the feed lists them,
//! so the same feed always gives the same indices.
//!
//! The feed is untrusted. A row the survey can't use is skipped and counted in [`ReadCounts`],
//! and only a missing required file or column, or a broken archive, fails the feed.
//!
//! Stage 2 also needs the bus shapes' points and the feed's own identifiers for shapes and stops;
//! [`read_feed_with_shapes`] reads the same tables and keeps those too ([`ShapeTable`]).

use std::collections::{BTreeSet, HashMap};

use csv::ByteRecord;
use serde::{Deserialize, Serialize};
use valinor_gtfs::GtfsSource;

use crate::calendar::{Service, Weekly};
use crate::constants::{MAX_BUS_STOP_TIMES, MAX_FREQUENCY_TRIPS_PER_ROW, is_road_bus};
use crate::distance::LatLon;
use crate::error::{FeedError, GtfsFile};
use crate::table::Table;
use crate::time::{Day, parse_date, parse_time};

/// A time a stop time doesn't have.
pub const NO_TIME: i32 = i32::MIN;

/// How a stop time's `timepoint` column reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[repr(u8)]
pub enum Marking {
    /// `0`: the time is approximate.
    Approximate,
    /// `1`: the time is exact.
    Exact,
    /// Empty, or the column is absent. GTFS reads this as exact when the stop has a time.
    Unmarked,
    /// Anything else.
    Invalid,
}

/// A bus stop time, compactly.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StopTime {
    pub trip: u32,
    pub sequence: u32,
    pub stop: u32,
    /// Seconds from noon minus 12 hours on the service day, or [`NO_TIME`].
    pub arrival: i32,
    pub departure: i32,
    /// `shape_dist_traveled` in the feed's unit, or NaN.
    pub dist: f32,
    pub marking: Marking,
}

impl StopTime {
    /// Whether the stop has a time.
    #[inline]
    pub fn is_timed(&self) -> bool {
        self.arrival != NO_TIME || self.departure != NO_TIME
    }

    /// The time a bus leaves the stop: its departure, else its arrival.
    #[inline]
    pub fn leaves(&self) -> Option<i32> {
        [self.departure, self.arrival]
            .into_iter()
            .find(|&t| t != NO_TIME)
    }

    /// The time a bus reaches the stop: its arrival, else its departure.
    #[inline]
    pub fn reaches(&self) -> Option<i32> {
        [self.arrival, self.departure]
            .into_iter()
            .find(|&t| t != NO_TIME)
    }

    /// Whether the stop has a time and all its times are whole minutes.
    #[inline]
    pub fn is_whole_minute(&self) -> bool {
        self.is_on_step(60)
    }

    /// Whether the stop has a time and all its times are whole multiples of `step` seconds.
    #[inline]
    pub fn is_on_step(&self, step: i32) -> bool {
        self.is_timed()
            && [self.arrival, self.departure]
                .into_iter()
                .filter(|&t| t != NO_TIME)
                .all(|t| t % step == 0)
    }

    /// `shape_dist_traveled`, if the stop has one.
    #[inline]
    pub fn dist(&self) -> Option<f64> {
        (!self.dist.is_nan()).then_some(f64::from(self.dist))
    }

    /// A total order on every field, so sorting gives the same order whatever the algorithm.
    fn sort_key(&self) -> (u32, u32, u32, i32, i32, u32, Marking) {
        (
            self.trip,
            self.sequence,
            self.stop,
            self.arrival,
            self.departure,
            self.dist.to_bits(),
            self.marking,
        )
    }
}

/// Whether a trip's shape exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ShapeRef {
    /// The trip names no shape.
    None,
    /// The trip names a shape (an index into [`FeedData::shapes`]).
    Named(u32),
}

/// One `frequencies.txt` row: trips leaving every `headway` seconds from `start` until
/// before `end`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Frequency {
    pub start: i32,
    pub end: i32,
    pub headway: i32,
}

impl Frequency {
    /// The start times of the trips the row stands for, cut at
    /// [`MAX_FREQUENCY_TRIPS_PER_ROW`].
    pub fn starts(self) -> impl Iterator<Item = i32> {
        let count = if self.headway > 0 && self.end > self.start {
            let span = i64::from(self.end) - i64::from(self.start);
            let count = (span + i64::from(self.headway) - 1) / i64::from(self.headway);
            u32::try_from(count)
                .unwrap_or(u32::MAX)
                .min(MAX_FREQUENCY_TRIPS_PER_ROW)
        } else {
            0
        };
        (0..count).map(move |n| {
            let offset = i64::from(n) * i64::from(self.headway);
            i32::try_from(i64::from(self.start) + offset).unwrap_or(i32::MAX)
        })
    }

    /// Whether the row stands for more trips than [`MAX_FREQUENCY_TRIPS_PER_ROW`].
    pub fn is_cut(self) -> bool {
        self.headway > 0
            && (i64::from(self.end) - i64::from(self.start))
                > i64::from(self.headway) * i64::from(MAX_FREQUENCY_TRIPS_PER_ROW)
    }
}

/// A bus trip.
#[derive(Clone, Debug)]
pub struct BusTrip {
    /// The route's agency: an index into [`FeedData::agencies`].
    pub agency: u32,
    /// An index into [`FeedData::services`]. A service no calendar names never runs.
    pub service: u32,
    pub shape: ShapeRef,
    /// `frequencies.txt` rows for the trip; empty for a trip that runs at its own times.
    pub frequencies: Vec<Frequency>,
}

/// A bus shape: whether `shapes.txt` has it, and how many of its points carry a distance.
#[derive(Clone, Copy, Debug, Default)]
pub struct ShapeInfo {
    pub points: u64,
    pub points_with_dist: u64,
}

/// A bus shape's points, in `shape_pt_sequence` order.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ShapeGeometry {
    /// (longitude, latitude), as `geo` and the shape matcher take them.
    pub points: Vec<(f64, f64)>,
    /// Each point's `shape_dist_traveled` in the feed's unit, or NaN; parallel to `points`.
    pub dists: Vec<f32>,
}

/// What [`read_feed_with_shapes`] keeps besides [`FeedData`].
#[derive(Clone, Debug, Default)]
pub struct ShapeTable {
    /// Each bus shape's points, by shape index ([`ShapeRef::Named`]); `None` for a shape that
    /// `shapes.txt` lacks or gives no usable point.
    pub shapes: Vec<Option<ShapeGeometry>>,
    /// The feed's `shape_id` of each shape index.
    pub shape_ids: Vec<String>,
    /// The feed's `stop_id` of each stop index.
    pub stop_ids: Vec<String>,
    /// `shapes.txt` rows of bus shapes left out: no position, or a sequence that isn't a number.
    pub bad_points: u64,
    /// Rows repeating a shape's `shape_pt_sequence`; the first in file order is kept.
    pub duplicate_points: u64,
}

/// Rows the survey could not use, by kind.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct ReadCounts {
    /// Fields that were not UTF-8, read as empty.
    pub non_utf8_fields: u64,
    /// `trips.txt` rows repeating a `trip_id`; the first is kept.
    pub duplicate_trips: u64,
    /// `frequencies.txt` rows with a time or headway that isn't one.
    pub bad_frequencies: u64,
    /// `frequencies.txt` rows standing for more trips than the survey expands.
    pub cut_frequencies: u64,
    /// Calendar rows with a date or flag that isn't one.
    pub bad_calendar_rows: u64,
    /// Bus stop times with a `stop_sequence` that isn't a number.
    pub bad_stop_sequences: u64,
    /// Bus stop times repeating a trip's `stop_sequence`; one is kept.
    pub duplicate_stop_sequences: u64,
    /// Bus stop times with a time that isn't one (read as blank).
    pub bad_times: u64,
    /// Bus stop times naming a stop that `stops.txt` doesn't list or gives no position.
    pub unplaced_stop_times: u64,
}

/// What `stop_times.txt` says about how the feed marks timepoints.
#[derive(Clone, Copy, Debug, Default)]
pub struct MarkingCounts {
    pub has_timepoint_column: bool,
    pub approximate: u64,
    pub exact: u64,
    pub unmarked: u64,
    pub invalid: u64,
    /// Bus stop times with neither an arrival nor a departure.
    pub untimed: u64,
    /// Bus stop times with a time, and those whose times are all whole minutes, whole half
    /// minutes, and whole multiples of five seconds.
    pub timed: u64,
    pub whole_minute: u64,
    pub half_minute: u64,
    pub five_seconds: u64,
    /// Bus stop times with a `shape_dist_traveled`.
    pub with_dist: u64,
}

/// The bus part of a feed.
#[derive(Debug, Default)]
pub struct FeedData {
    /// Every `agency_timezone`, sorted.
    pub timezones: BTreeSet<String>,
    /// The time zone names the feed uses, its agencies' and its stops', in the order first seen:
    /// what [`FeedData::agency_zones`] and [`FeedData::stop_zones`] index.
    pub zone_names: Vec<String>,
    /// Each bus agency's `agency_timezone` (an index into [`FeedData::zone_names`]), parallel to
    /// [`FeedData::agencies`]: the zone of the agency `agency.txt` lists under its `agency_id`,
    /// else, where every agency of `agency.txt` declares the same zone, that zone; `None` when
    /// neither says.
    pub agency_zones: Vec<Option<u32>>,
    /// Each stop's `stop_timezone`, or else the nearest parent station's up its
    /// `parent_station` chain (an index into [`FeedData::zone_names`]), by stop index; `None`
    /// where neither sets one, and the agency's zone applies.
    pub stop_zones: Vec<Option<u32>>,
    pub routes: u64,
    pub bus_routes: u64,
    /// The `agency_id`s of bus routes, in the order first seen; empty for routes that name
    /// none, so a feed with one agency and no `agency_id` has a single agency, "".
    pub agencies: Vec<String>,
    /// Bus routes of each agency, parallel to `agencies`.
    pub agency_routes: Vec<u64>,
    pub services: Vec<Service>,
    pub trips: Vec<BusTrip>,
    pub shapes: Vec<Option<ShapeInfo>>,
    /// Positions by stop index; `None` for a stop the feed doesn't place.
    pub stops: Vec<Option<LatLon>>,
    /// Bus stop times, sorted by trip and `stop_sequence`, one per trip and sequence.
    pub stop_times: Vec<StopTime>,
    /// The first and last dates of any calendar row (weekly ranges and added dates).
    pub calendar_span: Option<(Day, Day)>,
    pub markings: MarkingCounts,
    pub counts: ReadCounts,
}

impl FeedData {
    /// Each trip's stop times, in trip order: `(trip index, stop times)`.
    pub fn trip_stop_times(&self) -> impl Iterator<Item = (u32, &[StopTime])> {
        self.stop_times
            .chunk_by(|a, b| a.trip == b.trip)
            .map(|chunk| (chunk[0].trip, chunk))
    }
}

/// Interns strings to indices in the order they are first seen.
#[derive(Default)]
struct Interner {
    indices: HashMap<Box<str>, u32>,
}

impl Interner {
    fn get(&self, key: &str) -> Option<u32> {
        self.indices.get(key).copied()
    }

    fn intern(&mut self, key: &str) -> u32 {
        if let Some(&index) = self.indices.get(key) {
            return index;
        }
        let index = u32::try_from(self.indices.len()).unwrap_or(u32::MAX);
        self.indices.insert(key.into(), index);
        index
    }

    fn len(&self) -> usize {
        self.indices.len()
    }

    /// Every key, by index.
    fn names(&self) -> Vec<String> {
        let mut names = vec![String::new(); self.indices.len()];
        for (key, &index) in &self.indices {
            if let Some(name) = names.get_mut(index as usize) {
                name.push_str(key);
            }
        }
        names
    }
}

/// Reads a feed's bus service.
///
/// # Errors
///
/// If the archive is broken, a required file (`routes.txt`, `trips.txt`, `stops.txt`,
/// `stop_times.txt`) or one of its required columns is missing, or the feed has more than
/// [`MAX_BUS_STOP_TIMES`] bus stop times.
pub fn read_feed(source: &mut dyn GtfsSource) -> Result<FeedData, FeedError> {
    read(source, None)
}

/// Reads a feed's bus service as [`read_feed`] does, and also its bus shapes' points and its
/// shape and stop identifiers, for stage 2.
///
/// # Errors
///
/// As [`read_feed`].
pub fn read_feed_with_shapes(
    source: &mut dyn GtfsSource,
) -> Result<(FeedData, ShapeTable), FeedError> {
    let mut table = ShapeTable::default();
    let feed = read(source, Some(&mut table))?;
    Ok((feed, table))
}

/// Reads a feed, keeping shapes' points and identifiers in `shapes` if given.
fn read(
    source: &mut dyn GtfsSource,
    mut shapes: Option<&mut ShapeTable>,
) -> Result<FeedData, FeedError> {
    let mut feed = FeedData::default();
    let mut record = ByteRecord::new();
    let mut zone_names = Interner::default();

    let agency_zones = read_agency(source, &mut feed, &mut record, &mut zone_names)?;
    let bus_routes = read_routes(source, &mut feed, &mut record)?;
    feed.agency_zones = feed
        .agencies
        .iter()
        .map(|agency| agency_zones.of(agency))
        .collect();
    let mut trip_ids = Interner::default();
    let mut service_ids = Interner::default();
    let mut shape_ids = Interner::default();
    read_trips(
        source,
        &mut feed,
        &mut record,
        &bus_routes,
        &mut trip_ids,
        &mut service_ids,
        &mut shape_ids,
    )?;
    drop(bus_routes);
    read_frequencies(source, &mut feed, &mut record, &trip_ids)?;
    read_calendars(source, &mut feed, &mut record, &service_ids)?;
    read_shapes(
        source,
        &mut feed,
        &mut record,
        &shape_ids,
        shapes.as_deref_mut(),
    )?;
    let mut stop_ids = Interner::default();
    read_stops(
        source,
        &mut feed,
        &mut record,
        &mut stop_ids,
        &mut zone_names,
    )?;
    read_stop_times(source, &mut feed, &mut record, &trip_ids, &mut stop_ids)?;
    feed.zone_names = zone_names.names();
    if let Some(shapes) = shapes {
        shapes.shape_ids = shape_ids.names();
        shapes.stop_ids = stop_ids.names();
    }
    Ok(feed)
}

/// The zones `agency.txt` declares, by `agency_id`.
#[derive(Default)]
struct AgencyZones {
    /// The zone of each `agency_id` (the first row of a repeated one), "" for a row with none.
    by_id: HashMap<String, u32>,
    /// Every zone declared, in the order first seen.
    declared: Vec<u32>,
}

impl AgencyZones {
    /// The zone of a route's `agency_id`: its agency's, else the one zone every agency declares
    /// (GTFS requires one zone for every agency of a feed, and a route may name no agency when
    /// the feed has one); `None` when neither says.
    fn of(&self, agency_id: &str) -> Option<u32> {
        self.by_id
            .get(agency_id)
            .copied()
            .or(match self.declared[..] {
                [only] => Some(only),
                _ => None,
            })
    }
}

fn read_agency(
    source: &mut dyn GtfsSource,
    feed: &mut FeedData,
    record: &mut ByteRecord,
    zone_names: &mut Interner,
) -> Result<AgencyZones, FeedError> {
    let mut zones = AgencyZones::default();
    let Some(mut table) = Table::open(source, GtfsFile::Agency)? else {
        return Ok(zones);
    };
    let id = table.optional("agency_id");
    let timezone = table.optional("agency_timezone");
    while table.read(record)? {
        let zone = table.field(record, timezone);
        if zone.is_empty() {
            continue;
        }
        if !feed.timezones.contains(zone) {
            feed.timezones.insert(zone.to_owned());
        }
        let index = zone_names.intern(zone);
        if !zones.declared.contains(&index) {
            zones.declared.push(index);
        }
        zones
            .by_id
            .entry(table.field(record, id).to_owned())
            .or_insert(index);
    }
    feed.counts.non_utf8_fields += table.non_utf8_fields;
    Ok(zones)
}

fn read_routes(
    source: &mut dyn GtfsSource,
    feed: &mut FeedData,
    record: &mut ByteRecord,
) -> Result<BusRoutes, FeedError> {
    let mut table = Table::require(source, GtfsFile::Routes)?;
    let id = Some(table.column("route_id")?);
    let route_type = Some(table.column("route_type")?);
    let agency = table.optional("agency_id");
    let mut all = Interner::default();
    let mut bus = Interner::default();
    let mut agencies = Interner::default();
    let mut route_agencies = Vec::new();
    while table.read(record)? {
        let route = table.field(record, id);
        if all.get(route).is_some() {
            continue;
        }
        all.intern(route);
        let kind = table.field(record, route_type).parse::<i64>().ok();
        if kind.is_some_and(is_road_bus) {
            bus.intern(route);
            let agency_id = table.field(record, agency);
            if agencies.get(agency_id).is_none() {
                feed.agencies.push(agency_id.to_owned());
            }
            let agency = agencies.intern(agency_id);
            if let Some(routes) = feed.agency_routes.get_mut(agency as usize) {
                *routes += 1;
            } else {
                feed.agency_routes.push(1);
            }
            route_agencies.push(agency);
        }
    }
    feed.routes = all.len() as u64;
    feed.bus_routes = bus.len() as u64;
    feed.counts.non_utf8_fields += table.non_utf8_fields;
    Ok(BusRoutes {
        ids: bus,
        agencies: route_agencies,
    })
}

/// Bus routes by `route_id`, and each one's agency (an index into [`FeedData::agencies`]).
struct BusRoutes {
    ids: Interner,
    agencies: Vec<u32>,
}

fn read_trips(
    source: &mut dyn GtfsSource,
    feed: &mut FeedData,
    record: &mut ByteRecord,
    bus_routes: &BusRoutes,
    trip_ids: &mut Interner,
    service_ids: &mut Interner,
    shape_ids: &mut Interner,
) -> Result<(), FeedError> {
    let mut table = Table::require(source, GtfsFile::Trips)?;
    let route = Some(table.column("route_id")?);
    let service = Some(table.column("service_id")?);
    let trip = Some(table.column("trip_id")?);
    let shape = table.optional("shape_id");
    while table.read(record)? {
        let Some(route) = bus_routes.ids.get(table.field(record, route)) else {
            continue;
        };
        let agency = bus_routes
            .agencies
            .get(route as usize)
            .copied()
            .unwrap_or(0);
        let trip_id = table.field(record, trip);
        if trip_id.is_empty() {
            continue;
        }
        if trip_ids.get(trip_id).is_some() {
            feed.counts.duplicate_trips += 1;
            continue;
        }
        trip_ids.intern(trip_id);
        let service = service_ids.intern(table.field(record, service));
        let shape = match table.field(record, shape) {
            "" => ShapeRef::None,
            id => ShapeRef::Named(shape_ids.intern(id)),
        };
        feed.trips.push(BusTrip {
            agency,
            service,
            shape,
            frequencies: Vec::new(),
        });
    }
    feed.counts.non_utf8_fields += table.non_utf8_fields;
    feed.services = vec![Service::default(); service_ids.len()];
    feed.shapes = vec![None; shape_ids.len()];
    Ok(())
}

fn read_frequencies(
    source: &mut dyn GtfsSource,
    feed: &mut FeedData,
    record: &mut ByteRecord,
    trip_ids: &Interner,
) -> Result<(), FeedError> {
    let Some(mut table) = Table::open(source, GtfsFile::Frequencies)? else {
        return Ok(());
    };
    let trip = Some(table.column("trip_id")?);
    let start = Some(table.column("start_time")?);
    let end = Some(table.column("end_time")?);
    let headway = Some(table.column("headway_secs")?);
    while table.read(record)? {
        let trip_id = table.field(record, trip);
        let Some(index) = trip_ids.get(trip_id) else {
            // Not a bus trip, or not a trip at all; only bus trips are counted.
            continue;
        };
        let row = (
            parse_time(table.field(record, start)),
            parse_time(table.field(record, end)),
            table.field(record, headway).parse::<i32>().ok(),
        );
        let (Some(start), Some(end), Some(headway)) = row else {
            feed.counts.bad_frequencies += 1;
            continue;
        };
        if headway <= 0 || end <= start {
            feed.counts.bad_frequencies += 1;
            continue;
        }
        let frequency = Frequency {
            start,
            end,
            headway,
        };
        if frequency.is_cut() {
            feed.counts.cut_frequencies += 1;
        }
        // Bus trips are interned as they're added to `feed.trips`, so every index is there.
        if let Some(trip) = feed.trips.get_mut(index as usize) {
            trip.frequencies.push(frequency);
        }
    }
    feed.counts.non_utf8_fields += table.non_utf8_fields;
    Ok(())
}

fn widen_span(span: &mut Option<(Day, Day)>, first: Day, last: Day) {
    *span = Some(match *span {
        Some((a, b)) => (a.min(first), b.max(last)),
        None => (first, last),
    });
}

fn read_calendars(
    source: &mut dyn GtfsSource,
    feed: &mut FeedData,
    record: &mut ByteRecord,
    service_ids: &Interner,
) -> Result<(), FeedError> {
    if let Some(mut table) = Table::open(source, GtfsFile::Calendar)? {
        let service = Some(table.column("service_id")?);
        let days = [
            "monday",
            "tuesday",
            "wednesday",
            "thursday",
            "friday",
            "saturday",
            "sunday",
        ]
        .map(|name| table.optional(name));
        let start = Some(table.column("start_date")?);
        let end = Some(table.column("end_date")?);
        while table.read(record)? {
            let (Some(first), Some(last)) = (
                parse_date(table.field(record, start)),
                parse_date(table.field(record, end)),
            ) else {
                feed.counts.bad_calendar_rows += 1;
                continue;
            };
            if last < first {
                feed.counts.bad_calendar_rows += 1;
                continue;
            }
            widen_span(&mut feed.calendar_span, first, last);
            let Some(index) = service_ids.get(table.field(record, service)) else {
                continue;
            };
            let mut runs = [false; 7];
            for (runs, column) in runs.iter_mut().zip(days) {
                *runs = table.field(record, column) == "1";
            }
            let weekly = Weekly {
                start: first,
                end: last,
                days: runs,
            };
            if let Some(service) = feed.services.get_mut(index as usize) {
                // A repeated service_id: GTFS allows one row; keep the first.
                service.weekly.get_or_insert(weekly);
            }
        }
        feed.counts.non_utf8_fields += table.non_utf8_fields;
    }
    if let Some(mut table) = Table::open(source, GtfsFile::CalendarDates)? {
        let service = Some(table.column("service_id")?);
        let date = Some(table.column("date")?);
        let kind = Some(table.column("exception_type")?);
        while table.read(record)? {
            let added = match table.field(record, kind) {
                "1" => true,
                "2" => false,
                _ => {
                    feed.counts.bad_calendar_rows += 1;
                    continue;
                }
            };
            let Some(day) = parse_date(table.field(record, date)) else {
                feed.counts.bad_calendar_rows += 1;
                continue;
            };
            if added {
                widen_span(&mut feed.calendar_span, day, day);
            }
            if let Some(index) = service_ids.get(table.field(record, service))
                && let Some(service) = feed.services.get_mut(index as usize)
            {
                service.exceptions.push((day, added));
            }
        }
        feed.counts.non_utf8_fields += table.non_utf8_fields;
    }
    for service in &mut feed.services {
        service.normalise();
    }
    Ok(())
}

fn read_shapes(
    source: &mut dyn GtfsSource,
    feed: &mut FeedData,
    record: &mut ByteRecord,
    shape_ids: &Interner,
    mut keep: Option<&mut ShapeTable>,
) -> Result<(), FeedError> {
    if let Some(keep) = keep.as_deref_mut() {
        keep.shapes = vec![None; shape_ids.len()];
    }
    let Some(mut table) = Table::open(source, GtfsFile::Shapes)? else {
        return Ok(());
    };
    let shape = Some(table.column("shape_id")?);
    let dist = table.optional("shape_dist_traveled");
    let (lat, lon, sequence) = if keep.is_some() {
        (
            Some(table.column("shape_pt_lat")?),
            Some(table.column("shape_pt_lon")?),
            Some(table.column("shape_pt_sequence")?),
        )
    } else {
        (None, None, None)
    };
    // (shape, sequence, row number, longitude, latitude, distance): sorted at the end, since
    // GTFS doesn't require a shape's points to be in order or together.
    let mut points: Vec<(u32, u32, u64, f64, f64, f32)> = Vec::new();
    let mut row = 0_u64;
    while table.read(record)? {
        row += 1;
        let Some(index) = shape_ids.get(table.field(record, shape)) else {
            continue;
        };
        let distance = table
            .field(record, dist)
            .parse::<f64>()
            .ok()
            .filter(|d| d.is_finite());
        if let Some(info) = feed.shapes.get_mut(index as usize) {
            let info = info.get_or_insert_default();
            info.points += 1;
            info.points_with_dist += u64::from(distance.is_some());
        }
        if let Some(keep) = keep.as_deref_mut() {
            let position = match (
                table.field(record, lat).parse::<f64>(),
                table.field(record, lon).parse::<f64>(),
            ) {
                (Ok(lat), Ok(lon)) => LatLon::new(lat, lon),
                _ => None,
            };
            let (Some(position), Ok(sequence)) =
                (position, table.field(record, sequence).parse::<u32>())
            else {
                keep.bad_points += 1;
                continue;
            };
            #[expect(
                clippy::cast_possible_truncation,
                reason = "f32 holds any real distance; beyond its range is not one"
            )]
            let distance = distance
                .filter(|d| d.abs() < 1e12)
                .map_or(f32::NAN, |d| d as f32);
            points.push((index, sequence, row, position.lon, position.lat, distance));
        }
    }
    feed.counts.non_utf8_fields += table.non_utf8_fields;
    if let Some(keep) = keep {
        points.sort_unstable_by_key(|&(shape, sequence, row, ..)| (shape, sequence, row));
        for chunk in points.chunk_by(|a, b| a.0 == b.0) {
            let mut geometry = ShapeGeometry::default();
            let mut previous = None;
            for &(_, sequence, _, lon, lat, distance) in chunk {
                if previous == Some(sequence) {
                    keep.duplicate_points += 1;
                    continue;
                }
                previous = Some(sequence);
                geometry.points.push((lon, lat));
                geometry.dists.push(distance);
            }
            if let Some(slot) = keep.shapes.get_mut(chunk[0].0 as usize) {
                *slot = Some(geometry);
            }
        }
    }
    Ok(())
}

fn read_stops(
    source: &mut dyn GtfsSource,
    feed: &mut FeedData,
    record: &mut ByteRecord,
    stop_ids: &mut Interner,
    zone_names: &mut Interner,
) -> Result<(), FeedError> {
    let mut table = Table::require(source, GtfsFile::Stops)?;
    let id = Some(table.column("stop_id")?);
    let lat = table.optional("stop_lat");
    let lon = table.optional("stop_lon");
    let timezone = table.optional("stop_timezone");
    let parent_station = table.optional("parent_station");
    // (stop, its parent's `stop_id`), resolved once every stop is known: a parent may come later.
    let mut parent_ids: Vec<(u32, String)> = Vec::new();
    while table.read(record)? {
        let stop = table.field(record, id);
        if stop.is_empty() || stop_ids.get(stop).is_some() {
            continue;
        }
        let index = stop_ids.intern(stop);
        let position = match (
            table.field(record, lat).parse::<f64>(),
            table.field(record, lon).parse::<f64>(),
        ) {
            (Ok(lat), Ok(lon)) => LatLon::new(lat, lon),
            _ => None,
        };
        feed.stops.push(position);
        let zone = match table.field(record, timezone) {
            "" => None,
            zone => Some(zone_names.intern(zone)),
        };
        feed.stop_zones.push(zone);
        match table.field(record, parent_station) {
            "" => {}
            parent => parent_ids.push((index, parent.to_owned())),
        }
    }
    feed.counts.non_utf8_fields += table.non_utf8_fields;
    let mut parents: Vec<Option<u32>> = vec![None; feed.stop_zones.len()];
    for (stop, parent) in parent_ids {
        if let (Some(slot), Some(parent)) = (parents.get_mut(stop as usize), stop_ids.get(&parent))
        {
            *slot = Some(parent);
        }
    }
    feed.stop_zones = inherit_zones(&feed.stop_zones, &parents);
    Ok(())
}

/// Each stop's zone, or else the nearest one up its chain of parents (a boarding area, a
/// platform, a station); `None` where no stop of the chain has one.
///
/// The chain is followed at most as many steps as there are stops, so a feed whose parents
/// make a cycle ends rather than hangs.
fn inherit_zones(zones: &[Option<u32>], parents: &[Option<u32>]) -> Vec<Option<u32>> {
    (0..zones.len())
        .map(|stop| {
            let mut cursor = Some(stop);
            for _ in 0..=zones.len() {
                let Some(at) = cursor else { break };
                if let Some(zone) = zones[at] {
                    return Some(zone);
                }
                cursor = parents
                    .get(at)
                    .copied()
                    .flatten()
                    .map(|p| p as usize)
                    .filter(|&p| p < zones.len());
            }
            None
        })
        .collect()
}

fn read_stop_times(
    source: &mut dyn GtfsSource,
    feed: &mut FeedData,
    record: &mut ByteRecord,
    trip_ids: &Interner,
    stop_ids: &mut Interner,
) -> Result<(), FeedError> {
    let mut table = Table::require(source, GtfsFile::StopTimes)?;
    let trip = Some(table.column("trip_id")?);
    let arrival = table.optional("arrival_time");
    let departure = table.optional("departure_time");
    let stop = Some(table.column("stop_id")?);
    let sequence = Some(table.column("stop_sequence")?);
    let dist = table.optional("shape_dist_traveled");
    let timepoint = table.optional("timepoint");
    feed.markings.has_timepoint_column = timepoint.is_some();
    while table.read(record)? {
        let Some(trip) = trip_ids.get(table.field(record, trip)) else {
            continue;
        };
        let Ok(sequence) = table.field(record, sequence).parse::<u32>() else {
            feed.counts.bad_stop_sequences += 1;
            continue;
        };
        if feed.stop_times.len() >= MAX_BUS_STOP_TIMES {
            return Err(FeedError::TooManyStopTimes {
                limit: MAX_BUS_STOP_TIMES,
            });
        }
        let mut time = |column| match table.field(record, column) {
            "" => NO_TIME,
            text => parse_time(text).unwrap_or_else(|| {
                feed.counts.bad_times += 1;
                NO_TIME
            }),
        };
        let arrival = time(arrival);
        let departure = time(departure);
        let stop_id = table.field(record, stop);
        let stop = if let Some(index) = stop_ids.get(stop_id) {
            index
        } else {
            feed.stops.push(None);
            feed.stop_zones.push(None);
            stop_ids.intern(stop_id)
        };
        if feed.stops.get(stop as usize).copied().flatten().is_none() {
            feed.counts.unplaced_stop_times += 1;
        }
        let dist = match table.field(record, dist).parse::<f64>() {
            // Distances beyond f32's range are not distances.
            #[expect(
                clippy::cast_possible_truncation,
                reason = "f32 holds any real distance"
            )]
            Ok(value) if value.is_finite() && value.abs() < 1e12 => value as f32,
            _ => f32::NAN,
        };
        let marking = match table.field(record, timepoint) {
            "" => Marking::Unmarked,
            "0" => Marking::Approximate,
            "1" => Marking::Exact,
            _ => Marking::Invalid,
        };
        let row = StopTime {
            trip,
            sequence,
            stop,
            arrival,
            departure,
            dist,
            marking,
        };
        feed.stop_times.push(row);
    }
    feed.counts.non_utf8_fields += table.non_utf8_fields;
    feed.stop_times.sort_unstable_by_key(StopTime::sort_key);
    let before = feed.stop_times.len();
    feed.stop_times
        .dedup_by(|b, a| a.trip == b.trip && a.sequence == b.sequence);
    feed.counts.duplicate_stop_sequences = (before - feed.stop_times.len()) as u64;
    feed.stop_times.shrink_to_fit();
    // Counted over the stop times kept, so each share of them is at most 1.
    for row in &feed.stop_times {
        count_markings(&mut feed.markings, row);
    }
    Ok(())
}

/// Adds a stop time to marking counts.
pub fn count_markings(markings: &mut MarkingCounts, row: &StopTime) {
    match row.marking {
        Marking::Approximate => markings.approximate += 1,
        Marking::Exact => markings.exact += 1,
        Marking::Unmarked => markings.unmarked += 1,
        Marking::Invalid => markings.invalid += 1,
    }
    if row.is_timed() {
        markings.timed += 1;
        markings.whole_minute += u64::from(row.is_whole_minute());
        markings.half_minute += u64::from(row.is_on_step(30));
        markings.five_seconds += u64::from(row.is_on_step(5));
    } else {
        markings.untimed += 1;
    }
    markings.with_dist += u64::from(!row.dist.is_nan());
}

#[cfg(test)]
mod tests {
    use super::*;
    use valinor_gtfs::InMemorySource;

    pub(crate) fn sample() -> InMemorySource {
        InMemorySource::new()
            .with(
                "agency.txt",
                "agency_id,agency_name,agency_timezone\n1,A,America/Los_Angeles\n",
            )
            .with(
                "routes.txt",
                "route_id,route_type\nbus,3\nrail,2\ntrolley,800\nbad,x\n",
            )
            .with(
                "trips.txt",
                "route_id,service_id,trip_id,shape_id\n\
                 bus,wk,t1,s1\nbus,wk,t1,s1\nrail,wk,r1,s9\ntrolley,sat,t2,\n",
            )
            .with(
                "calendar.txt",
                "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n\
                 wk,1,1,1,1,1,0,0,20261201,20261231\n",
            )
            .with(
                "calendar_dates.txt",
                "service_id,date,exception_type\nsat,20261205,1\nwk,20261225,2\n",
            )
            .with(
                "shapes.txt",
                "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence,shape_dist_traveled\n\
                 s1,47.0,-122.0,1,0\ns1,47.01,-122.0,2,\n",
            )
            .with(
                "stops.txt",
                "stop_id,stop_lat,stop_lon\na,47.0,-122.0\nb,47.01,-122.0\nc,0,0\n",
            )
            .with(
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence,shape_dist_traveled,timepoint\n\
                 t1,08:02:00,08:02:00,b,2,1200,0\n\
                 t1,08:00:00,08:00:00,a,1,0,1\n\
                 t1,08:02:00,08:02:00,b,2,1200,0\n\
                 r1,08:00:00,08:00:00,a,1,,\n\
                 t2,,,c,1,,\n\
                 t2,25:00:00,bad,zz,x,,\n\
                 t2,09:00:30,09:00:30,zz,3,,\n",
            )
    }

    #[test]
    fn reads_bus_service_only() {
        let feed = read_feed(&mut sample()).expect("reads");
        assert_eq!(
            feed.timezones.iter().collect::<Vec<_>>(),
            ["America/Los_Angeles"]
        );
        assert_eq!((feed.routes, feed.bus_routes), (4, 2));
        assert_eq!(feed.trips.len(), 2);
        assert_eq!(feed.counts.duplicate_trips, 1);
        assert_eq!(feed.trips[0].shape, ShapeRef::Named(0));
        assert_eq!(feed.trips[1].shape, ShapeRef::None);
        let shape = feed.shapes[0].expect("s1 exists");
        assert_eq!((shape.points, shape.points_with_dist), (2, 1));
        // The rail trip is gone, the duplicate sequence is gone, the bad sequence is counted.
        assert_eq!(feed.stop_times.len(), 4);
        assert_eq!(feed.counts.duplicate_stop_sequences, 1);
        assert_eq!(feed.counts.bad_stop_sequences, 1);
        let trips: Vec<(u32, usize)> = feed
            .trip_stop_times()
            .map(|(trip, stops)| (trip, stops.len()))
            .collect();
        assert_eq!(trips, [(0, 2), (1, 2)]);
        assert_eq!(feed.stop_times[0].sequence, 1);
        // Stop c at (0, 0) and stop zz (not in stops.txt) have no position.
        assert_eq!(feed.counts.unplaced_stop_times, 2);
        assert_eq!(feed.markings.untimed, 1);
        assert!(feed.markings.has_timepoint_column);
        // t1's repeated stop b is counted once: a and b have distances, and one is marked
        // approximate.
        assert_eq!((feed.markings.with_dist, feed.markings.approximate), (2, 1));
        let m = feed.markings;
        assert_eq!(m.timed + m.untimed, feed.stop_times.len() as u64);
        assert_eq!(
            m.approximate + m.exact + m.unmarked + m.invalid,
            feed.stop_times.len() as u64
        );
        assert_eq!(
            feed.calendar_span,
            Some((
                parse_date("20261201").expect("date"),
                parse_date("20261231").expect("date")
            ))
        );
    }

    #[test]
    fn coaches_are_road_buses() {
        // Bus, trolleybus, coach (200–209), and the extended bus and trolleybus types.
        for route_type in [3, 11, 200, 202, 209, 700, 799, 800] {
            assert!(is_road_bus(route_type), "{route_type}");
        }
        // Tram, subway, rail, ferry, beyond the coach types, and the rest.
        for route_type in [0, 1, 2, 4, 100, 210, 299, 699, 900, 1200] {
            assert!(!is_road_bus(route_type), "{route_type}");
        }
    }

    #[test]
    fn shapes_are_kept_in_sequence_order_with_their_ids() {
        let with_points = || {
            sample().with(
                "shapes.txt",
                "shape_id,shape_pt_lat,shape_pt_lon,shape_pt_sequence,shape_dist_traveled\n\
             s1,47.02,-122.0,3,2000\n\
             s1,47.0,-122.0,1,0\n\
             s9,10.0,10.0,1,0\n\
             s1,47.01,-122.0,2,\n\
             s1,47.03,-122.0,2,1500\n\
             s1,0,0,4,\n\
             s1,47.04,-122.0,x,\n",
            )
        };
        let (feed, shapes) = read_feed_with_shapes(&mut with_points()).expect("reads");
        // The survey's view is unchanged: every row of a bus shape counts as a point.
        let info = feed.shapes[0].expect("s1 exists");
        assert_eq!((info.points, info.points_with_dist), (6, 3));
        assert_eq!(shapes.shape_ids, ["s1"]);
        assert_eq!(shapes.stop_ids, ["a", "b", "c", "zz"]);
        let geometry = shapes.shapes[0].as_ref().expect("points");
        // In sequence order; the repeated sequence 2 keeps the first row in the file; (0, 0) and
        // the sequence that isn't a number are left out; s9 belongs to no bus trip.
        assert_eq!(
            geometry.points,
            [(-122.0, 47.0), (-122.0, 47.01), (-122.0, 47.02)]
        );
        assert!(geometry.dists[0].abs() < 1e-3, "{:?}", geometry.dists);
        assert!(geometry.dists[1].is_nan());
        assert!(
            (geometry.dists[2] - 2000.0).abs() < 1e-3,
            "{:?}",
            geometry.dists
        );
        assert_eq!((shapes.bad_points, shapes.duplicate_points), (2, 1));
        // Reading without shapes gives the same feed (compared as text: distances may be NaN).
        let plain = read_feed(&mut with_points()).expect("reads");
        assert_eq!(
            format!("{:?}", plain.stop_times),
            format!("{:?}", feed.stop_times)
        );
        assert_eq!(format!("{:?}", plain.shapes), format!("{:?}", feed.shapes));
    }

    #[test]
    fn frequencies_expand_and_cut() {
        let frequency = Frequency {
            start: 0,
            end: 600,
            headway: 300,
        };
        assert_eq!(frequency.starts().collect::<Vec<_>>(), [0, 300]);
        let uneven = Frequency {
            start: 0,
            end: 601,
            headway: 300,
        };
        assert_eq!(uneven.starts().collect::<Vec<_>>(), [0, 300, 600]);
        let dense = Frequency {
            start: 0,
            end: 86_400,
            headway: 1,
        };
        assert!(dense.is_cut());
        assert_eq!(dense.starts().count(), MAX_FREQUENCY_TRIPS_PER_ROW as usize);
        let none = Frequency {
            start: 10,
            end: 10,
            headway: 60,
        };
        assert_eq!(none.starts().count(), 0);
    }

    #[test]
    fn missing_required_file_fails() {
        let mut source = InMemorySource::new().with("routes.txt", "route_id,route_type\n");
        assert!(matches!(
            read_feed(&mut source),
            Err(FeedError::MissingFile(GtfsFile::Trips))
        ));
    }

    #[test]
    fn time_zones_of_agencies_and_stops() {
        // Two agencies with one zone; a platform inheriting its station's zone, a boarding area
        // two steps from it, a stop with its own, and two stops whose parents make a cycle.
        let mut source = InMemorySource::new()
            .with(
                "agency.txt",
                "agency_id,agency_name,agency_timezone\nx,X,UTC\ny,Y,UTC\n",
            )
            .with(
                "routes.txt",
                "route_id,route_type,agency_id\nr1,3,y\nr2,3,unknown\n",
            )
            .with(
                "trips.txt",
                "route_id,service_id,trip_id\nr1,wk,t1\nr2,wk,t2\n",
            )
            .with(
                "stops.txt",
                "stop_id,stop_lat,stop_lon,stop_timezone,parent_station\n\
                 platform,40.75,-73.99,,station\n\
                 area,40.75,-73.99,,platform\n\
                 station,40.75,-73.99,America/New_York,\n\
                 own,41.0,-87.6,America/Chicago,station\n\
                 loop1,1,1,,loop2\nloop2,1,1,,loop1\n\
                 plain,1,1,,\n",
            )
            .with(
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
                 t1,08:00:00,08:00:00,platform,1\nt1,08:10:00,08:10:00,ghost,2\n",
            );
        let feed = read_feed(&mut source).expect("reads");
        let name = |zone: Option<u32>| zone.map(|z| feed.zone_names[z as usize].as_str());
        assert_eq!(feed.agencies, ["y", "unknown"]);
        // Agency y by its id; the unknown agency by the one zone every agency declares.
        assert_eq!(
            feed.agency_zones
                .iter()
                .map(|&z| name(z))
                .collect::<Vec<_>>(),
            [Some("UTC"), Some("UTC")]
        );
        let zones: Vec<Option<&str>> = feed.stop_zones.iter().map(|&z| name(z)).collect();
        assert_eq!(
            zones,
            [
                Some("America/New_York"),
                Some("America/New_York"),
                Some("America/New_York"),
                Some("America/Chicago"),
                None,
                None,
                None,
                // "ghost", named only by stop_times.txt.
                None,
            ]
        );
        assert_eq!(feed.stop_zones.len(), feed.stops.len());
        // Agencies declaring different zones (which GTFS forbids): a route of no listed agency
        // has none.
        let mut source = InMemorySource::new()
            .with(
                "agency.txt",
                "agency_id,agency_name,agency_timezone\nx,X,UTC\ny,Y,Europe/Paris\n",
            )
            .with(
                "routes.txt",
                "route_id,route_type,agency_id\nr1,3,y\nr2,3,unknown\n",
            )
            .with("trips.txt", "route_id,service_id,trip_id\nr1,wk,t1\n")
            .with("stops.txt", "stop_id,stop_lat,stop_lon\na,1,1\n")
            .with(
                "stop_times.txt",
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n",
            );
        let feed = read_feed(&mut source).expect("reads");
        let name = |zone: Option<u32>| zone.map(|z| feed.zone_names[z as usize].as_str());
        assert_eq!(
            feed.agency_zones
                .iter()
                .map(|&z| name(z))
                .collect::<Vec<_>>(),
            [Some("Europe/Paris"), None]
        );
    }
}
