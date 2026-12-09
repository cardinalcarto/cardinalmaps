//! WSDOT Traveler Information API.
//!
//! Washington State's department of transportation publishes three feeds this crate uses,
//! each one JSON array fetched with an access code in the query string
//! (<https://wsdot.wa.gov/traffic/api/>):
//!
//! | feed           | kind      | what WSDOT calls it | records (December 2026) |
//! |----------------|-----------|---------------------|-------------------------|
//! | `flow`         | readings  | Traffic Flow        | about 1,500 stations    |
//! | `travel-times` | corridors | Travel Times        | about 160 routes        |
//! | `alerts`       | events    | Highway Alerts      | about 140 alerts        |
//!
//! # What fails a response, and what drops a record
//!
//! A response fails as a whole (so the fetcher leaves the last document in place) when it
//! isn't a JSON array of objects, and, for `flow` and `travel-times`, when no record in it
//! can be used: those feeds always have hundreds of records, so an empty one is an upstream
//! fault and not news. An empty `alerts` response is legitimate: a quiet day.
//!
//! Within a response, a record is dropped, and counted in [`Parsed::dropped`], when:
//!
//! - `no_id`: its id (`FlowDataID`, `TravelTimeID`, `AlertID`) is missing or isn't a whole
//!   number;
//! - `duplicate_id`: an earlier record that was kept has the same id
//!   (ids are unique within a document);
//! - `no_location`: its location object (both of them, for a route) is missing;
//! - `unknown_flow_value`: a flow station's `FlowReadingValue` is missing or isn't one of the
//!   six values WSDOT documents, so what it says about the road is unknown.
//!
//! An alert whose `EventStatus` is given and isn't `Open` is left out, and counted in
//! [`Parsed::skipped`] as `not_open`: it is over.
//!
//! Everything else is tolerated, and becomes `None` or [`Direction::Unknown`]:
//! a missing or unreadable time, name, milepost, or direction,
//! WSDOT's zero placeholders (coordinates of `0, 0`, a travel time or distance of `0`),
//! and coordinates off the globe.
//!
//! # Closures
//!
//! Only an alert's `EventCategory` decides its [`RoadEffect`], compared without regard to case
//! or surrounding spaces: `Pass Closure` is [`RoadEffect::Closed`] between the alert's start
//! and end, `Closure` is [`RoadEffect::ClosedAtStart`], and every other category
//! (`Bridge Closed` and `Ramp Closure` included) is [`RoadEffect::None`].
//! The headline is never read for this.
//! No alert closes a ramp ([`Event::closed_ramps`] is empty): a `Ramp Closure` names neither
//! the ramp nor whether it is an exit or an entrance in any structured field
//! (its locations are milepost points on the highway, like any other alert's).

use core::time::Duration;
use std::collections::HashSet;

use serde_json::Value;

use crate::document::{
    CorridorTime, Direction, Document, Event, EventCategory, FlowLevel, PointReading, RoadEffect,
    RoadLocation,
};
use crate::providers::util::{self, METERS_PER_MILE, Record};
use crate::providers::{
    Feed, FeedInput, FeedKind, InputBody, ParseError, Parsed, Provider, Request, Tally,
};

/// The provider's name in object keys and documents.
pub const NAME: &str = "wsdot";

const FLOW: &str = "flow";
const TRAVEL_TIMES: &str = "travel-times";
const ALERTS: &str = "alerts";
/// Every feed's single input.
const DATA: &str = "data";

const INPUTS: &[FeedInput] = &[FeedInput::every_time(DATA)];

/// WSDOT states no request limit. Its documentation says flow data is
/// "updated every 90 seconds" in most cases, so asking more often buys nothing;
/// nothing is said of the other two, whose intervals are this crate's choice:
/// travel times were seen to change every five minutes, and alerts are small.
const FEEDS: &[Feed] = &[
    Feed {
        name: FLOW,
        kind: FeedKind::Readings,
        interval: Duration::from_secs(90),
        inputs: INPUTS,
    },
    Feed {
        name: TRAVEL_TIMES,
        kind: FeedKind::Corridors,
        interval: Duration::from_secs(120),
        inputs: INPUTS,
    },
    Feed {
        name: ALERTS,
        kind: FeedKind::Events,
        interval: Duration::from_secs(60),
        inputs: INPUTS,
    },
];

const BASE: &str = "https://wsdot.wa.gov/Traffic/api";

/// The WSDOT Traveler Information API.
pub struct Wsdot {
    access_code: String,
}

impl Wsdot {
    /// The API, queried with `access_code` (WSDOT issues one for an email address).
    pub fn new(access_code: String) -> Self {
        Self { access_code }
    }
}

impl Provider for Wsdot {
    fn name(&self) -> &'static str {
        NAME
    }

    fn feeds(&self) -> &'static [Feed] {
        FEEDS
    }

    fn request(&self, feed: &str, input: &str) -> Result<Request, ParseError> {
        let path = match feed {
            FLOW => "TrafficFlow/TrafficFlowREST.svc/GetTrafficFlowsAsJson",
            TRAVEL_TIMES => "TravelTimes/TravelTimesREST.svc/GetTravelTimesAsJson",
            ALERTS => "HighwayAlerts/HighwayAlertsREST.svc/GetAlertsAsJson",
            _ => return Err(ParseError::UnknownFeed(feed.to_owned())),
        };
        if input != DATA {
            return Err(ParseError::UnknownInput(input.to_owned()));
        }
        // The API takes the code only in the query string.
        Ok(Request::get(format!(
            "{BASE}/{path}?AccessCode={}",
            percent_encode(&self.access_code)
        )))
    }

    fn parse(&self, feed: &str, inputs: &[InputBody<'_>]) -> Result<Parsed, ParseError> {
        let parse_records: fn(&[&Record], &mut Document, &mut Tally, &mut Tally) = match feed {
            FLOW => parse_flow,
            TRAVEL_TIMES => parse_travel_times,
            ALERTS => parse_alerts,
            _ => return Err(ParseError::UnknownFeed(feed.to_owned())),
        };
        let input = crate::providers::input(inputs, DATA)?;
        let value = util::json(input.body, "the response")?;
        let records = records(&value)?;
        let mut document = Document::new(NAME, feed, input.fetched_at);
        let mut dropped = Tally::default();
        let mut skipped = Tally::default();
        parse_records(&records, &mut document, &mut dropped, &mut skipped);
        // Flow and travel times always have hundreds of records.
        // None usable means the service is unwell, or its format changed under us:
        // keep the last document rather than tell every router that the stations are gone.
        if feed != ALERTS && document.readings.is_empty() && document.corridors.is_empty() {
            return Err(ParseError::Malformed(format!(
                "the {feed} response has no usable record ({} in it, dropped: {dropped})",
                records.len()
            )));
        }
        Ok(Parsed {
            document,
            dropped,
            skipped,
        })
    }

    fn check(&self, feed: &str, input: InputBody<'_>) -> Result<(), ParseError> {
        // Each feed is its one input, so judging the input alone is parsing the feed.
        self.parse(feed, &[input]).map(|_| ())
    }
}

/// Encodes a query value: everything but unreserved characters.
fn percent_encode(value: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut encoded = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            encoded.push(char::from(byte));
        } else {
            encoded.push('%');
            encoded.push(char::from(HEX[usize::from(byte >> 4)]));
            encoded.push(char::from(HEX[usize::from(byte & 0x0F)]));
        }
    }
    encoded
}

/// The response's records: it must be an array of objects.
fn records(value: &Value) -> Result<Vec<&Record>, ParseError> {
    let Value::Array(items) = value else {
        return Err(ParseError::Malformed(
            "the response isn't a JSON array".to_owned(),
        ));
    };
    items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            item.as_object().ok_or_else(|| {
                ParseError::Malformed(format!("item {index} of the response isn't an object"))
            })
        })
        .collect()
}

/// A record's id, if it has one that no record kept so far had.
///
/// Only a record that is kept takes its id (the caller adds it to `seen`),
/// so a record dropped or skipped for another reason can't shut out a good one after it.
fn new_id(record: &Record, field: &str, seen: &HashSet<i64>, dropped: &mut Tally) -> Option<i64> {
    let Some(id) = util::integer(record, field) else {
        dropped.add("no_id");
        return None;
    };
    if seen.contains(&id) {
        dropped.add("duplicate_id");
        return None;
    }
    Some(id)
}

fn parse_flow(records: &[&Record], document: &mut Document, dropped: &mut Tally, _: &mut Tally) {
    let mut seen = HashSet::with_capacity(records.len());
    document.readings.reserve(records.len());
    for record in records {
        // `FlowDataID` is the id, not `StationName`: WSDOT gives both directions of a road
        // the same station name, and documents `FlowDataID` as the one that is unique.
        let Some(id) = new_id(record, "FlowDataID", &seen, dropped) else {
            continue;
        };
        let Some(location) = util::object(record, "FlowStationLocation") else {
            dropped.add("no_location");
            continue;
        };
        // WSDOT documents: 0 Unknown, 1 WideOpen, 2 Moderate, 3 Heavy, 4 StopAndGo, 5 NoData.
        let level = match util::integer(record, "FlowReadingValue") {
            Some(0 | 5) => None,
            Some(1) => Some(FlowLevel::FreeFlow),
            Some(2) => Some(FlowLevel::Moderate),
            Some(3) => Some(FlowLevel::Heavy),
            Some(4) => Some(FlowLevel::StopAndGo),
            _ => {
                dropped.add("unknown_flow_value");
                continue;
            }
        };
        seen.insert(id);
        document.readings.push(PointReading {
            id: id.to_string(),
            name: util::text(record, "StationName"),
            // WSDOT has no classes of station.
            station_class: None,
            location: road_location(location),
            observed_at: date(record, "Time"),
            level,
            speed_kph: None,
        });
    }
}

fn parse_travel_times(
    records: &[&Record],
    document: &mut Document,
    dropped: &mut Tally,
    _: &mut Tally,
) {
    let mut seen = HashSet::with_capacity(records.len());
    document.corridors.reserve(records.len());
    for record in records {
        let Some(id) = new_id(record, "TravelTimeID", &seen, dropped) else {
            continue;
        };
        let (Some(start), Some(end)) = (
            util::object(record, "StartPoint"),
            util::object(record, "EndPoint"),
        ) else {
            dropped.add("no_location");
            continue;
        };
        seen.insert(id);
        document.corridors.push(CorridorTime {
            id: id.to_string(),
            name: util::text(record, "Name"),
            description: util::text(record, "Description"),
            start: road_location(start),
            end: road_location(end),
            distance_m: positive(record, "Distance").map(|miles| miles * METERS_PER_MILE),
            // Minutes. WSDOT reports 0 for a route it has no time for just now
            // (the express lanes while they run the other way).
            current_s: positive(record, "CurrentTime").map(|minutes| minutes * 60.0),
            typical_s: positive(record, "AverageTime").map(|minutes| minutes * 60.0),
            observed_at: date(record, "TimeUpdated"),
        });
    }
}

fn parse_alerts(
    records: &[&Record],
    document: &mut Document,
    dropped: &mut Tally,
    skipped: &mut Tally,
) {
    let mut seen = HashSet::with_capacity(records.len());
    document.events.reserve(records.len());
    for record in records {
        let Some(id) = new_id(record, "AlertID", &seen, dropped) else {
            continue;
        };
        let Some(start) = util::object(record, "StartRoadwayLocation") else {
            dropped.add("no_location");
            continue;
        };
        // WSDOT documents the status as "open, closed"; the feed is of active alerts,
        // so a closed one is unexpected, and in any case no longer in effect.
        if util::text(record, "EventStatus")
            .is_some_and(|status| !status.eq_ignore_ascii_case("open"))
        {
            skipped.add("not_open");
            continue;
        }
        seen.insert(id);
        let provider_category = util::text(record, "EventCategory");
        let (category, effect) = classify(provider_category.as_deref());
        document.events.push(Event {
            id: id.to_string(),
            category,
            provider_category,
            effect,
            // WSDOT's alerts say nothing structured about which ramp is closed
            // (`Ramp Closure` names no ramp, and its locations are on the highway).
            closed_ramps: Vec::new(),
            priority: util::text(record, "Priority"),
            start: road_location(start),
            end: util::object(record, "EndRoadwayLocation").and_then(end_location),
            starts_at: date(record, "StartTime"),
            ends_at: date(record, "EndTime"),
            updated_at: date(record, "LastUpdatedTime"),
            headline: util::text(record, "HeadlineDescription"),
            description: util::text(record, "ExtendedDescription"),
            // WSDOT gives an alert's two ends, and no line between them.
            geometry: None,
        });
    }
}

/// An alert's category in common terms, and what it does to the road.
///
/// Only the two categories named in the module documentation close anything.
fn classify(provider_category: Option<&str>) -> (EventCategory, RoadEffect) {
    let Some(category) = provider_category else {
        return (EventCategory::Other, RoadEffect::None);
    };
    let category = category.trim().to_ascii_lowercase();
    let common = match category.as_str() {
        "pass closure" => return (EventCategory::Closure, RoadEffect::Closed),
        "closure" => return (EventCategory::Closure, RoadEffect::ClosedAtStart),
        "construction" => EventCategory::Construction,
        "maintenance" => EventCategory::Maintenance,
        "incident"
        | "major incident"
        | "collision"
        | "collision - secondary"
        | "collision - work zone"
        | "collision fatality"
        | "multi-vehicle collision"
        | "fatality or possible fatality"
        | "rollover"
        | "disabled vehicle"
        | "abandoned vehicle"
        | "vehicle fire"
        | "semi truck involved"
        | "wrong way vehicle"
        | "debris"
        | "debris blocking"
        | "spill"
        | "chemical spill"
        | "hazardous material"
        | "hazmat" => EventCategory::Incident,
        "weather" | "weather event" | "weather advisory" | "wind advisory"
        | "severe side winds" | "traction advisory" | "snow slide" | "avalanche control"
        | "water over roadway" => EventCategory::Weather,
        _ => EventCategory::Other,
    };
    (common, RoadEffect::None)
}

/// A WSDOT `RoadwayLocation`.
fn road_location(location: &Record) -> RoadLocation {
    let lat = util::number(location, "Latitude");
    let lon = util::number(location, "Longitude");
    // WSDOT fills in 0, 0 for a location it has no coordinates for.
    let (lat, lon) = if lat == Some(0.0) && lon == Some(0.0) {
        (None, None)
    } else {
        util::position(lat, lon)
    };
    RoadLocation {
        road: util::text(location, "RoadName"),
        direction: direction(util::text(location, "Direction").as_deref()),
        milepost: util::number(location, "MilePost"),
        lat,
        lon,
        description: util::text(location, "Description"),
    }
}

/// Where an alert ends, or `None` for an alert at a point.
///
/// WSDOT has no null for this: an alert at a point has an end location with the start's road
/// and direction, and zero for the coordinates and the milepost.
/// A milepost of zero with real coordinates is a real end, at the start of the road.
fn end_location(location: &Record) -> Option<RoadLocation> {
    let end = road_location(location);
    let placeholder = end.lat.is_none() && end.milepost.is_none_or(|milepost| milepost == 0.0);
    (!placeholder).then_some(end)
}

/// WSDOT's direction of travel.
///
/// Flow stations spell it `NB`, the other feeds `N`. Alerts also use `B` for both directions.
/// They use `A` too, which WSDOT doesn't document (it was seen on an alert for alternating
/// one-way traffic): until someone knows, it is unknown, like anything else.
fn direction(direction: Option<&str>) -> Direction {
    match direction.map(str::to_ascii_uppercase).as_deref() {
        Some("N" | "NB") => Direction::Northbound,
        Some("S" | "SB") => Direction::Southbound,
        Some("E" | "EB") => Direction::Eastbound,
        Some("W" | "WB") => Direction::Westbound,
        Some("B") => Direction::Both,
        _ => Direction::Unknown,
    }
}

/// A field's number, if it is above zero.
fn positive(record: &Record, field: &str) -> Option<f64> {
    util::number(record, field).filter(|number| *number > 0.0)
}

/// A field's time, as Unix seconds.
fn date(record: &Record, field: &str) -> Option<i64> {
    parse_date(record.get(field)?.as_str()?)
}

/// Reads a .NET JSON date: `/Date(1796776642000-0800)/`.
///
/// The number is milliseconds since the Unix epoch, in UTC.
/// The offset after it only says which zone the server would print the time in,
/// and doesn't move the instant, so it is checked and ignored.
fn parse_date(date: &str) -> Option<i64> {
    let inner = date.trim().strip_prefix("/Date(")?.strip_suffix(")/")?;
    // The offset's sign, if any, comes after the first character,
    // which may be the minus of a time before 1970.
    let (millis, offset) = match inner
        .char_indices()
        .skip(1)
        .find(|(_, c)| matches!(c, '+' | '-'))
    {
        Some((at, _)) => (&inner[..at], Some(&inner[at + 1..])),
        None => (inner, None),
    };
    if offset.is_some_and(|offset| offset.len() != 4 || !offset.bytes().all(|b| b.is_ascii_digit()))
    {
        return None;
    }
    let digits = millis.strip_prefix('-').unwrap_or(millis);
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    millis
        .parse::<i64>()
        .ok()
        .map(|millis| millis.div_euclid(1000))
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use proptest::prelude::*;
    use serde_json::json;

    use super::*;

    const FETCHED_AT: i64 = 1_800_000_000;

    fn provider() -> Wsdot {
        Wsdot::new("not-a-real-code".to_owned())
    }

    fn parse(feed: &str, body: &[u8]) -> Result<Parsed, ParseError> {
        provider().parse(
            feed,
            &[InputBody {
                name: DATA,
                body,
                fetched_at: FETCHED_AT,
            }],
        )
    }

    fn parse_value(feed: &str, value: &Value) -> Result<Parsed, ParseError> {
        parse(feed, value.to_string().as_bytes())
    }

    fn fixture(name: &str) -> Vec<u8> {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/wsdot")
            .join(name);
        std::fs::read(&path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
    }

    fn station(id: i64, value: i64) -> Value {
        json!({
            "FlowDataID": id,
            "FlowReadingValue": value,
            "FlowStationLocation": {
                "Description": "Example Rd", "Direction": "NB",
                "Latitude": 47.25, "Longitude": -122.5, "MilePost": 12.5, "RoadName": "900",
            },
            "Region": "Northwest",
            "StationName": "900es01250",
            "Time": "/Date(1799999900000-0800)/",
        })
    }

    #[test]
    fn requests_carry_the_code_in_the_query_only() {
        let wsdot = Wsdot::new("a b&c=d".to_owned());
        for (feed, path) in [
            (
                FLOW,
                "/TrafficFlow/TrafficFlowREST.svc/GetTrafficFlowsAsJson?",
            ),
            (
                TRAVEL_TIMES,
                "/TravelTimes/TravelTimesREST.svc/GetTravelTimesAsJson?",
            ),
            (
                ALERTS,
                "/HighwayAlerts/HighwayAlertsREST.svc/GetAlertsAsJson?",
            ),
        ] {
            let request = wsdot.request(feed, DATA).expect("a request");
            assert!(request.url.starts_with("https://wsdot.wa.gov/Traffic/api/"));
            assert!(request.url.contains(path), "{feed}");
            assert!(request.url.ends_with("?AccessCode=a%20b%26c%3Dd"), "{feed}");
            assert!(request.headers.is_empty());
        }
    }

    #[test]
    fn flow_fixture() {
        let parsed = parse(FLOW, &fixture("flow.json")).expect("a document");
        insta::assert_json_snapshot!(parsed.document);
        assert_eq!(
            parsed.dropped.to_string(),
            "duplicate_id:1,no_id:1,no_location:1,unknown_flow_value:2"
        );
        assert!(parsed.skipped.is_empty());
    }

    #[test]
    fn travel_times_fixture() {
        let parsed = parse(TRAVEL_TIMES, &fixture("travel-times.json")).expect("a document");
        insta::assert_json_snapshot!(parsed.document);
        assert_eq!(
            parsed.dropped.to_string(),
            "duplicate_id:1,no_id:1,no_location:1"
        );
        assert!(parsed.skipped.is_empty());
    }

    #[test]
    fn alerts_fixture() {
        let parsed = parse(ALERTS, &fixture("alerts.json")).expect("a document");
        insta::assert_json_snapshot!(parsed.document);
        assert_eq!(
            parsed.dropped.to_string(),
            "duplicate_id:1,no_id:1,no_location:1"
        );
        assert_eq!(parsed.skipped.to_string(), "not_open:1");
    }

    #[test]
    fn documents_round_trip_through_their_json() {
        for (feed, name) in [
            (FLOW, "flow.json"),
            (TRAVEL_TIMES, "travel-times.json"),
            (ALERTS, "alerts.json"),
        ] {
            let document = parse(feed, &fixture(name)).expect("a document").document;
            let bytes = serde_json::to_vec(&document).expect("JSON");
            assert_eq!(Document::from_json(&bytes), Ok(document));
        }
    }

    #[test]
    fn the_envelope_must_be_an_array_of_objects() {
        for feed in [FLOW, TRAVEL_TIMES, ALERTS] {
            for body in [
                &b"<html>Service Unavailable</html>"[..],
                b"",
                b"{\"Message\":\"Invalid access code\"}",
                b"null",
                b"[1, 2]",
                b"[{\"AlertID\": 1}, \"x\"]",
                b"[{\"AlertID\": 1}",
            ] {
                assert!(
                    matches!(parse(feed, body), Err(ParseError::Malformed(_))),
                    "{feed}: {}",
                    String::from_utf8_lossy(body)
                );
            }
        }
    }

    #[test]
    fn empty_flow_and_travel_times_fail_but_empty_alerts_do_not() {
        assert!(matches!(parse(FLOW, b"[]"), Err(ParseError::Malformed(_))));
        assert!(matches!(
            parse(TRAVEL_TIMES, b"[]"),
            Err(ParseError::Malformed(_))
        ));
        let alerts = parse(ALERTS, b"[]").expect("a document");
        assert!(alerts.document.events.is_empty());
        assert_eq!(alerts.document.fetched_at, FETCHED_AT);
        assert_eq!(alerts.document.provider, "wsdot");
        assert_eq!(alerts.document.feed, "alerts");
    }

    #[test]
    fn a_response_whose_every_record_drops_fails() {
        // What a renamed field upstream would look like.
        let body = json!([{"FlowDataId": 1}, {"FlowDataId": 2}]);
        let error = parse_value(FLOW, &body).expect_err("no document");
        assert!(error.to_string().contains("no_id:2"), "{error}");
    }

    #[test]
    fn the_input_must_be_given() {
        assert_eq!(
            provider().parse(FLOW, &[]).map(|_| ()),
            Err(ParseError::UnknownInput("data".to_owned()))
        );
    }

    #[test]
    fn a_response_is_checked_by_parsing_it() {
        let input = |body| InputBody {
            name: DATA,
            body,
            fetched_at: FETCHED_AT,
        };
        let flow = json!([station(1, 1)]).to_string();
        assert_eq!(provider().check(FLOW, input(flow.as_bytes())), Ok(()));
        assert_eq!(provider().check(ALERTS, input(b"[]")), Ok(()));
        assert!(matches!(
            provider().check(FLOW, input(b"[]")),
            Err(ParseError::Malformed(_))
        ));
        assert_eq!(
            provider().check("weather", input(b"[]")),
            Err(ParseError::UnknownFeed("weather".to_owned()))
        );
        let inventory = InputBody {
            name: "inventory",
            ..input(b"[]")
        };
        assert_eq!(
            provider().check(ALERTS, inventory),
            Err(ParseError::UnknownInput("data".to_owned()))
        );
    }

    #[test]
    fn only_a_kept_record_takes_its_id() {
        // An alert that is over, then the open closure with its id: the closure is published.
        let mut over = alert(7, "Construction");
        over["EventStatus"] = json!("Closed");
        let body = json!([over, alert(7, "Closure"), alert(7, "Pass Closure")]);
        let parsed = parse_value(ALERTS, &body).expect("a document");
        let effects: Vec<_> = parsed.document.events.iter().map(|e| e.effect).collect();
        assert_eq!(effects, vec![RoadEffect::ClosedAtStart]);
        assert_eq!(parsed.skipped.to_string(), "not_open:1");
        assert_eq!(parsed.dropped.to_string(), "duplicate_id:1");

        // Flow stations without a location or a known value, then a good one with their id.
        let mut lost = station(3, 1);
        lost.as_object_mut()
            .expect("an object")
            .remove("FlowStationLocation");
        let body = json!([lost, station(3, 9), station(3, 2), station(3, 3)]);
        let parsed = parse_value(FLOW, &body).expect("a document");
        let levels: Vec<_> = parsed.document.readings.iter().map(|r| r.level).collect();
        assert_eq!(levels, vec![Some(FlowLevel::Moderate)]);
        assert_eq!(
            parsed.dropped.to_string(),
            "duplicate_id:1,no_location:1,unknown_flow_value:1"
        );

        // A route without its end, then a whole one with its id.
        let route = |end: bool| {
            let mut route = json!({"TravelTimeID": 9, "Name": "A-B",
                "StartPoint": {"Latitude": 47.5, "Longitude": -122.25, "RoadName": "900"},
                "EndPoint": {"Latitude": 47.375, "Longitude": -122.25, "RoadName": "900"}});
            if !end {
                route.as_object_mut().expect("an object").remove("EndPoint");
            }
            route
        };
        let parsed =
            parse_value(TRAVEL_TIMES, &json!([route(false), route(true)])).expect("a document");
        assert_eq!(parsed.document.corridors.len(), 1);
        assert_eq!(parsed.dropped.to_string(), "no_location:1");
    }

    #[test]
    fn flow_values_map_to_levels() {
        let body = Value::Array((0..=5).map(|value| station(value, value)).collect());
        let parsed = parse_value(FLOW, &body).expect("a document");
        let levels: Vec<_> = parsed.document.readings.iter().map(|r| r.level).collect();
        assert_eq!(
            levels,
            vec![
                None,
                Some(FlowLevel::FreeFlow),
                Some(FlowLevel::Moderate),
                Some(FlowLevel::Heavy),
                Some(FlowLevel::StopAndGo),
                None,
            ]
        );
        assert!(parsed.dropped.is_empty());
        assert!(
            parsed
                .document
                .readings
                .iter()
                .all(|r| r.speed_kph.is_none())
        );
    }

    #[test]
    fn a_silent_station_is_still_listed() {
        let parsed = parse_value(FLOW, &json!([station(7, 0)])).expect("a document");
        let reading = &parsed.document.readings[0];
        assert_eq!(reading.id, "7");
        assert_eq!(reading.level, None);
        assert_eq!(reading.observed_at, Some(1_799_999_900));
        assert_eq!(reading.location.direction, Direction::Northbound);
        assert_eq!(reading.location.road.as_deref(), Some("900"));
    }

    #[test]
    fn zero_coordinates_are_no_position() {
        let mut zero = station(1, 1);
        zero["FlowStationLocation"]["Latitude"] = json!(0);
        zero["FlowStationLocation"]["Longitude"] = json!(0);
        // Coordinates off the globe are no position either.
        let mut off_globe = station(2, 1);
        off_globe["FlowStationLocation"]["Latitude"] = json!(147.25);
        let parsed = parse_value(FLOW, &json!([zero, off_globe])).expect("a document");
        for reading in &parsed.document.readings {
            assert_eq!((reading.location.lat, reading.location.lon), (None, None));
            assert_eq!(reading.location.milepost, Some(12.5));
        }
        assert!(parsed.dropped.is_empty());
    }

    #[test]
    fn travel_time_units_convert() {
        let body = json!([{
            "TravelTimeID": 9, "Name": "A-B", "Description": "A to B",
            "Distance": 10.0, "CurrentTime": 12, "AverageTime": 10,
            "TimeUpdated": "/Date(1799999700000-0800)/",
            "StartPoint": {"Description": "A", "Direction": "S", "Latitude": 47.5,
                "Longitude": -122.25, "MilePost": 20.0, "RoadName": "900"},
            "EndPoint": {"Description": "B", "Direction": "S", "Latitude": 47.375,
                "Longitude": -122.25, "MilePost": 10.0, "RoadName": "900"},
        }]);
        let parsed = parse_value(TRAVEL_TIMES, &body).expect("a document");
        let corridor = &parsed.document.corridors[0];
        assert_eq!(corridor.distance_m, Some(16_093.44));
        assert_eq!(corridor.current_s, Some(720.0));
        assert_eq!(corridor.typical_s, Some(600.0));
        assert_eq!(corridor.observed_at, Some(1_799_999_700));
        assert_eq!(corridor.start.direction, Direction::Southbound);
    }

    fn alert(id: i64, category: &str) -> Value {
        json!({
            "AlertID": id, "County": null, "EventCategory": category, "EventStatus": "Open",
            "ExtendedDescription": "", "HeadlineDescription": "The road is closed. Or is it?",
            "LastUpdatedTime": "/Date(1799990000123-0800)/", "Priority": "High",
            "Region": "Olympic", "StartTime": "/Date(1799980000000-0800)/", "EndTime": null,
            "StartRoadwayLocation": {"Description": null, "Direction": "B", "Latitude": 47.5,
                "Longitude": -122.25, "MilePost": 20.0, "RoadName": "900"},
            "EndRoadwayLocation": {"Description": null, "Direction": "B", "Latitude": 47.625,
                "Longitude": -122.25, "MilePost": 30.0, "RoadName": "900"},
        })
    }

    #[test]
    fn only_the_two_closure_categories_close_a_road() {
        let effect = |category: &str| {
            let parsed = parse_value(ALERTS, &json!([alert(1, category)])).expect("a document");
            let event = &parsed.document.events[0];
            assert_eq!(event.provider_category.as_deref(), Some(category.trim()));
            (event.category, event.effect)
        };
        assert_eq!(
            effect("Pass Closure"),
            (EventCategory::Closure, RoadEffect::Closed)
        );
        assert_eq!(
            effect(" pass closure "),
            (EventCategory::Closure, RoadEffect::Closed)
        );
        assert_eq!(
            effect("Closure"),
            (EventCategory::Closure, RoadEffect::ClosedAtStart)
        );
        assert_eq!(
            effect("CLOSURE"),
            (EventCategory::Closure, RoadEffect::ClosedAtStart)
        );
        // Every other category WSDOT lists that sounds like a closure, and the common ones:
        // the headline above says "closed" in all of them, and must not matter.
        for category in [
            "Bridge Closed",
            "Emergency closure",
            "Exit Closure",
            "Ramp Closure",
            "Lane Closure",
            "Rocks - Closure",
            "HCB Closed Maint",
            "Road Reopened",
            "Closures",
            "Pass Report",
            "Construction",
            "Maintenance",
            "Collision",
            "Road Report",
            "Rest Area",
            "Weather",
            "Travel Restriction",
            "",
        ] {
            let parsed = parse_value(ALERTS, &json!([alert(1, category)])).expect("a document");
            assert_eq!(
                parsed.document.events[0].effect,
                RoadEffect::None,
                "{category}"
            );
            assert_ne!(
                parsed.document.events[0].category,
                EventCategory::Closure,
                "{category}"
            );
        }
        assert_eq!(effect("Construction").0, EventCategory::Construction);
        assert_eq!(effect("Maintenance").0, EventCategory::Maintenance);
        assert_eq!(effect("Collision").0, EventCategory::Incident);
        assert_eq!(effect("Wind Advisory").0, EventCategory::Weather);
        assert_eq!(effect("Rest Area").0, EventCategory::Other);
    }

    #[test]
    fn a_missing_category_closes_nothing() {
        let mut record = alert(1, "x");
        record
            .as_object_mut()
            .expect("an object")
            .remove("EventCategory");
        let parsed = parse_value(ALERTS, &json!([record])).expect("a document");
        let event = &parsed.document.events[0];
        assert_eq!(event.provider_category, None);
        assert_eq!(
            (event.category, event.effect),
            (EventCategory::Other, RoadEffect::None)
        );
    }

    #[test]
    fn alert_ends() {
        let end = |end: Value| {
            let mut record = alert(1, "Closure");
            record["EndRoadwayLocation"] = end;
            parse_value(ALERTS, &json!([record]))
                .expect("a document")
                .document
                .events
                .remove(0)
                .end
        };
        // WSDOT's placeholder for an alert at a point.
        assert_eq!(
            end(
                json!({"Description": null, "Direction": "B", "Latitude": 0, "Longitude": 0,
                "MilePost": 0, "RoadName": "900"})
            ),
            None
        );
        assert_eq!(end(Value::Null), None);
        assert_eq!(end(json!({})), None);
        // Milepost zero with coordinates is the start of the road, a real end.
        let at_zero = end(
            json!({"Description": null, "Direction": "S", "Latitude": 47.5,
            "Longitude": -122.25, "MilePost": 0.0, "RoadName": "900"}),
        )
        .expect("an end");
        assert_eq!(at_zero.milepost, Some(0.0));
        assert_eq!(at_zero.lat, Some(47.5));
        // A milepost without coordinates still says where the end is.
        let milepost_only = end(json!({"Description": null, "Direction": "S", "Latitude": 0,
            "Longitude": 0, "MilePost": 31.5, "RoadName": "900"}))
        .expect("an end");
        assert_eq!(
            (milepost_only.lat, milepost_only.milepost),
            (None, Some(31.5))
        );
    }

    #[test]
    fn alert_times_and_text() {
        let parsed = parse_value(ALERTS, &json!([alert(1, "Closure")])).expect("a document");
        let event = &parsed.document.events[0];
        assert_eq!(event.starts_at, Some(1_799_980_000));
        assert_eq!(event.ends_at, None);
        assert_eq!(event.updated_at, Some(1_799_990_000));
        assert_eq!(event.priority.as_deref(), Some("High"));
        assert_eq!(event.description, None);
        assert_eq!(event.start.direction, Direction::Both);
    }

    #[test]
    fn directions() {
        for (given, expected) in [
            ("N", Direction::Northbound),
            ("NB", Direction::Northbound),
            ("S", Direction::Southbound),
            ("SB", Direction::Southbound),
            ("E", Direction::Eastbound),
            ("EB", Direction::Eastbound),
            ("W", Direction::Westbound),
            ("WB", Direction::Westbound),
            ("nb", Direction::Northbound),
            ("B", Direction::Both),
            ("A", Direction::Unknown),
            ("", Direction::Unknown),
            ("NE", Direction::Unknown),
        ] {
            assert_eq!(direction(Some(given)), expected, "{given}");
        }
        assert_eq!(direction(None), Direction::Unknown);
    }

    #[test]
    fn dates() {
        assert_eq!(
            parse_date("/Date(1796776642000-0800)/"),
            Some(1_796_776_642)
        );
        assert_eq!(
            parse_date("/Date(1796776642000+0530)/"),
            Some(1_796_776_642)
        );
        assert_eq!(parse_date("/Date(1796776642999)/"), Some(1_796_776_642));
        assert_eq!(parse_date(" /Date(0)/ "), Some(0));
        // Before 1970, seconds round toward the past.
        assert_eq!(parse_date("/Date(-1500-0800)/"), Some(-2));
        assert_eq!(parse_date("/Date(-1500)/"), Some(-2));
        for bad in [
            "",
            "/Date()/",
            "/Date(-)/",
            "/Date(abc)/",
            "/Date(12-08)/",
            "/Date(12-08000)/",
            "/Date(12+08x0)/",
            "Date(12)",
            "/Date(12)",
            "2026-12-08T16:00:00Z",
            "/Date(99999999999999999999)/",
            "/Date(1.5)/",
            "/Date(12--0800)/",
        ] {
            assert_eq!(parse_date(bad), None, "{bad}");
        }
    }

    proptest! {
        #[test]
        fn dates_read_any_instant(millis in any::<i64>(), offset in 0u32..2400, east in any::<bool>()) {
            let sign = if east { '+' } else { '-' };
            let expected = Some(millis.div_euclid(1000));
            prop_assert_eq!(parse_date(&format!("/Date({millis}{sign}{offset:04})/")), expected);
            prop_assert_eq!(parse_date(&format!("/Date({millis})/")), expected);
        }

        #[test]
        fn date_parsing_never_panics(date in "\\PC*") {
            let _ = parse_date(&date);
        }

        #[test]
        fn parsing_never_panics(body in proptest::collection::vec(any::<u8>(), 0..256)) {
            for feed in [FLOW, TRAVEL_TIMES, ALERTS] {
                let _ = parse(feed, &body);
            }
        }
    }

    /// Parses the real responses saved outside the repository, if they are there.
    ///
    /// ```sh
    /// WSDOT_SAMPLES=/path/to/samples cargo test -p valinor-live-traffic -- --ignored real_samples
    /// ```
    #[test]
    #[ignore = "needs real WSDOT responses, which are not kept in the repository"]
    fn real_samples() {
        let directory = std::env::var("WSDOT_SAMPLES").expect("WSDOT_SAMPLES names a directory");
        let mut seen = 0;
        for entry in std::fs::read_dir(&directory).expect("a readable directory") {
            let path = entry.expect("an entry").path();
            let name = path
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or_default();
            if path.extension().is_none_or(|extension| extension != "json") {
                continue;
            }
            let feed = match name {
                name if name.starts_with("TrafficFlow") => FLOW,
                name if name.starts_with("TravelTimes") => TRAVEL_TIMES,
                name if name.starts_with("HighwayAlerts") => ALERTS,
                _ => continue,
            };
            let body = std::fs::read(&path).expect("a readable sample");
            let parsed = parse(feed, &body).expect("a document");
            let document = &parsed.document;
            println!(
                "{name}: named readings={}",
                document
                    .readings
                    .iter()
                    .filter(|r| r.name.is_some())
                    .count()
            );
            let closed = |effect| {
                document
                    .events
                    .iter()
                    .filter(|e| e.effect == effect)
                    .count()
            };
            println!(
                "{name}: readings={} (with level {}, without position {}) corridors={} \
                 (with a time now {}) events={} (closed {}, closed at start {}, at a point {}) \
                 dropped={} skipped={}",
                document.readings.len(),
                document
                    .readings
                    .iter()
                    .filter(|r| r.level.is_some())
                    .count(),
                document
                    .readings
                    .iter()
                    .filter(|r| r.location.lat.is_none())
                    .count(),
                document.corridors.len(),
                document
                    .corridors
                    .iter()
                    .filter(|c| c.current_s.is_some())
                    .count(),
                document.events.len(),
                closed(RoadEffect::Closed),
                closed(RoadEffect::ClosedAtStart),
                document.events.iter().filter(|e| e.end.is_none()).count(),
                parsed.dropped,
                parsed.skipped,
            );
            assert!(
                parsed.dropped.is_empty(),
                "{name}: dropped {}",
                parsed.dropped
            );
            assert!(
                parsed.skipped.is_empty(),
                "{name}: skipped {}",
                parsed.skipped
            );
            let total = document.readings.len() + document.corridors.len() + document.events.len();
            let given = serde_json::from_slice::<Vec<Value>>(&body)
                .expect("an array")
                .len();
            assert_eq!(total, given, "{name}");
            // Every time in today's data is readable.
            assert!(document.readings.iter().all(|r| r.observed_at.is_some()));
            assert!(document.corridors.iter().all(|c| c.observed_at.is_some()));
            assert!(
                document
                    .events
                    .iter()
                    .all(|e| e.starts_at.is_some() && e.updated_at.is_some())
            );
            seen += 1;
        }
        assert!(seen > 0, "no sample in {directory}");
    }
}
