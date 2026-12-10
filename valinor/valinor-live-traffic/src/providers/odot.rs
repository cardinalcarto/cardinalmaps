//! ODOT `TripCheck` API.
//!
//! Oregon's department of transportation publishes its traveler information through an
//! Azure API Management gateway (<https://tripcheck.com/Pages/API>),
//! with a subscription key sent in the `Ocp-Apim-Subscription-Key` header.
//! This crate uses three of its operations, for two feeds:
//!
//! | feed        | kind     | inputs                                                        |
//! |-------------|----------|---------------------------------------------------------------|
//! | `detectors` | readings | `data`: Traffic Detector Roadway Data; `inventory`: Traffic Detector Inventory |
//! | `incidents` | events   | `data`: Incidents                                             |
//!
//! The API has no corridor travel times.
//!
//! # Detectors
//!
//! Roadway data is one row per detector (a lane of a station) for the last 20 second period:
//! a vehicle count, an occupancy, a speed in miles per hour, and a reliability of 0 or 100.
//! It names the station by number only. The inventory, which ODOT refreshes daily,
//! says where each station is, so the two are joined here, and the document lists
//! every station of the inventory, with one speed for the station:
//! the mean of its lanes' speeds, weighted by their vehicle counts, over the rows that
//!
//! - are of the station's latest period (some stations repeat rows of the period before),
//! - are of a through lane, numbered 1 to 7
//!   (ODOT numbers auxiliary and merge lanes and ramps 0, 8, and 9),
//! - are reliable (`detector-reliability` above zero), and
//! - counted a vehicle at a speed above zero (a lane nothing passed has no speed, and ODOT
//!   then repeats an old one or zero).
//!
//! A station with no such row is listed without a speed: it exists and is silent.
//! Counts and occupancy are not carried: the document has no field for them.
//!
//! A station's name is its location's `location-name` (ODOT's stations have no other),
//! which is also its location's description; its class is its `station-class`, unchanged.
//!
//! ODOT's placeholders become `None`: coordinates of `-1, -1` (or `0, 0`), and a milepoint
//! of `0`. Its highway directions other than `N`, `S`, `E`, and `W` (`Z` on stations of a
//! "Construction" highway, which include test stations; `J`; `DR`) are undocumented,
//! and become [`Direction::Unknown`]: the conflator must not match such a station to a road.
//!
//! # Incidents
//!
//! Incidents on state highways. Those ODOT marks inactive (planned, or over) are left out
//! and counted in [`Parsed::skipped`] as `inactive`.
//!
//! Only an incident's impact decides its [`RoadEffect`], never its headline or comments:
//! `impact-id` `5` with `impact-desc` `Seasonal Closure` is [`RoadEffect::Closed`]
//! between the incident's start and end (a highway gated for the winter, like a pass);
//! `impact-id` `4` with `impact-desc` `Closure` is [`RoadEffect::ClosedAtStart`]
//! (ODOT's extent for such an incident is the affected stretch, not the closed one).
//! Both the id and the description must agree, so that a renumbering upstream closes nothing.
//! And the direction must be known: an incident whose direction is neither given
//! nor derivable from its affected lanes closes nothing ([`RoadEffect::None`]).
//!
//! ODOT gives the `Closure` impact to ramp closures too (`Exit 301 closed SB`): their closed
//! lanes are listed in `off-hwy-lanes`, as `on-ramp` or `off-ramp`, and no through lane of
//! the highway is listed in `travel-lanes`; some list no lane at all. Closing the highway
//! at such a point would close an open freeway. So a `Closure` closes the highway only in
//! the directions whose every through lane it lists: for each of the travel lanes'
//! `increasing-direction` and `decreasing-direction`, at least as many distinct through lanes
//! (`lane`, `left-lane`, `left-middle-lane`, `middle-lane`, `right-middle-lane`, or
//! `right-lane`; a lane of direction `BTH` counts for both) as its lane count, which must be
//! given and above zero. Those directions, not the location's, are the closure's.
//! A `Closure` that closes no direction this way, like a ramp closure, doesn't close the highway.
//! (A `Seasonal Closure` is a whole highway gated for the winter, and keeps its direction.)
//!
//! A `Closure` closes the ramps its `off-hwy-lanes` list by type, whether or not it closes the
//! highway: each lane of type `off-ramp` or `on-ramp` is a [`Ramp`] in [`Event::closed_ramps`],
//! an off-ramp or an on-ramp of the highway's carriageway in the lane's own `direction`
//! (which must be read as it is: a lane without one gives [`Direction::Unknown`],
//! and the conflator places no such ramp). Lanes of the same type and direction are one ramp.
//! Nothing else closes a ramp: not the other off-highway lane types (`frontage-road` and
//! `rest-area`), not a ramp listed by an incident of any other impact (`No to Minimum Delay`
//! lists ramps that are merely affected), not a `Seasonal Closure`, and never the headline
//! (`Exit 301 closed SB` may come with an `on-ramp` lane: the type is what is carried).
//! The incident's milepost is what the conflator finds an off-ramp by (its exit number),
//! and it places no on-ramp. A ramp closure that lists no lane at all closes nothing.
//!
//! An incident's direction is its location's `direction` if it has one.
//! Most have none: then it is the direction of its affected travel lanes if they are all of
//! one direction, [`Direction::Both`] if they are of two (or one says `BTH`),
//! and [`Direction::Unknown`] if no lane is listed.
//!
//! An incident's schedule is not carried (`starts_at` and `ends_at` are `None`):
//! ODOT gives it as local times without a zone, and active incidents are in effect now.
//!
//! An incident's line (`geometry-wkt-line`, which few have) is a WKT `LINESTRING` in
//! Web Mercator (EPSG:3857) meters; it is carried as WGS84 degrees, rounded to a millionth.
//! A line that can't be read, or has fewer than two points, or a coordinate outside the
//! projection's square, is left off its incident, which is kept.
//!
//! # What fails a response, and what drops a record
//!
//! A response fails as a whole when it isn't a JSON object holding the operation's list
//! of objects, and, for detectors, when the inventory has no usable station,
//! or the data no row for any station of the inventory:
//! both always have hundreds, so that is an upstream fault.
//! An empty incidents list is legitimate.
//!
//! Records dropped and counted in [`Parsed::dropped`]:
//!
//! - `no_id`: a station without a whole `station-id`, an incident without an `incident-id`;
//! - `duplicate_id`: an earlier station or incident that was kept has the same id;
//! - `no_location`: a station or incident without its location;
//! - `no_active_flag`: an incident whose `is-active` isn't `true` or `false`;
//! - `no_station_id`, `no_time`, `bad_reading`: a data row without a whole station number,
//!   a readable timestamp, or one of the numbers it must have;
//! - `unknown_station`: a data row of a station the inventory doesn't list
//!   (a station added since the inventory was last fetched).
//!
//! And one count that drops no record: `bad_geometry`, an incident kept without its line.

use core::time::Duration;
use std::collections::{HashMap, HashSet};

use jiff::Timestamp;
use serde_json::Value;

use crate::document::{
    Direction, Document, Event, EventCategory, PointReading, Ramp, RampKind, RoadEffect,
    RoadLocation,
};
use crate::providers::util::{self, KPH_PER_MPH, Record};
use crate::providers::{
    Feed, FeedInput, FeedKind, InputBody, ParseError, Parsed, Provider, Request, Tally,
};

/// The provider's name in object keys and documents.
pub const NAME: &str = "odot";

const DETECTORS: &str = "detectors";
const INCIDENTS: &str = "incidents";
const DATA: &str = "data";
const INVENTORY: &str = "inventory";

/// ODOT states no request limit (only that it answers 429 past one).
/// It publishes each operation's refresh rate instead: roadway data every 2 minutes,
/// the inventory every 24 hours, incidents every 30 seconds.
/// Detectors are asked at their refresh rate, incidents at half of theirs,
/// and the inventory four times a day, so a new station is known within hours.
const FEEDS: &[Feed] = &[
    Feed {
        name: DETECTORS,
        kind: FeedKind::Readings,
        interval: Duration::from_secs(120),
        inputs: &[
            FeedInput::every_time(DATA),
            FeedInput {
                name: INVENTORY,
                refresh: Duration::from_hours(6),
            },
        ],
    },
    Feed {
        name: INCIDENTS,
        kind: FeedKind::Events,
        interval: Duration::from_secs(60),
        inputs: &[FeedInput::every_time(DATA)],
    },
];

const BASE: &str = "https://api.odot.state.or.us/tripcheck";
const KEY_HEADER: &str = "Ocp-Apim-Subscription-Key";

/// The ODOT `TripCheck` API.
pub struct Odot {
    subscription_key: String,
}

impl Odot {
    /// The API, queried with `subscription_key` (of a subscription to ODOT's
    /// "`TripCheck` Data" product).
    pub fn new(subscription_key: String) -> Self {
        Self { subscription_key }
    }
}

impl Provider for Odot {
    fn name(&self) -> &'static str {
        NAME
    }

    fn feeds(&self) -> &'static [Feed] {
        FEEDS
    }

    fn request(&self, feed: &str, input: &str) -> Result<Request, ParseError> {
        let path = match (feed, input) {
            (DETECTORS, DATA) => "TrafficDetector/Roadway",
            (DETECTORS, INVENTORY) => "TrafficDetector/Inventory",
            (INCIDENTS, DATA) => "Incidents",
            (DETECTORS | INCIDENTS, _) => return Err(ParseError::UnknownInput(input.to_owned())),
            _ => return Err(ParseError::UnknownFeed(feed.to_owned())),
        };
        // The gateway also takes the key as a query parameter;
        // the header keeps it out of URLs, which end up in more places.
        Ok(Request::get(format!("{BASE}/{path}"))
            .header(KEY_HEADER, self.subscription_key.clone())
            // The gateway answers XML to a request that doesn't ask for JSON.
            .header("Accept", "application/json".to_owned()))
    }

    fn parse(&self, feed: &str, inputs: &[InputBody<'_>]) -> Result<Parsed, ParseError> {
        match feed {
            DETECTORS => parse_detectors(
                crate::providers::input(inputs, DATA)?,
                crate::providers::input(inputs, INVENTORY)?,
            ),
            INCIDENTS => parse_incidents(crate::providers::input(inputs, DATA)?),
            _ => Err(ParseError::UnknownFeed(feed.to_owned())),
        }
    }

    fn check(&self, feed: &str, input: InputBody<'_>) -> Result<(), ParseError> {
        match (feed, input.name) {
            (DETECTORS, DATA) => check_roadway(input),
            (DETECTORS, INVENTORY) => {
                inventory_stations(input, input.fetched_at, &mut Tally::default()).map(|_| ())
            }
            (INCIDENTS, DATA) => parse_incidents(input).map(|_| ()),
            (DETECTORS | INCIDENTS, name) => Err(ParseError::UnknownInput(name.to_owned())),
            _ => Err(ParseError::UnknownFeed(feed.to_owned())),
        }
    }
}

/// The list of objects at `field` of a response, which must be an object.
fn list<'a>(value: &'a Value, field: &str, what: &str) -> Result<Vec<&'a Record>, ParseError> {
    let items = value
        .as_object()
        .and_then(|response| response.get(field))
        .and_then(Value::as_array)
        .ok_or_else(|| {
            ParseError::Malformed(format!("{what} isn't an object with a {field:?} list"))
        })?;
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            item.as_object().ok_or_else(|| {
                ParseError::Malformed(format!(
                    "item {index} of {what}'s {field:?} isn't an object"
                ))
            })
        })
        .collect()
}

/// A field's RFC 3339 time, as Unix seconds.
fn time(record: &Record, field: &str) -> Option<i64> {
    record
        .get(field)?
        .as_str()?
        .trim()
        .parse::<Timestamp>()
        .ok()
        .map(Timestamp::as_second)
}

/// ODOT's direction of travel: `N` in the detector inventory, `NB` in incidents.
fn direction(direction: Option<&str>) -> Direction {
    match direction.map(str::to_ascii_uppercase).as_deref() {
        Some("N" | "NB") => Direction::Northbound,
        Some("S" | "SB") => Direction::Southbound,
        Some("E" | "EB") => Direction::Eastbound,
        Some("W" | "WB") => Direction::Westbound,
        Some("BTH") => Direction::Both,
        _ => Direction::Unknown,
    }
}

/// A position, with ODOT's placeholders (`-1, -1`, and `0, 0`) as none.
fn position(lat: Option<f64>, lon: Option<f64>) -> (Option<f64>, Option<f64>) {
    if (lat == Some(-1.0) && lon == Some(-1.0)) || (lat == Some(0.0) && lon == Some(0.0)) {
        return (None, None);
    }
    util::position(lat, lon)
}

/// What a station's usable rows of one period add up to.
#[derive(Default)]
struct StationPeriod {
    /// The period's end, as Unix seconds.
    observed_at: i64,
    /// The detectors already counted, so a repeated row counts once.
    detectors: HashSet<i64>,
    vehicles: f64,
    /// The sum of each lane's speed (mph) times its vehicles.
    weighted_mph: f64,
}

impl StationPeriod {
    fn speed_kph(&self) -> Option<f64> {
        (self.vehicles > 0.0).then(|| {
            let kph = self.weighted_mph / self.vehicles * KPH_PER_MPH;
            // A tenth is finer than the detectors (whole miles per hour).
            (kph * 10.0).round() / 10.0
        })
    }
}

/// One row of roadway data, as far as it is needed.
struct Row {
    station: i64,
    detector: i64,
    lane: i64,
    observed_at: i64,
    vehicles: i64,
    reliability: i64,
    mph: i64,
}

impl Row {
    fn read(detail: &Record) -> Result<Self, &'static str> {
        let station = util::integer(detail, "station-id").ok_or("no_station_id")?;
        let observed_at = time(detail, "detection-time-stamp").ok_or("no_time")?;
        let field = |name| util::integer(detail, name).ok_or("bad_reading");
        Ok(Self {
            station,
            detector: field("detector-id")?,
            lane: field("lane")?,
            observed_at,
            vehicles: field("vehicle-count")?,
            reliability: field("detector-reliability")?,
            mph: field("vehicle-speed")?,
        })
    }

    /// Whether the row says how fast a through lane is moving.
    fn usable(&self) -> bool {
        (1..=7).contains(&self.lane) && self.reliability > 0 && self.vehicles > 0 && self.mph > 0
    }
}

/// The rows of a roadway data response.
///
/// Each item wraps its row in `detector-list` and `detector-data-detail`.
/// ODOT's schema allows a list at either level, though its JSON has always held one object.
fn detail_rows<'a>(items: &[&'a Record]) -> Vec<&'a Record> {
    fn each<'a>(value: Option<&'a Value>, mut visit: impl FnMut(&'a Record)) {
        match value {
            Some(Value::Object(one)) => visit(one),
            Some(Value::Array(many)) => many.iter().filter_map(Value::as_object).for_each(visit),
            _ => {}
        }
    }
    let mut rows = Vec::with_capacity(items.len());
    for item in items {
        each(item.get("detector-list"), |list| {
            each(list.get("detector-data-detail"), |detail| rows.push(detail));
        });
    }
    rows
}

/// A reading without a speed for every usable station of the inventory,
/// and each station's place among them.
fn stations(
    stations: &[&Record],
    fetched_at: i64,
    dropped: &mut Tally,
) -> (Document, HashMap<i64, usize>) {
    let mut document = Document::new(NAME, DETECTORS, fetched_at);
    let mut index = HashMap::with_capacity(stations.len());
    for station in stations {
        let Some(id) = util::object(station, "detector-station")
            .and_then(|detector_station| util::integer(detector_station, "station-id"))
        else {
            dropped.add("no_id");
            continue;
        };
        let Some(location) = util::object(station, "location") else {
            dropped.add("no_location");
            continue;
        };
        if index.contains_key(&id) {
            dropped.add("duplicate_id");
            continue;
        }
        index.insert(id, document.readings.len());
        let (lat, lon) = position(
            util::number(location, "latitude"),
            util::number(location, "longitude"),
        );
        document.readings.push(PointReading {
            id: id.to_string(),
            name: util::text(location, "location-name"),
            station_class: util::object(station, "detector-station")
                .and_then(|detector_station| util::text(detector_station, "station-class")),
            location: RoadLocation {
                road: util::text(location, "highway-name"),
                direction: direction(util::text(location, "highway-direction").as_deref()),
                // Zero is ODOT's placeholder: stations with one name their real milepoint
                // in their description.
                milepost: util::number(location, "milepoint").filter(|milepoint| *milepoint != 0.0),
                lat,
                lon,
                description: util::text(location, "location-name"),
            },
            observed_at: None,
            level: None,
            speed_kph: None,
        });
    }
    (document, index)
}

/// The inventory's usable stations, as readings without speeds stamped `fetched_at`,
/// and each station's place among them.
fn inventory_stations(
    inventory: InputBody<'_>,
    fetched_at: i64,
    dropped: &mut Tally,
) -> Result<(Document, HashMap<i64, usize>), ParseError> {
    let inventory = util::json(inventory.body, "the detector inventory")?;
    let inventory = list(
        &inventory,
        "traffic-detector-list",
        "the detector inventory",
    )?;
    let (document, index) = stations(&inventory, fetched_at, dropped);
    if document.readings.is_empty() {
        return Err(ParseError::Malformed(format!(
            "the detector inventory has no usable station ({} in it, dropped: {dropped})",
            inventory.len()
        )));
    }
    Ok((document, index))
}

/// Checks the roadway data without the inventory: the operation's envelope, with a row in it
/// that can be read. Then a feed that still doesn't parse has rows for no station of the
/// inventory: the two don't fit together, and the inventory may be what is wrong.
fn check_roadway(data: InputBody<'_>) -> Result<(), ParseError> {
    let roadway = util::json(data.body, "the roadway data")?;
    let items = list(&roadway, "detector-data-items", "the roadway data")?;
    let rows = detail_rows(&items);
    if !rows.iter().any(|detail| Row::read(detail).is_ok()) {
        return Err(ParseError::Malformed(format!(
            "the roadway data has no row that can be read ({} items, {} rows)",
            items.len(),
            rows.len()
        )));
    }
    Ok(())
}

fn parse_detectors(data: InputBody<'_>, inventory: InputBody<'_>) -> Result<Parsed, ParseError> {
    let mut dropped = Tally::default();
    let (mut document, index) = inventory_stations(inventory, data.fetched_at, &mut dropped)?;
    let roadway = util::json(data.body, "the roadway data")?;
    let items = list(&roadway, "detector-data-items", "the roadway data")?;

    let mut periods: HashMap<i64, StationPeriod> = HashMap::with_capacity(index.len());
    let rows = detail_rows(&items);
    for detail in &rows {
        let row = match Row::read(detail) {
            Ok(row) => row,
            Err(reason) => {
                dropped.add(reason);
                continue;
            }
        };
        if !index.contains_key(&row.station) {
            dropped.add("unknown_station");
            continue;
        }
        let period = periods.entry(row.station).or_insert_with(|| StationPeriod {
            observed_at: row.observed_at,
            ..StationPeriod::default()
        });
        if row.observed_at < period.observed_at {
            continue;
        }
        if row.observed_at > period.observed_at {
            // A newer period than the rows so far: they no longer count.
            *period = StationPeriod {
                observed_at: row.observed_at,
                ..StationPeriod::default()
            };
        }
        if period.detectors.insert(row.detector) && row.usable() {
            // Counts and speeds are small whole numbers, exact as floats.
            let vehicles = f64::from(i32::try_from(row.vehicles).unwrap_or(i32::MAX));
            let mph = f64::from(i32::try_from(row.mph).unwrap_or(i32::MAX));
            period.vehicles += vehicles;
            period.weighted_mph += vehicles * mph;
        }
    }
    if periods.is_empty() {
        return Err(ParseError::Malformed(format!(
            "the roadway data has no row for a station of the inventory \
             ({} rows, dropped: {dropped})",
            rows.len()
        )));
    }
    for (station, period) in &periods {
        if let Some(reading) = index
            .get(station)
            .and_then(|at| document.readings.get_mut(*at))
        {
            reading.observed_at = Some(period.observed_at);
            reading.speed_kph = period.speed_kph();
        }
    }
    Ok(Parsed {
        document,
        dropped,
        skipped: Tally::default(),
    })
}

/// An incident's id: ODOT writes the number as a string.
fn incident_id(incident: &Record) -> Option<String> {
    util::text(incident, "incident-id")
        .or_else(|| util::integer(incident, "incident-id").map(|id| id.to_string()))
}

/// Whether ODOT marks the incident active, if it says.
fn is_active(incident: &Record) -> Option<bool> {
    match incident.get("is-active")? {
        Value::Bool(active) => Some(*active),
        Value::String(active) if active.trim().eq_ignore_ascii_case("true") => Some(true),
        Value::String(active) if active.trim().eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

/// The direction of an incident: see the module documentation.
fn incident_direction(incident: &Record, location: &Record) -> Direction {
    let given = direction(util::text(location, "direction").as_deref());
    if given != Direction::Unknown {
        return given;
    }
    let mut lanes = util::object(incident, "travel-lanes")
        .and_then(|travel_lanes| travel_lanes.get("affected-lanes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .map(|lane| direction(util::text(lane, "direction").as_deref()));
    let Some(first) = lanes.next() else {
        return Direction::Unknown;
    };
    lanes.fold(first, |so_far, lane| match (so_far, lane) {
        // A lane whose direction can't be read leaves the whole unknown.
        (Direction::Unknown, _) | (_, Direction::Unknown) => Direction::Unknown,
        (so_far, lane) if so_far == lane => so_far,
        _ => Direction::Both,
    })
}

/// ODOT's lane types for a through lane of the highway, as opposed to its median, a shoulder,
/// an intersection, or a cross street.
const THROUGH_LANE_TYPES: [&str; 6] = [
    "lane",
    "left-lane",
    "left-middle-lane",
    "middle-lane",
    "right-middle-lane",
    "right-lane",
];

/// The directions in which an incident's travel lanes list every through lane as affected:
/// see the module documentation. [`Direction::Unknown`] if there is none.
fn fully_closed_direction(incident: &Record) -> Direction {
    let Some(travel_lanes) = util::object(incident, "travel-lanes") else {
        return Direction::Unknown;
    };
    let lanes: Vec<&Record> = travel_lanes
        .get("affected-lanes")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object)
        .filter(|lane| {
            util::text(lane, "lane-type")
                .is_some_and(|kind| THROUGH_LANE_TYPES.contains(&kind.as_str()))
        })
        .collect();
    let closed = |side: &str| -> Option<Direction> {
        let side_direction =
            direction(util::text(travel_lanes, &format!("{side}-direction")).as_deref());
        if matches!(side_direction, Direction::Unknown | Direction::Both) {
            return None;
        }
        let count = util::integer(travel_lanes, &format!("{side}-lane-count"))
            .filter(|count| *count > 0)?;
        let listed: HashSet<String> = lanes
            .iter()
            .filter(|lane| {
                let lane_direction = direction(util::text(lane, "direction").as_deref());
                lane_direction == side_direction || lane_direction == Direction::Both
            })
            .filter_map(|lane| util::text(lane, "lane-id"))
            .collect();
        (i64::try_from(listed.len()).is_ok_and(|listed| listed >= count)).then_some(side_direction)
    };
    match (closed("increasing"), closed("decreasing")) {
        (Some(one), Some(other)) if one != other => Direction::Both,
        (Some(one), _) | (None, Some(one)) => one,
        (None, None) => Direction::Unknown,
    }
}

/// The ramps an incident's off-highway lanes list as `off-ramp` or `on-ramp`, each once,
/// in the order first listed: see the module documentation.
fn listed_ramps(incident: &Record) -> Vec<Ramp> {
    let mut ramps: Vec<Ramp> = Vec::new();
    let lanes = util::object(incident, "off-hwy-lanes")
        .and_then(|off_highway| off_highway.get("affected-lanes"))
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Value::as_object);
    for lane in lanes {
        let kind = match util::text(lane, "lane-type").as_deref() {
            Some("off-ramp") => RampKind::OffRamp,
            Some("on-ramp") => RampKind::OnRamp,
            _ => continue,
        };
        let ramp = Ramp {
            kind,
            direction: direction(util::text(lane, "direction").as_deref()),
        };
        if !ramps.contains(&ramp) {
            ramps.push(ramp);
        }
    }
    ramps
}

/// What an incident means in common terms: see [`classify`].
#[derive(Debug, PartialEq)]
struct Classified {
    category: EventCategory,
    /// What it does to the highway.
    effect: RoadEffect,
    /// The direction it does it in: the incident's, unless a closure says otherwise.
    direction: Direction,
    closed_ramps: Vec<Ramp>,
}

/// An incident's category in common terms, what it does to the highway and its ramps,
/// and the direction it does it in (`direction`, the incident's, unless a closure says
/// otherwise).
fn classify(incident: &Record, direction: Direction) -> Classified {
    let impact_id = util::text(incident, "impact-id")
        .or_else(|| util::integer(incident, "impact-id").map(|id| id.to_string()));
    let impact = util::text(incident, "impact-desc").map(|impact| impact.to_ascii_lowercase());
    let closure = match (impact_id.as_deref(), impact.as_deref()) {
        (Some("5"), Some("seasonal closure")) => Some(RoadEffect::Closed),
        (Some("4"), Some("closure")) => Some(RoadEffect::ClosedAtStart),
        _ => None,
    };
    if let Some(effect) = closure {
        // Only a `Closure` closes the ramps it lists; see the module documentation.
        let closed_ramps = if effect == RoadEffect::ClosedAtStart {
            listed_ramps(incident)
        } else {
            Vec::new()
        };
        // A closure closes the highway only where it lists every through lane
        // (a ramp closure lists none); see the module documentation.
        let (effect, direction) = if effect == RoadEffect::ClosedAtStart {
            match fully_closed_direction(incident) {
                Direction::Unknown => (RoadEffect::None, direction),
                closed => (effect, closed),
            }
        } else {
            (effect, direction)
        };
        // A closure in a direction nobody stated can't be put on either carriageway.
        let effect = if direction == Direction::Unknown {
            RoadEffect::None
        } else {
            effect
        };
        return Classified {
            category: EventCategory::Closure,
            effect,
            direction,
            closed_ramps,
        };
    }
    // ODOT's event types ("Metadata: All Incidents"). Of road work's subtypes,
    // 330 is "Road Maintenance Operations".
    let category = match util::text(incident, "event-type-id").as_deref() {
        Some("RW") if util::text(incident, "event-subtype-id").as_deref() == Some("330") => {
            EventCategory::Maintenance
        }
        Some("RW") => EventCategory::Construction,
        Some("VH" | "OB") => EventCategory::Incident,
        Some("WT") => EventCategory::Weather,
        _ => EventCategory::Other,
    };
    Classified {
        category,
        effect: RoadEffect::None,
        direction,
        closed_ramps: Vec::new(),
    }
}

/// One end of an incident. `prefix` is `start` or `end`.
fn incident_location(
    location: &Record,
    end: &Record,
    prefix: &str,
    direction: Direction,
) -> RoadLocation {
    let (lat, lon) = position(
        util::number(end, &format!("{prefix}-lat")),
        util::number(end, &format!("{prefix}-long")),
    );
    RoadLocation {
        road: util::text(location, "route-id"),
        direction,
        milepost: util::number(end, &format!("{prefix}-milepost")),
        lat,
        lon,
        description: util::text(end, "location-desc"),
    }
}

/// The radius of Web Mercator's sphere, in meters.
const MERCATOR_RADIUS: f64 = 6_378_137.0;
/// Half the side of Web Mercator's square, in meters: where longitude is 180°.
const MERCATOR_EXTENT: f64 = MERCATOR_RADIUS * core::f64::consts::PI;

/// A Web Mercator (EPSG:3857) point as `[lon, lat]` in WGS84 degrees, rounded to a millionth
/// (a tenth of a meter). `None` for a point outside the projection's square.
fn from_mercator(x: f64, y: f64) -> Option<[f64; 2]> {
    let within = |meters: f64| meters.is_finite() && meters.abs() <= MERCATOR_EXTENT;
    if !within(x) || !within(y) {
        return None;
    }
    let lon = (x / MERCATOR_RADIUS).to_degrees();
    let lat =
        (2.0 * (y / MERCATOR_RADIUS).exp().atan() - core::f64::consts::FRAC_PI_2).to_degrees();
    let round = |degrees: f64| (degrees * 1e6).round() / 1e6;
    Some([round(lon), round(lat)])
}

/// The points of a WKT `LINESTRING` in Web Mercator, as `[lon, lat]` in WGS84 degrees.
/// `None` unless it is a line of two or more readable points, all within the projection.
fn line(wkt: &str) -> Option<Vec<[f64; 2]>> {
    let wkt = wkt.trim();
    let points = wkt
        .get(.."LINESTRING".len())
        .filter(|kind| kind.eq_ignore_ascii_case("LINESTRING"))
        .and_then(|kind| wkt.get(kind.len()..))?
        .trim_start()
        .strip_prefix('(')?
        .strip_suffix(')')?;
    let line = points
        .split(',')
        .map(|point| {
            let mut ordinates = point.split_ascii_whitespace().map(str::parse::<f64>);
            match (ordinates.next(), ordinates.next(), ordinates.next()) {
                (Some(Ok(x)), Some(Ok(y)), None) => from_mercator(x, y),
                _ => None,
            }
        })
        .collect::<Option<Vec<_>>>()?;
    (line.len() >= 2).then_some(line)
}

fn parse_incidents(data: InputBody<'_>) -> Result<Parsed, ParseError> {
    let response = util::json(data.body, "the incidents response")?;
    let incidents = list(&response, "incidents", "the incidents response")?;
    let mut document = Document::new(NAME, INCIDENTS, data.fetched_at);
    let mut dropped = Tally::default();
    let mut skipped = Tally::default();
    let mut seen = HashSet::with_capacity(incidents.len());
    for incident in incidents {
        let Some(id) = incident_id(incident) else {
            dropped.add("no_id");
            continue;
        };
        if seen.contains(&id) {
            dropped.add("duplicate_id");
            continue;
        }
        let Some((location, start)) = util::object(incident, "location")
            .and_then(|location| Some((location, util::object(location, "start-location")?)))
        else {
            dropped.add("no_location");
            continue;
        };
        match is_active(incident) {
            Some(true) => {}
            Some(false) => {
                skipped.add("inactive");
                continue;
            }
            None => {
                dropped.add("no_active_flag");
                continue;
            }
        }
        seen.insert(id.clone());
        let Classified {
            category,
            effect,
            direction,
            closed_ramps,
        } = classify(incident, incident_direction(incident, location));
        // ODOT writes an incident at a point with an empty end location.
        let end = util::object(location, "end-location")
            .map(|end| incident_location(location, end, "end", direction))
            .filter(|end| end.lat.is_some() || end.milepost.is_some());
        let provider_category = match (
            util::text(incident, "event-type-id"),
            util::text(incident, "event-subtype-id"),
        ) {
            (Some(kind), Some(subtype)) => Some(format!("{kind}/{subtype}")),
            (kind, _) => kind,
        };
        document.events.push(Event {
            id,
            category,
            provider_category,
            effect,
            closed_ramps,
            priority: util::text(incident, "impact-desc"),
            start: incident_location(location, start, "start", direction),
            end,
            starts_at: None,
            ends_at: None,
            updated_at: time(incident, "update-time"),
            headline: util::text(incident, "headline"),
            description: util::text(incident, "comments"),
            geometry: match util::text(location, "geometry-wkt-line").map(|wkt| line(&wkt)) {
                Some(Some(line)) => Some(line),
                Some(None) => {
                    dropped.add("bad_geometry");
                    None
                }
                None => None,
            },
        });
    }
    Ok(Parsed {
        document,
        dropped,
        skipped,
    })
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    const FETCHED_AT: i64 = 1_800_000_000;
    const INVENTORY_FETCHED_AT: i64 = 1_799_990_000;

    fn provider() -> Odot {
        Odot::new("not-a-real-key".to_owned())
    }

    fn fixture(name: &str) -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/odot")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    fn detectors(data: &[u8], inventory: &[u8]) -> Result<Parsed, ParseError> {
        provider().parse(
            DETECTORS,
            &[
                InputBody {
                    name: INVENTORY,
                    body: inventory,
                    fetched_at: INVENTORY_FETCHED_AT,
                },
                InputBody {
                    name: DATA,
                    body: data,
                    fetched_at: FETCHED_AT,
                },
            ],
        )
    }

    fn incidents(data: &[u8]) -> Result<Parsed, ParseError> {
        provider().parse(
            INCIDENTS,
            &[InputBody {
                name: DATA,
                body: data,
                fetched_at: FETCHED_AT,
            }],
        )
    }

    fn inventory(stations: &[(i64, &str)]) -> Vec<u8> {
        let list: Vec<Value> = stations
            .iter()
            .map(|(id, direction)| {
                json!({
                    "location": {"highway-name": "OR-900", "location-name": "Example Rd",
                        "location-id": id, "latitude": 45.5, "longitude": -122.5,
                        "milepoint": 3.5, "highway-direction": direction},
                    "detector-station": {"station-id": id, "roadway-detector-list": []},
                })
            })
            .collect();
        json!({"traffic-detector-list": list})
            .to_string()
            .into_bytes()
    }

    const T0: &str = "2027-01-15T00:00:00-08:00";
    const T1: &str = "2027-01-15T00:00:20-08:00";

    /// station, detector, lane, time, count, reliability, mph
    fn roadway(rows: &[(i64, i64, i64, &str, i64, i64, i64)]) -> Vec<u8> {
        let items: Vec<Value> = rows
            .iter()
            .map(|(station, detector, lane, time, count, reliability, mph)| {
                json!({"detector-list": {"detector-data-detail": {
                    "station-id": station, "detector-id": detector, "lane": lane,
                    "detection-time-stamp": time, "vehicle-count": count,
                    "vehicle-occupancy": 5, "detector-reliability": reliability,
                    "vehicle-speed": mph,
                }}})
            })
            .collect();
        json!({"detector-data-items": items})
            .to_string()
            .into_bytes()
    }

    fn speeds(parsed: &Parsed) -> Vec<(&str, Option<f64>)> {
        parsed
            .document
            .readings
            .iter()
            .map(|reading| (reading.id.as_str(), reading.speed_kph))
            .collect()
    }

    #[test]
    fn requests_carry_the_key_in_a_header_only() {
        let odot = Odot::new("s3cret".to_owned());
        for (feed, input, url) in [
            (
                DETECTORS,
                DATA,
                "https://api.odot.state.or.us/tripcheck/TrafficDetector/Roadway",
            ),
            (
                DETECTORS,
                INVENTORY,
                "https://api.odot.state.or.us/tripcheck/TrafficDetector/Inventory",
            ),
            (
                INCIDENTS,
                DATA,
                "https://api.odot.state.or.us/tripcheck/Incidents",
            ),
        ] {
            let request = odot.request(feed, input).expect("a request");
            assert_eq!(request.url, url);
            assert!(
                request
                    .headers
                    .contains(&("Ocp-Apim-Subscription-Key", "s3cret".to_owned()))
            );
            assert!(
                request
                    .headers
                    .contains(&("Accept", "application/json".to_owned()))
            );
        }
        assert_eq!(
            odot.request(INCIDENTS, INVENTORY),
            Err(ParseError::UnknownInput("inventory".to_owned()))
        );
    }

    #[test]
    fn detectors_fixture() {
        let parsed =
            detectors(&fixture("roadway.json"), &fixture("inventory.json")).expect("a document");
        insta::assert_json_snapshot!(parsed.document);
        assert_eq!(
            parsed.dropped.to_string(),
            "bad_reading:1,duplicate_id:1,no_id:1,no_location:1,no_station_id:1,no_time:1,\
             unknown_station:1"
        );
        assert!(parsed.skipped.is_empty());
    }

    #[test]
    fn incidents_fixture() {
        let parsed = incidents(&fixture("incidents.json")).expect("a document");
        insta::assert_json_snapshot!(parsed.document);
        assert_eq!(
            parsed.dropped.to_string(),
            "bad_geometry:1,duplicate_id:1,no_active_flag:1,no_id:1,no_location:1"
        );
        assert_eq!(parsed.skipped.to_string(), "inactive:1");
    }

    #[test]
    fn documents_round_trip_through_their_json() {
        let documents = [
            detectors(&fixture("roadway.json"), &fixture("inventory.json")),
            incidents(&fixture("incidents.json")),
        ];
        for parsed in documents {
            let document = parsed.expect("a document").document;
            let bytes = serde_json::to_vec(&document).expect("JSON");
            assert_eq!(Document::from_json(&bytes), Ok(document));
        }
    }

    #[test]
    fn a_station_speed_is_the_count_weighted_mean_of_its_through_lanes() {
        let parsed = detectors(
            &roadway(&[
                (1, 11, 1, T1, 6, 100, 50),
                (1, 12, 2, T1, 2, 100, 70),
                // An auxiliary lane, an unreliable lane, an empty lane with a stale speed,
                // and a lane that counted vehicles at no speed: none of them counts.
                (1, 13, 9, T1, 9, 100, 20),
                (1, 14, 3, T1, 9, 0, 20),
                (1, 15, 4, T1, 0, 100, 116),
                (1, 16, 5, T1, 3, 100, 0),
                (1, 17, 0, T1, 9, 100, 20),
                (1, 18, 8, T1, 9, 100, 20),
            ]),
            &inventory(&[(1, "N")]),
        )
        .expect("a document");
        // (6 × 50 + 2 × 70) / 8 = 55 mph.
        assert_eq!(speeds(&parsed), vec![("1", Some(88.5))]);
        let reading = &parsed.document.readings[0];
        assert_eq!(reading.observed_at, Some(1_800_000_020));
        assert_eq!(reading.level, None);
        assert_eq!(parsed.document.fetched_at, FETCHED_AT);
        assert!(parsed.dropped.is_empty());
    }

    #[test]
    fn only_the_latest_period_counts_and_repeated_rows_count_once() {
        let parsed = detectors(
            &roadway(&[
                (1, 11, 1, T1, 4, 100, 30),
                (1, 11, 1, T0, 9, 100, 60),
                (1, 11, 1, T1, 4, 100, 30),
                (1, 12, 2, T0, 9, 100, 60),
                // Station 2's newer period comes after its older one.
                (2, 21, 1, T0, 9, 100, 60),
                (2, 21, 1, T1, 1, 100, 10),
            ]),
            &inventory(&[(1, "N"), (2, "S")]),
        )
        .expect("a document");
        assert_eq!(speeds(&parsed), vec![("1", Some(48.3)), ("2", Some(16.1))]);
        assert!(
            parsed
                .document
                .readings
                .iter()
                .all(|r| r.observed_at == Some(1_800_000_020))
        );
    }

    #[test]
    fn silent_stations_are_listed_without_a_speed() {
        let parsed = detectors(
            &roadway(&[(1, 11, 1, T1, 0, 0, 0), (3, 31, 1, T1, 5, 100, 60)]),
            &inventory(&[(1, "N"), (2, "S"), (3, "E")]),
        )
        .expect("a document");
        assert_eq!(
            speeds(&parsed),
            vec![("1", None), ("2", None), ("3", Some(96.6))]
        );
        // Station 1 reported, with nothing usable; station 2 did not report at all.
        assert_eq!(parsed.document.readings[0].observed_at, Some(1_800_000_020));
        assert_eq!(parsed.document.readings[1].observed_at, None);
    }

    #[test]
    fn inventory_placeholders_are_none() {
        let body = json!({"traffic-detector-list": [
            {"location": {"highway-name": "Construction", "location-name": "A Near Side",
                "latitude": -1.0, "longitude": -1.0, "milepoint": 0.0, "highway-direction": "Z"},
             "detector-station": {"station-id": 1}},
            {"location": {"highway-name": "R9 Example", "location-name": "Example EB",
                "latitude": 44.5, "longitude": -121.5, "milepoint": 21.25,
                "highway-direction": "DR"},
             "detector-station": {"station-id": 2}},
            {"location": {"highway-name": "R9 Example", "latitude": 0, "longitude": 0,
                "highway-direction": "J"},
             "detector-station": {"station-id": 3}},
        ]})
        .to_string();
        let parsed = detectors(&roadway(&[(2, 21, 1, T1, 5, 100, 60)]), body.as_bytes())
            .expect("a document");
        let locations: Vec<_> = parsed
            .document
            .readings
            .iter()
            .map(|r| &r.location)
            .collect();
        assert_eq!(
            (locations[0].lat, locations[0].lon, locations[0].milepost),
            (None, None, None)
        );
        assert_eq!(locations[1].lat, Some(44.5));
        assert_eq!(locations[1].milepost, Some(21.25));
        assert_eq!((locations[2].lat, locations[2].milepost), (None, None));
        assert!(
            locations
                .iter()
                .all(|location| location.direction == Direction::Unknown)
        );
    }

    #[test]
    fn detector_envelopes_must_be_the_operations() {
        let good_inventory = inventory(&[(1, "N")]);
        let good_data = roadway(&[(1, 11, 1, T1, 5, 100, 60)]);
        assert!(detectors(&good_data, &good_inventory).is_ok());
        for bad in [
            &b"<html>"[..],
            b"[]",
            b"{}",
            b"{\"statusCode\": 401, \"message\": \"Access denied\"}",
            b"{\"detector-data-items\": {}, \"traffic-detector-list\": {}}",
            b"{\"detector-data-items\": [1], \"traffic-detector-list\": [1]}",
            // Well-formed and empty: both always have hundreds of records.
            b"{\"detector-data-items\": [], \"traffic-detector-list\": []}",
        ] {
            assert!(matches!(
                detectors(bad, &good_inventory),
                Err(ParseError::Malformed(_))
            ));
            assert!(matches!(
                detectors(&good_data, bad),
                Err(ParseError::Malformed(_))
            ));
        }
        // Rows only for stations the inventory doesn't know: the two don't belong together.
        let error = detectors(&roadway(&[(9, 91, 1, T1, 5, 100, 60)]), &good_inventory)
            .expect_err("no document");
        assert!(error.to_string().contains("unknown_station:1"), "{error}");
    }

    #[test]
    fn each_input_is_checked_alone_as_far_as_it_can_be() {
        let odot = provider();
        let input = |name, body| InputBody {
            name,
            body,
            fetched_at: FETCHED_AT,
        };
        let good_inventory = inventory(&[(1, "N")]);
        let good_data = roadway(&[(1, 11, 1, T1, 5, 100, 60)]);
        assert_eq!(
            odot.check(DETECTORS, input(INVENTORY, &good_inventory)),
            Ok(())
        );
        assert_eq!(odot.check(DETECTORS, input(DATA, &good_data)), Ok(()));
        // Data for a station the inventory doesn't list can't be judged without the inventory.
        let unknown_station = roadway(&[(9, 91, 1, T1, 5, 100, 60)]);
        assert_eq!(odot.check(DETECTORS, input(DATA, &unknown_station)), Ok(()));
        // Data whose every row is unreadable is the data's own fault.
        let unreadable = json!({"detector-data-items": [{"detector-list": {"detector-data-detail":
                {"station-id": 1, "detector-id": 11}}}]})
        .to_string();
        let error = odot
            .check(DETECTORS, input(DATA, unreadable.as_bytes()))
            .expect_err("no readable row");
        assert!(error.to_string().contains("1 rows"), "{error}");
        let incidents_body = fixture("incidents.json");
        assert_eq!(odot.check(INCIDENTS, input(DATA, &incidents_body)), Ok(()));
        for bad in [
            &b"<html>"[..],
            b"[]",
            b"{}",
            b"{\"statusCode\": 401, \"message\": \"Access denied\"}",
            b"{\"detector-data-items\": {}, \"traffic-detector-list\": {}}",
            b"{\"detector-data-items\": [1], \"traffic-detector-list\": [1]}",
            b"{\"detector-data-items\": [], \"traffic-detector-list\": []}",
        ] {
            for name in [INVENTORY, DATA] {
                assert!(
                    matches!(
                        odot.check(DETECTORS, input(name, bad)),
                        Err(ParseError::Malformed(_))
                    ),
                    "{name}: {}",
                    String::from_utf8_lossy(bad)
                );
            }
        }
        // An inventory of stations that can't be used is no inventory.
        let unusable =
            json!({"traffic-detector-list": [{"detector-station": {"station-id": 1}}]}).to_string();
        let error = odot
            .check(DETECTORS, input(INVENTORY, unusable.as_bytes()))
            .expect_err("no usable station");
        assert!(error.to_string().contains("no_location:1"), "{error}");
        assert_eq!(
            odot.check(INCIDENTS, input(INVENTORY, &good_inventory)),
            Err(ParseError::UnknownInput("inventory".to_owned()))
        );
        assert_eq!(
            odot.check("weather", input(DATA, &good_data)),
            Err(ParseError::UnknownFeed("weather".to_owned()))
        );
    }

    #[test]
    fn detectors_need_both_inputs() {
        let data = roadway(&[(1, 11, 1, T1, 5, 100, 60)]);
        let only_data = [InputBody {
            name: DATA,
            body: &data,
            fetched_at: FETCHED_AT,
        }];
        assert_eq!(
            provider().parse(DETECTORS, &only_data).map(|_| ()),
            Err(ParseError::UnknownInput("inventory".to_owned()))
        );
    }

    #[test]
    fn rows_may_be_lists_as_the_schema_allows() {
        let detail = |detector: i64, mph: i64| {
            json!({"station-id": 1, "detector-id": detector, "lane": 1,
                "detection-time-stamp": T1, "vehicle-count": 1, "vehicle-occupancy": 1,
                "detector-reliability": 100, "vehicle-speed": mph})
        };
        let body = json!({"detector-data-items": [
            {"detector-list": [{"detector-data-detail": [detail(11, 40), detail(12, 60)]}]},
            {"detector-list": {"detector-data-detail": detail(13, 80)}},
            {"detector-list": null},
            {},
        ]})
        .to_string();
        let parsed = detectors(body.as_bytes(), &inventory(&[(1, "N")])).expect("a document");
        assert_eq!(speeds(&parsed), vec![("1", Some(96.6))]);
    }

    /// An incident whose travel lanes list a whole lane for each of `lanes` (a direction),
    /// on a highway of one lane each way, northbound and southbound.
    fn incident(id: &str, impact: (&str, &str), direction: &str, lanes: &[&str]) -> Value {
        let lanes: Vec<Value> = lanes
            .iter()
            .map(|direction| json!({"lane-id": "A", "lane-type": "lane", "direction": direction}))
            .collect();
        let mut incident = incident_with_lanes(id, impact, direction, &json!([]));
        incident["travel-lanes"] = json!({
            "increasing-direction": "NB", "increasing-lane-count": 1,
            "decreasing-direction": "SB", "decreasing-lane-count": 1,
            "lane-edge-reference": "left", "affected-lanes": lanes,
        });
        incident
    }

    /// An incident with the given `travel-lanes` object.
    fn incident_with_lanes(
        id: &str,
        impact: (&str, &str),
        direction: &str,
        travel_lanes: &Value,
    ) -> Value {
        json!({
            "incident-id": id, "event-id": "27T000001", "event-type-id": "OB",
            "event-subtype-id": "270", "update-time": "2027-01-14T15:03:59-08:00",
            "create-time": "2027-01-12T02:22:17.5-08:00", "is-active": "true",
            "impact-id": impact.0, "impact-desc": impact.1,
            "headline": "The highway is closed. Use an alternate route.", "comments": "",
            "location": {"location-name": "EXAMPLE", "route-id": "OR900", "hwy-id": "900",
                "direction": direction, "geometry-wkt-line": "",
                "start-location": {"location-desc": "ORE900, 10 miles North of Example",
                    "start-lat": 44.75, "start-long": -123.5, "start-milepost": 14.25},
                "end-location": {"location-desc": "ORE900, 9 miles North of Example",
                    "end-lat": 44.625, "end-long": -123.5, "end-milepost": 15.5}},
            "travel-lanes": travel_lanes,
            "off-hwy-lanes": {"affected-lanes": []},
            "schedule": {"project-schedule": {}},
        })
    }

    fn one_event(incident: &Value) -> Event {
        let body = json!({"incidents": [incident]}).to_string();
        incidents(body.as_bytes())
            .expect("a document")
            .document
            .events
            .remove(0)
    }

    #[test]
    fn only_the_two_closure_impacts_close_a_road() {
        let effect = |impact: (&str, &str)| {
            let event = one_event(&incident("1", impact, "NB", &["NB"]));
            assert_eq!(
                event.priority.as_deref(),
                Some(impact.1).filter(|desc| !desc.is_empty())
            );
            (event.category, event.effect)
        };
        assert_eq!(
            effect(("5", "Seasonal Closure")),
            (EventCategory::Closure, RoadEffect::Closed)
        );
        assert_eq!(
            effect(("4", "Closure")),
            (EventCategory::Closure, RoadEffect::ClosedAtStart)
        );
        assert_eq!(
            effect(("4", "closure")),
            (EventCategory::Closure, RoadEffect::ClosedAtStart)
        );
        // The id and the description must agree, and nothing else closes anything,
        // whatever the headline says.
        for impact in [
            ("4", "Seasonal Closure"),
            ("5", "Closure"),
            ("4", "No to Minimum Delay"),
            ("9", "Closure"),
            ("", "Closure"),
            ("4", ""),
            ("0", "Informational Only"),
            ("1", "Estimated delay under 20 minutes"),
            ("6", "Unconfirmed"),
            ("7", "No to Minimum Delay"),
        ] {
            assert_eq!(
                effect(impact),
                (EventCategory::Incident, RoadEffect::None),
                "{impact:?}"
            );
        }
    }

    #[test]
    fn a_closure_needs_a_direction() {
        let closed = |direction: &str, lanes: &[&str]| {
            let event = one_event(&incident("1", ("4", "Closure"), direction, lanes));
            assert_eq!(event.category, EventCategory::Closure);
            assert_eq!(
                event.end.as_ref().map(|end| end.direction),
                Some(event.start.direction)
            );
            (event.start.direction, event.effect)
        };
        assert_eq!(
            closed("SB", &["SB"]),
            (Direction::Southbound, RoadEffect::ClosedAtStart)
        );
        assert_eq!(
            closed("", &["SB"]),
            (Direction::Southbound, RoadEffect::ClosedAtStart)
        );
        // The closed lanes, not the location, say which way the road is closed.
        assert_eq!(
            closed("SB", &["NB", "SB"]),
            (Direction::Both, RoadEffect::ClosedAtStart)
        );
        assert_eq!(
            closed("NB", &["SB"]),
            (Direction::Southbound, RoadEffect::ClosedAtStart)
        );
        assert_eq!(
            closed("", &["BTH"]),
            (Direction::Both, RoadEffect::ClosedAtStart)
        );
        // No closed lane: nothing is closed, whatever the location says.
        assert_eq!(closed("SB", &[]), (Direction::Southbound, RoadEffect::None));
        assert_eq!(closed("", &[]), (Direction::Unknown, RoadEffect::None));
        assert_eq!(closed("", &["??"]), (Direction::Unknown, RoadEffect::None));
    }

    #[test]
    fn a_closure_closes_the_highway_only_where_it_lists_every_through_lane() {
        let closure = |direction: &str, lanes: Value, off_highway: Value| {
            let mut incident = incident_with_lanes(
                "1",
                ("4", "Closure"),
                direction,
                &json!({
                    "decreasing-direction": "SB", "decreasing-lane-count": 2,
                    "increasing-direction": "NB", "increasing-lane-count": 2,
                    "lane-edge-reference": "left", "affected-lanes": lanes,
                }),
            );
            incident["off-hwy-lanes"] = json!({ "affected-lanes": off_highway });
            let event = one_event(&incident);
            assert_eq!(event.category, EventCategory::Closure);
            (event.start.direction, event.effect)
        };
        let lane = |id: &str, kind: &str, direction: &str| json!({"lane-id": id, "lane-type": kind, "direction": direction});
        // A ramp closed (an exit, say): the highway is open (and the ramp is closed: see
        // `a_closure_closes_the_ramps_it_lists_by_type`).
        assert_eq!(
            closure("SB", json!([]), json!([lane("OF", "off-ramp", "SB")])),
            (Direction::Southbound, RoadEffect::None)
        );
        assert_eq!(
            closure("SB", json!([]), json!([lane("ON", "on-ramp", "SB")])),
            (Direction::Southbound, RoadEffect::None)
        );
        // Both lanes of a direction: closed that way.
        assert_eq!(
            closure(
                "",
                json!([
                    lane("A", "left-lane", "SB"),
                    lane("B", "right-lane", "SB"),
                    lane("M", "median", "SB"),
                    lane("S", "shoulder", "SB"),
                ]),
                json!([])
            ),
            (Direction::Southbound, RoadEffect::ClosedAtStart)
        );
        // One lane of two, or only the median and shoulder: a lane closure, not a closure.
        assert_eq!(
            closure("", json!([lane("B", "right-lane", "SB")]), json!([])),
            (Direction::Southbound, RoadEffect::None)
        );
        assert_eq!(
            closure(
                "",
                json!([lane("M", "median", "SB"), lane("S", "shoulder", "SB")]),
                json!([])
            ),
            (Direction::Southbound, RoadEffect::None)
        );
        // The same lane listed twice is one lane.
        assert_eq!(
            closure(
                "",
                json!([lane("A", "lane", "NB"), lane("A", "lane", "NB")]),
                json!([])
            ),
            (Direction::Northbound, RoadEffect::None)
        );
        // Every lane both ways.
        assert_eq!(
            closure(
                "",
                json!([
                    lane("A", "left-lane", "NB"),
                    lane("B", "right-lane", "NB"),
                    lane("A", "left-lane", "SB"),
                    lane("B", "right-lane", "SB"),
                ]),
                json!([])
            ),
            (Direction::Both, RoadEffect::ClosedAtStart)
        );
        // A lane count that isn't given (or is zero) closes nothing that way.
        let mut incident = incident_with_lanes(
            "1",
            ("4", "Closure"),
            "",
            &json!({
                "decreasing-direction": "SB", "increasing-direction": "NB",
                "increasing-lane-count": 0,
                "affected-lanes": [lane("A", "lane", "SB"), lane("A", "lane", "NB")],
            }),
        );
        incident["off-hwy-lanes"] = json!({ "affected-lanes": [] });
        assert_eq!(one_event(&incident).effect, RoadEffect::None);
        // A seasonal closure keeps its direction, lanes or none.
        let seasonal = one_event(&incident_with_lanes(
            "1",
            ("5", "Seasonal Closure"),
            "EB",
            &json!({}),
        ));
        assert_eq!(
            (seasonal.start.direction, seasonal.effect),
            (Direction::Eastbound, RoadEffect::Closed)
        );
    }

    /// An affected lane, as ODOT lists one.
    fn lane(id: &str, kind: &str, direction: &str) -> Value {
        json!({"lane-id": id, "lane-type": kind, "direction": direction})
    }

    /// The event of an incident southbound on a highway of two lanes each way,
    /// with the given impact, affected travel lanes, and affected off-highway lanes.
    fn ramp_event(impact: (&str, &str), lanes: &Value, off_highway: &Value) -> Event {
        let mut incident = incident_with_lanes(
            "1",
            impact,
            "SB",
            &json!({
                "decreasing-direction": "SB", "decreasing-lane-count": 2,
                "increasing-direction": "NB", "increasing-lane-count": 2,
                "lane-edge-reference": "left", "affected-lanes": lanes,
            }),
        );
        incident["off-hwy-lanes"] = json!({ "affected-lanes": off_highway });
        one_event(&incident)
    }

    fn ramp(kind: RampKind, direction: Direction) -> Ramp {
        Ramp { kind, direction }
    }

    #[test]
    fn a_closure_closes_the_ramps_it_lists_by_type() {
        let closure = |off_highway: Value| ramp_event(("4", "Closure"), &json!([]), &off_highway);

        // An exit, and an entrance: the ramp is closed, the highway isn't.
        let exit = closure(json!([lane("OF", "off-ramp", "SB")]));
        assert_eq!(
            (exit.category, exit.effect, exit.start.direction),
            (
                EventCategory::Closure,
                RoadEffect::None,
                Direction::Southbound
            )
        );
        assert_eq!(
            exit.closed_ramps,
            [ramp(RampKind::OffRamp, Direction::Southbound)]
        );
        assert_eq!(
            closure(json!([lane("ON", "on-ramp", "SB")])).closed_ramps,
            [ramp(RampKind::OnRamp, Direction::Southbound)]
        );
        // The lane's own direction, not the location's.
        assert_eq!(
            closure(json!([lane("ON", "on-ramp", "nb")])).closed_ramps,
            [ramp(RampKind::OnRamp, Direction::Northbound)]
        );
        // Each kind and direction once, in the order listed; a direction that can't be read is
        // carried as unknown (the conflator places no such ramp), and `BTH` as both.
        assert_eq!(
            closure(json!([
                lane("ON", "on-ramp", "SB"),
                lane("OF", "off-ramp", "NB"),
                lane("ON2", "on-ramp", "SB"),
                lane("OF", "off-ramp", "SB"),
                lane("ON", "on-ramp", ""),
                lane("ON", "on-ramp", "BTH"),
            ]))
            .closed_ramps,
            [
                ramp(RampKind::OnRamp, Direction::Southbound),
                ramp(RampKind::OffRamp, Direction::Northbound),
                ramp(RampKind::OffRamp, Direction::Southbound),
                ramp(RampKind::OnRamp, Direction::Unknown),
                ramp(RampKind::OnRamp, Direction::Both),
            ]
        );
        let mut incident = incident_with_lanes("1", ("4", "Closure"), "SB", &json!({}));
        incident["off-hwy-lanes"] =
            json!({"affected-lanes": [{"lane-id": "OF", "lane-type": "off-ramp"}]});
        assert_eq!(
            one_event(&incident).closed_ramps,
            [ramp(RampKind::OffRamp, Direction::Unknown)]
        );
        // Other off-highway lanes, and ramp types spelled otherwise, close nothing.
        assert_eq!(closure(json!([])).closed_ramps, []);
        let none = closure(json!([
            lane("RA", "rest-area", "SB"),
            lane("FR", "frontage-road", "SB"),
            lane("OF", "Off-Ramp", "SB"),
            lane("OF", "ramp", "SB"),
            json!("off-ramp"),
        ]));
        assert_eq!(none.closed_ramps, []);
        // A ramp closure that lists no lane at all closes nothing, whatever its headline.
        let mut incident = incident_with_lanes("1", ("4", "Closure"), "SB", &json!({}));
        incident["headline"] = json!("The on ramp is closed SB. Use an alternate route.");
        incident.as_object_mut().unwrap().remove("off-hwy-lanes");
        let unlisted = one_event(&incident);
        assert_eq!(
            (unlisted.effect, unlisted.closed_ramps.as_slice()),
            (RoadEffect::None, [].as_slice())
        );
    }

    #[test]
    fn only_a_closure_closes_ramps_and_it_may_close_the_highway_too() {
        // Every through lane and the exit: the highway and the ramp are both closed.
        let both = ramp_event(
            ("4", "Closure"),
            &json!([lane("A", "left-lane", "SB"), lane("B", "right-lane", "SB")]),
            &json!([lane("OF", "off-ramp", "SB")]),
        );
        assert_eq!(
            (both.effect, both.start.direction),
            (RoadEffect::ClosedAtStart, Direction::Southbound)
        );
        assert_eq!(
            both.closed_ramps,
            [ramp(RampKind::OffRamp, Direction::Southbound)]
        );
        // Only a `Closure` closes a ramp: not a seasonal closure, and not an incident of any
        // other impact that lists ramps as affected.
        for impact in [
            ("5", "Seasonal Closure"),
            ("7", "No to Minimum Delay"),
            ("0", "Informational Only"),
            ("4", "Seasonal Closure"),
        ] {
            let listed = ramp_event(impact, &json!([]), &json!([lane("OF", "off-ramp", "SB")]));
            assert_eq!(listed.closed_ramps, [], "{impact:?}");
        }
    }

    #[test]
    fn incident_fields() {
        let mut record = incident("42", ("1", "Estimated delay under 20 minutes"), "", &[]);
        record["comments"] = json!("Slow down.");
        record["event-type-id"] = json!("RW");
        record["event-subtype-id"] = json!("330");
        let event = one_event(&record);
        assert_eq!(event.id, "42");
        assert_eq!(event.category, EventCategory::Maintenance);
        assert_eq!(event.provider_category.as_deref(), Some("RW/330"));
        assert_eq!(event.start.road.as_deref(), Some("OR900"));
        assert_eq!(event.start.milepost, Some(14.25));
        assert_eq!(
            (event.start.lat, event.start.lon),
            (Some(44.75), Some(-123.5))
        );
        assert_eq!(
            event.start.description.as_deref(),
            Some("ORE900, 10 miles North of Example")
        );
        assert_eq!(event.end.as_ref().and_then(|end| end.milepost), Some(15.5));
        assert_eq!((event.starts_at, event.ends_at), (None, None));
        assert_eq!(event.updated_at, Some(1_799_967_839));
        assert_eq!(event.description.as_deref(), Some("Slow down."));

        for (kind, subtype, category) in [
            ("RW", "325", EventCategory::Construction),
            ("VH", "370", EventCategory::Incident),
            ("WT", "430", EventCategory::Weather),
            ("MS", "466", EventCategory::Other),
            ("CN", "30", EventCategory::Other),
        ] {
            record["event-type-id"] = json!(kind);
            record["event-subtype-id"] = json!(subtype);
            assert_eq!(one_event(&record).category, category, "{kind}");
        }
    }

    #[test]
    fn incident_ends() {
        let end = |end: Value| {
            let mut record = incident("1", ("4", "Closure"), "NB", &[]);
            record["location"]["end-location"] = end;
            one_event(&record).end
        };
        assert_eq!(end(json!({})), None);
        assert_eq!(end(Value::Null), None);
        assert_eq!(end(json!({"location-desc": "Somewhere"})), None);
        let milepost_only =
            end(json!({"location-desc": "ORE900", "end-milepost": 16.0})).expect("an end");
        assert_eq!(
            (milepost_only.lat, milepost_only.milepost),
            (None, Some(16.0))
        );
    }

    #[test]
    fn mercator_points_become_degrees() {
        // 45° north, 123° west, by the projection's definition:
        // x = R × λ, y = R × ln(tan(π/4 + φ/2)).
        let x = -MERCATOR_EXTENT * 123.0 / 180.0;
        let y = MERCATOR_RADIUS * (core::f64::consts::PI * 3.0 / 8.0).tan().ln();
        assert!((x - -13_692_297.367_572_65).abs() < 1e-6, "{x}");
        assert!((y - 5_621_521.486_192_066).abs() < 1e-6, "{y}");
        assert_eq!(from_mercator(x, y), Some([-123.0, 45.0]));
        assert_eq!(from_mercator(0.0, 0.0), Some([0.0, 0.0]));
        assert_eq!(
            from_mercator(MERCATOR_EXTENT, -MERCATOR_EXTENT),
            Some([180.0, -85.051_129])
        );
        for (x, y) in [
            (MERCATOR_EXTENT + 1.0, 0.0),
            (0.0, -MERCATOR_EXTENT - 1.0),
            (f64::NAN, 0.0),
            (0.0, f64::INFINITY),
        ] {
            assert_eq!(from_mercator(x, y), None, "{x} {y}");
        }
    }

    #[test]
    fn incident_lines() {
        assert_eq!(
            line("LINESTRING (-13692297.36757265 5621521.486192066, 0 0)"),
            Some(vec![[-123.0, 45.0], [0.0, 0.0]])
        );
        assert_eq!(
            line(" linestring(0 0,1113194.9079327357 0 , 0 0)\n"),
            Some(vec![[0.0, 0.0], [10.0, 0.0], [0.0, 0.0]])
        );
        for bad in [
            "LINESTRING (0 0)",
            "LINESTRING ()",
            "LINESTRING EMPTY",
            "LINESTRING (0 0, 1 1",
            "LINESTRING (0 0, 1)",
            "LINESTRING (0 0, 1 1 1)",
            "LINESTRING (0 0, one 1)",
            "LINESTRING (0 0, 30000000 0)",
            "LINESTRING (0 0, NaN 0)",
            "POINT (0 0)",
            "MULTILINESTRING ((0 0, 1 1))",
            "é",
        ] {
            assert_eq!(line(bad), None, "{bad}");
        }

        let geometry = |wkt: Value| {
            let mut record = incident("1", ("4", "Closure"), "NB", &[]);
            record["location"]["geometry-wkt-line"] = wkt;
            let body = json!({"incidents": [record]}).to_string();
            let mut parsed = incidents(body.as_bytes()).expect("a document");
            // The incident is kept, whatever its line.
            (
                parsed.document.events.remove(0).geometry,
                parsed.dropped.to_string(),
            )
        };
        assert_eq!(
            geometry(json!("LINESTRING (0 0, 1113194.9079327357 0)")),
            (Some(vec![[0.0, 0.0], [10.0, 0.0]]), "-".to_owned())
        );
        assert_eq!(geometry(json!("")), (None, "-".to_owned()));
        assert_eq!(geometry(Value::Null), (None, "-".to_owned()));
        assert_eq!(
            geometry(json!("LINESTRING (0 0)")),
            (None, "bad_geometry:1".to_owned())
        );
    }

    #[test]
    fn inactive_incidents_are_left_out() {
        let mut inactive = incident("1", ("4", "Closure"), "NB", &[]);
        inactive["is-active"] = json!("false");
        let mut boolean = incident("2", ("4", "Closure"), "NB", &[]);
        boolean["is-active"] = json!(true);
        let mut unsaid = incident("3", ("4", "Closure"), "NB", &[]);
        unsaid["is-active"] = json!("maybe");
        let body = json!({"incidents": [inactive, boolean, unsaid]}).to_string();
        let parsed = incidents(body.as_bytes()).expect("a document");
        let ids: Vec<_> = parsed
            .document
            .events
            .iter()
            .map(|e| e.id.as_str())
            .collect();
        assert_eq!(ids, vec!["2"]);
        assert_eq!(parsed.skipped.to_string(), "inactive:1");
        assert_eq!(parsed.dropped.to_string(), "no_active_flag:1");
    }

    #[test]
    fn incident_envelopes() {
        let empty = incidents(b"{\"incidents\": []}").expect("a document");
        assert!(empty.document.events.is_empty());
        assert_eq!(
            (
                empty.document.provider.as_str(),
                empty.document.feed.as_str()
            ),
            ("odot", "incidents")
        );
        for bad in [
            &b"<incidents/>"[..],
            b"[]",
            b"{}",
            b"{\"incidents\": {}}",
            b"{\"incidents\": [1]}",
            b"{\"statusCode\": 429, \"message\": \"Rate limit is exceeded.\"}",
        ] {
            assert!(matches!(incidents(bad), Err(ParseError::Malformed(_))));
        }
    }

    #[test]
    fn times() {
        let at = |text: &str| time(json!({"t": text}).as_object().expect("an object"), "t");
        assert_eq!(at("2027-01-15T00:00:20-08:00"), Some(1_800_000_020));
        assert_eq!(at("2027-01-15T08:00:20Z"), Some(1_800_000_020));
        assert_eq!(at("2027-01-15T08:00:20.2675265Z"), Some(1_800_000_020));
        // A time without a zone is no instant.
        assert_eq!(at("2027-01-15T00:00:20"), None);
        assert_eq!(at(""), None);
    }

    proptest! {
        #[test]
        fn lines_never_panic(wkt in "\\PC{0,64}") {
            let _ = line(&wkt);
        }

        #[test]
        fn parsing_never_panics(
            a in proptest::collection::vec(any::<u8>(), 0..256),
            b in proptest::collection::vec(any::<u8>(), 0..256),
        ) {
            let _ = incidents(&a);
            let _ = detectors(&a, &b);
        }

        #[test]
        fn station_speeds_stay_within_their_lanes(
            lanes in proptest::collection::vec((1i64..=7, 1i64..40, 1i64..120), 1..6),
        ) {
            let rows: Vec<_> = lanes
                .iter()
                .enumerate()
                .map(|(index, (lane, count, mph))| {
                    (1, i64::try_from(index).expect("small"), *lane, T1, *count, 100, *mph)
                })
                .collect();
            let parsed = detectors(&roadway(&rows), &inventory(&[(1, "N")])).expect("a document");
            let speed = parsed.document.readings[0].speed_kph.expect("a speed");
            let mph = |pick: fn(i64, i64) -> i64| {
                let mph = lanes.iter().map(|lane| lane.2).reduce(pick).expect("a lane");
                f64::from(i32::try_from(mph).expect("small")) * KPH_PER_MPH
            };
            prop_assert!(speed >= mph(i64::min) - 0.05 && speed <= mph(i64::max) + 0.05);
        }
    }

    /// The newest real response saved outside the repository whose name starts with `prefix`.
    fn newest(prefix: &str) -> Vec<u8> {
        let directory = std::env::var("ODOT_SAMPLES").expect("ODOT_SAMPLES names a directory");
        let mut paths: Vec<_> = std::fs::read_dir(&directory)
            .expect("a readable directory")
            .map(|entry| entry.expect("an entry").path())
            .filter(|path| {
                path.extension()
                    .is_some_and(|extension| extension == "body")
                    && path
                        .file_name()
                        .and_then(|name| name.to_str())
                        .is_some_and(|name| name.starts_with(prefix))
            })
            .collect();
        paths.sort();
        std::fs::read(paths.last().unwrap_or_else(|| panic!("no {prefix} sample")))
            .expect("a readable sample")
    }

    /// Parses the real responses saved outside the repository, if they are there.
    ///
    /// ```sh
    /// ODOT_SAMPLES=/path/to/samples cargo test -p valinor-live-traffic -- --ignored real_samples
    /// ```
    #[test]
    #[ignore = "needs real ODOT responses, which are not kept in the repository"]
    fn real_samples_detectors() {
        let parsed = detectors(&newest("TDRoadway-"), &newest("TDInventory-")).expect("a document");
        let readings = &parsed.document.readings;
        println!(
            "detectors: stations={} named={} classes={:?} with a speed={} reporting={} \
             without position={} unknown direction={} dropped={} skipped={}",
            readings.len(),
            readings.iter().filter(|r| r.name.is_some()).count(),
            readings
                .iter()
                .filter_map(|r| r.station_class.as_deref())
                .fold(std::collections::BTreeMap::new(), |mut classes, class| {
                    *classes.entry(class).or_insert(0_u32) += 1;
                    classes
                }),
            readings.iter().filter(|r| r.speed_kph.is_some()).count(),
            readings.iter().filter(|r| r.observed_at.is_some()).count(),
            readings.iter().filter(|r| r.location.lat.is_none()).count(),
            readings
                .iter()
                .filter(|r| r.location.direction == Direction::Unknown)
                .count(),
            parsed.dropped,
            parsed.skipped,
        );
        assert!(parsed.dropped.is_empty(), "dropped {}", parsed.dropped);
        assert!(readings.len() > 100);
        assert!(
            readings
                .iter()
                .filter_map(|r| r.speed_kph)
                .all(|kph| kph > 0.0 && kph < 200.0)
        );
    }

    /// As [`real_samples_detectors`], for incidents.
    #[test]
    #[ignore = "needs real ODOT responses, which are not kept in the repository"]
    fn real_samples_incidents() {
        let body = newest("Incidents-2");
        let parsed = incidents(&body).expect("a document");
        let events = &parsed.document.events;
        let effect = |effect| events.iter().filter(|e| e.effect == effect).count();
        println!(
            "incidents: events={} closed={} closed at start={} closure category={} \
             closed ramps={} at a point={} unknown direction={} with a line={} \
             closures with a line={} line points={} dropped={} skipped={}",
            events.len(),
            effect(RoadEffect::Closed),
            effect(RoadEffect::ClosedAtStart),
            events
                .iter()
                .filter(|e| e.category == EventCategory::Closure)
                .count(),
            events.iter().map(|e| e.closed_ramps.len()).sum::<usize>(),
            events.iter().filter(|e| e.end.is_none()).count(),
            events
                .iter()
                .filter(|e| e.start.direction == Direction::Unknown)
                .count(),
            events.iter().filter(|e| e.geometry.is_some()).count(),
            events
                .iter()
                .filter(|e| e.effect != RoadEffect::None && e.geometry.is_some())
                .count(),
            events
                .iter()
                .filter_map(|e| e.geometry.as_ref())
                .map(Vec::len)
                .sum::<usize>(),
            parsed.dropped,
            parsed.skipped,
        );
        assert!(parsed.dropped.is_empty(), "dropped {}", parsed.dropped);
        // Every line is in or near Oregon.
        for event in events {
            let Some(line) = &event.geometry else {
                continue;
            };
            assert!(
                line.iter()
                    .all(|[lon, lat]| (-125.0..-116.0).contains(lon) && (41.5..46.5).contains(lat)),
                "{}",
                event.id
            );
        }
        let given = serde_json::from_slice::<Value>(&body).expect("JSON")["incidents"]
            .as_array()
            .expect("a list")
            .len();
        assert_eq!(
            events.len() + usize::try_from(parsed.skipped.total()).expect("small"),
            given
        );
        assert!(events.iter().all(|e| e.updated_at.is_some()));
    }
}
