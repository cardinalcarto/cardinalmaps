//! The provider-neutral live traffic document.
//!
//! One document is one provider feed at one fetch: the fetcher publishes each as JSON at
//! `<prefix>/<provider>/<feed>.json`, replacing the one before.
//! A document says only what the provider said, in common terms.
//! It carries no graph edges, and no judgment about speed that needs the graph:
//! a [`FlowLevel`] stays a level, and the conflator decides what speed a level means on an edge.
//!
//! Times are Unix seconds (UTC). Distances are meters, speeds km/h, durations seconds.
//! A field a provider doesn't give is `None`, never a placeholder value:
//! provider modules turn their own placeholders (WSDOT's zero coordinates, say) into `None`.

use serde::{Deserialize, Serialize};
use thiserror::Error;

/// The value of [`Document::format`].
pub const FORMAT: &str = "valinor_live_traffic";
/// The current [`Document::version`].
///
/// A field added with a default, which a reader that doesn't know it can ignore without
/// misreading anything else, leaves the version as it is
/// ([`Event::closed_ramps`]: a reader that ignores it closes no ramp, as before it existed).
/// Any other change to the layout or to what a field means bumps it.
pub const VERSION: u32 = 1;

/// The two fields a document and the manifest begin with, read on their own before the rest:
/// a later version may not parse as this one, and is refused by its number instead.
#[derive(Deserialize)]
pub(crate) struct Header {
    pub(crate) format: String,
    pub(crate) version: u32,
}

/// One provider feed, at one fetch.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Document {
    /// Always [`FORMAT`].
    pub format: String,
    /// The version of this layout: [`VERSION`]. Readers reject versions they don't know.
    pub version: u32,
    /// The provider's name, as in the object key (`wsdot`).
    pub provider: String,
    /// The feed's name within the provider, as in the object key (`flow`).
    pub feed: String,
    /// When the fetcher got the provider's response.
    pub fetched_at: i64,
    /// Readings at points on roads (loop stations, say).
    #[serde(default)]
    pub readings: Vec<PointReading>,
    /// Travel times along named corridors.
    #[serde(default)]
    pub corridors: Vec<CorridorTime>,
    /// Closures, construction, incidents, and the like.
    #[serde(default)]
    pub events: Vec<Event>,
}

/// Why a document can't be used.
#[derive(Debug, Error, PartialEq, Eq)]
pub enum DocumentError {
    /// The bytes aren't a document's JSON.
    #[error("parse the live traffic document: {0}")]
    Json(String),
    /// [`Document::format`] isn't [`FORMAT`].
    #[error("read a document whose format is {0:?}, not {FORMAT:?}")]
    Format(String),
    /// [`Document::version`] isn't one this reader knows.
    #[error("read a version {0} document (this reader knows version {VERSION})")]
    Version(u32),
}

impl Document {
    /// An empty document for a provider's feed.
    pub fn new(provider: &str, feed: &str, fetched_at: i64) -> Self {
        Self {
            format: FORMAT.to_owned(),
            version: VERSION,
            provider: provider.to_owned(),
            feed: feed.to_owned(),
            fetched_at,
            readings: Vec::new(),
            corridors: Vec::new(),
            events: Vec::new(),
        }
    }

    /// Reads a document from its JSON, checking its format and version.
    ///
    /// # Errors
    ///
    /// Fails if the bytes aren't a document's JSON, or name another format or version.
    pub fn from_json(bytes: &[u8]) -> Result<Self, DocumentError> {
        let json = |error: serde_json::Error| DocumentError::Json(error.to_string());
        let header: Header = serde_json::from_slice(bytes).map_err(json)?;
        if header.format != FORMAT {
            return Err(DocumentError::Format(header.format));
        }
        if header.version != VERSION {
            return Err(DocumentError::Version(header.version));
        }
        serde_json::from_slice(bytes).map_err(json)
    }
}

/// The direction of travel a provider names for a location.
///
/// This is the road's signed direction (northbound I-5), not a compass heading at the point:
/// northbound I-5 heads west in places.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Direction {
    Northbound,
    Southbound,
    Eastbound,
    Westbound,
    /// Both directions of the road.
    Both,
    /// The provider gave no direction, or one this crate doesn't know.
    Unknown,
}

/// A place on a road, as a provider describes it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RoadLocation {
    /// The provider's own designation of the road (WSDOT's `005`, or `005RL005EXP`),
    /// unchanged: the conflator's provider-specific matching knows what it means.
    pub road: Option<String>,
    pub direction: Direction,
    /// The provider's linear reference along the road, in the provider's unit
    /// (WSDOT: state route mileposts, in miles).
    pub milepost: Option<f64>,
    /// WGS84 degrees. `None` (with `lon`) when the provider gave no usable position.
    pub lat: Option<f64>,
    pub lon: Option<f64>,
    /// The provider's words for the place ("Homeacres Rd").
    pub description: Option<String>,
}

/// How congested a provider says a point is, for providers that give a level and no speed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FlowLevel {
    FreeFlow,
    Moderate,
    Heavy,
    StopAndGo,
}

/// A reading at a point on a road.
///
/// A station that reports nothing just now is still listed, with neither `level` nor
/// `speed_kph`: its presence tells the conflator that the station exists and is silent,
/// which is not the same as a road without a station.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PointReading {
    /// The provider's stable name for the station, unique within the feed.
    pub id: String,
    /// The provider's name for the station, unchanged (WSDOT's `005es16732`).
    /// Unlike `id`, it need not be unique: WSDOT gives both directions of a road one name.
    #[serde(default)]
    pub name: Option<String>,
    /// The provider's own class of station, unchanged (ODOT's `MAINLINE`, `HOV`,
    /// `COLLECT/DIST`). `None` when the provider has no classes.
    #[serde(default)]
    pub station_class: Option<String>,
    pub location: RoadLocation,
    /// When the provider took the reading.
    pub observed_at: Option<i64>,
    pub level: Option<FlowLevel>,
    pub speed_kph: Option<f64>,
}

/// The travel time along a named corridor.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CorridorTime {
    /// The provider's stable name for the corridor, unique within the feed.
    pub id: String,
    pub name: Option<String>,
    pub description: Option<String>,
    pub start: RoadLocation,
    pub end: RoadLocation,
    pub distance_m: Option<f64>,
    /// The travel time now. `None` when the provider has none just now.
    pub current_s: Option<f64>,
    /// The provider's usual travel time for the corridor.
    pub typical_s: Option<f64>,
    pub observed_at: Option<i64>,
}

/// What kind of thing an event is, in common terms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EventCategory {
    Closure,
    Construction,
    Maintenance,
    Incident,
    Weather,
    Other,
}

/// What an event does to the road between its start and its end,
/// as far as the provider's structured fields say.
/// Ramps closed at the event's start are said apart, by [`Event::closed_ramps`].
///
/// Only the provider module can judge this (it knows which of the provider's categories
/// mean a full closure), and it must not guess from free text:
/// a wrong closure sends drivers around a road that is open, or strands a destination.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoadEffect {
    /// The road is closed to all traffic in the event's direction,
    /// from the event's start to its end (at its start, when it has no end).
    Closed,
    /// The road is closed to all traffic in the event's direction at the event's start only.
    /// The event's end, if any, bounds the stretch the provider calls affected,
    /// which may be far longer than what is closed (a bridge closure reported over many miles),
    /// so nothing beyond the start point is closed.
    ClosedAtStart,
    /// Nothing the router should act on (lane closures, advisories, and anything unclear).
    /// The event may still close ramps ([`Event::closed_ramps`]).
    None,
}

/// Which way a ramp connects to the road an event is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RampKind {
    /// An exit: the ramp leaves the road's carriageway.
    OffRamp,
    /// An entrance: the ramp joins the road's carriageway.
    OnRamp,
}

/// A ramp closed to all traffic at an event's start point.
///
/// Only the ramp is closed: whether the road itself is closed is the event's
/// [`RoadEffect`], said apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct Ramp {
    pub kind: RampKind,
    /// The signed direction of the road's carriageway that the ramp leaves or joins
    /// (an off-ramp of southbound I-5 is `southbound`).
    /// [`Direction::Both`] or [`Direction::Unknown`] when that is what the provider says:
    /// such a ramp can't be put on either carriageway, and closes nothing.
    pub direction: Direction,
}

/// A closure, construction, an incident, or the like.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Event {
    /// The provider's stable name for the event, unique within the feed.
    pub id: String,
    pub category: EventCategory,
    /// The provider's own category, unchanged ("Pass Closure").
    pub provider_category: Option<String>,
    pub effect: RoadEffect,
    /// Ramps of the event's road closed at the event's start, each listed once.
    /// Like [`Self::effect`], only the provider's structured fields may say a ramp is closed,
    /// never its free text.
    #[serde(default)]
    pub closed_ramps: Vec<Ramp>,
    /// The provider's own priority, unchanged ("Highest").
    pub priority: Option<String>,
    pub start: RoadLocation,
    /// Where the event ends. `None` for an event at a point.
    pub end: Option<RoadLocation>,
    /// When the event takes effect, and stops. `None`: not stated (open-ended).
    pub starts_at: Option<i64>,
    pub ends_at: Option<i64>,
    pub updated_at: Option<i64>,
    pub headline: Option<String>,
    pub description: Option<String>,
    /// The provider's own line for the event, as `[lon, lat]` pairs in WGS84 degrees,
    /// in the provider's order. `None` when the provider gives none.
    /// It is the stretch the provider draws, which [`RoadEffect::ClosedAtStart`] says
    /// may be longer than what is closed.
    #[serde(default)]
    pub geometry: Option<Vec<[f64; 2]>>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_what_it_does_not_know() {
        assert!(matches!(
            Document::from_json(b"<html>"),
            Err(DocumentError::Json(_))
        ));
        assert!(matches!(
            Document::from_json(b"{}"),
            Err(DocumentError::Json(_))
        ));
        assert_eq!(
            Document::from_json(br#"{"format":"valinor_live_traffic_manifest","version":1}"#),
            Err(DocumentError::Format(
                "valinor_live_traffic_manifest".to_owned()
            ))
        );
        // A later version is refused by its number, even though its readings wouldn't parse.
        assert_eq!(
            Document::from_json(
                br#"{"format":"valinor_live_traffic","version":2,"provider":"odot",
                    "feed":"detectors","fetched_at":1800000000,"readings":{"moved":true}}"#
            ),
            Err(DocumentError::Version(2))
        );
        // This version with readings that don't parse is a broken document.
        assert!(matches!(
            Document::from_json(
                br#"{"format":"valinor_live_traffic","version":1,"provider":"odot",
                    "feed":"detectors","fetched_at":1800000000,"readings":{"moved":true}}"#
            ),
            Err(DocumentError::Json(_))
        ));
    }

    #[test]
    fn events_written_before_ramps_close_none() {
        // An event as written before `closed_ramps` existed: it reads, and closes no ramp.
        let bytes = br#"{"format":"valinor_live_traffic","version":1,"provider":"odot",
            "feed":"incidents","fetched_at":1800000000,"events":[{"id":"1",
            "category":"closure","provider_category":null,"effect":"none","priority":null,
            "start":{"road":"I5","direction":"southbound","milepost":null,"lat":45.5,
            "lon":-122.6,"description":null},"end":null,"starts_at":null,"ends_at":null,
            "updated_at":null,"headline":null,"description":null}]}"#;
        let document = Document::from_json(bytes).expect("a document");
        assert_eq!(document.events[0].closed_ramps, []);
        // And ramps round-trip by their common names.
        let mut event = document.events[0].clone();
        event.closed_ramps = vec![
            Ramp {
                kind: RampKind::OffRamp,
                direction: Direction::Southbound,
            },
            Ramp {
                kind: RampKind::OnRamp,
                direction: Direction::Unknown,
            },
        ];
        let json = serde_json::to_value(&event).expect("JSON");
        assert_eq!(
            json["closed_ramps"],
            serde_json::json!([
                {"kind": "off_ramp", "direction": "southbound"},
                {"kind": "on_ramp", "direction": "unknown"},
            ])
        );
        assert_eq!(
            serde_json::from_value::<Event>(json).expect("an event"),
            event
        );
    }
}
