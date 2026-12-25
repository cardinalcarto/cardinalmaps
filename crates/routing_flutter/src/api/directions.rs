//! Ferrostar's routing adapter, for Dart: the request to send for a trip, and the routes in
//! the answer.
//!
//! The adapter doesn't do the sending. Dart posts the request to the server, and offline it
//! can hand the same body to [`super::router::OfflineRouter::route`]; either way the answer's
//! bytes come back here.

use super::navigation::{ManeuverModifier, ManeuverType, NavLocation};
use crate::reroute::{self, Choices};
use crate::route_details::{
    LegElevation, LegTraffic, ProfileIntersection, ProfileLeg, RoadClasses, RouterLeg, RouterRun,
    StepRoad, WayShares, polyline_points, road_name, route_elevation, route_names, router_profile,
    speed_profile,
};
use ferrostar::models::{
    GeographicCoordinate, ManeuverModifier as FerrostarModifier,
    ManeuverType as FerrostarManeuverType, Route, RouteStep, UserLocation, Waypoint, WaypointKind,
};
use ferrostar::routing_adapters::error::ParsingError;
use ferrostar::routing_adapters::{RouteAdapter, RouteRequest, WellKnownRouteProvider};
use flutter_rust_bridge::frb;
use serde::de::IntoDeserializer;
use serde::de::value::Error as ValueError;
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::collections::HashMap;
use std::time::SystemTime;

/// How far off a trip's start is taken to be, in meters. Valhalla uses it to decide how sure
/// it can be of which side of the street the start is on.
const START_ACCURACY: f64 = 10.0;

/// Valhalla's costing for going on foot, and by wheelchair.
pub(crate) const PEDESTRIAN: &str = "pedestrian";

/// Valhalla's costing for going by bicycle.
const BICYCLE: &str = "bicycle";

/// How far apart the heights along a route are asked for, in meters.
///
/// The graph keeps a height at most every 32 m along a road, from a terrain model of 30 m
/// cells, so this is all the detail there is: a 500 m walk gets 18 heights, enough for a
/// profile, and no route gets fewer than it could. A long route gets more than a profile
/// some 350 px wide can show (3,300 for 100 km, about 20 kB of the answer), and the app
/// draws as many as it has room for. The climb is added up from all of them, so it
/// doesn't depend on how wide the profile is drawn.
const ELEVATION_INTERVAL: u32 = 30;

/// The shape attributes every request asks the router to annotate each leg with: the
/// four that Ferrostar's Valhalla adapter asks for in its own `filters` (in
/// `ferrostar::routing_adapters::valhalla`), which the request's options replace whole,
/// and the congestion, which Valinor gives only when it's asked for.
const SHAPE_ATTRIBUTES: [&str; 5] = [
    "shape_attributes.speed",
    "shape_attributes.speed_limit",
    "shape_attributes.time",
    "shape_attributes.length",
    "shape_attributes.congestion",
];

/// A point on the ground, in degrees.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionsPoint {
    pub lat: f64,
    pub lng: f64,
}

impl From<GeographicCoordinate> for DirectionsPoint {
    fn from(c: GeographicCoordinate) -> Self {
        Self {
            lat: c.lat,
            lng: c.lng,
        }
    }
}

impl From<DirectionsPoint> for GeographicCoordinate {
    fn from(p: DirectionsPoint) -> Self {
        Self {
            lat: p.lat,
            lng: p.lng,
        }
    }
}

/// One maneuver and the stretch of road after it.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectionsStep {
    /// What to do, in words.
    pub instruction: String,
    /// How far this step goes, in meters.
    pub distance: f64,
    /// How long this step takes, in seconds.
    pub duration: f64,
    /// The route number on motorways and the street name on other roads.
    /// Uses whichever is available if only one is given, or none if both are absent.
    pub road_name: Option<String>,
    /// What its maneuver is, broadly: a turn, a merge, the arrival. None if the answer
    /// didn't say, or said something this doesn't know.
    pub maneuver_type: Option<ManeuverType>,
    /// Which way its maneuver goes. None for one that goes no way in particular (a
    /// departure), or if the answer didn't say, or said something this doesn't know.
    pub maneuver_modifier: Option<ManeuverModifier>,
    /// Which exit to leave by, counting from the first after entering, if its maneuver
    /// is entering a roundabout and the answer says.
    pub roundabout_exit: Option<u8>,
}

impl DirectionsStep {
    /// `step`, with what else the answer said of it, if anything.
    fn new(step: &RouteStep, details: Option<StepDetails>) -> Self {
        let details = details.unwrap_or_default();
        Self {
            instruction: step.instruction.clone(),
            distance: step.distance,
            duration: step.duration,
            road_name: details.road_name,
            maneuver_type: details.maneuver_type,
            maneuver_modifier: details.maneuver_modifier,
            roundabout_exit: step.roundabout_exit_number,
        }
    }
}

/// What kind of way a run is on, for the tone it's drawn in. Which three a route's runs
/// are among goes by how it's travelled: a drive's are freeway, main road and street, a
/// ride's trail, bike lane and shared road, and a walk's path, sidewalk and stairs. How
/// Valinor's words for a road become these is `run_kind` in the crate's
/// `route_details.rs`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectionsRunKind {
    /// Driven, on a motorway or one of its ramps.
    Freeway,
    /// Driven, on a main road: a highway that isn't a motorway, or an arterial.
    MainRoad,
    /// Driven, on any smaller road.
    Street,
    /// Cycled, on a way without cars: a cycleway, a path, a track.
    Trail,
    /// Cycled, on a road, in a lane of its own, painted or protected.
    BikeLane,
    /// Cycled, on a road, among its traffic.
    SharedRoad,
    /// Walked, on a way without cars: a footpath, a trail, a pedestrian street.
    Path,
    /// Walked, along a street: on its sidewalk, a crossing, or the road itself.
    Sidewalk,
    /// Walked, up or down steps or an escalator.
    Stairs,
}

/// How heavy the traffic is on a segment of a route's line, as a router that reports
/// congestion says (OSRM's `annotation.congestion`, in words, or in Valhalla's numbers as
/// Valinor gives it). A router that doesn't know says nothing at all, which is no data
/// rather than any of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DirectionsCongestion {
    /// The router has traffic data for the route but not for this segment.
    Unknown,
    /// Traffic moves freely.
    Low,
    Moderate,
    Heavy,
    Severe,
}

/// Where each level begins on Valhalla's scale of congestion, which Valinor's OSRM
/// `annotation.congestion` is in (as mainline's is): a whole number for each segment, 0
/// where the router has nothing to say (no live traffic, and no estimate of its own), and
/// 1 (none) to 63 (the most) where it has. Each level runs up to where the next begins;
/// [`Severe`] runs up to 63.
///
/// Provisional: they match what our traffic conflator writes, which is 1 for free flow,
/// 17 for moderate, 32 for heavy, and 51 for stop-and-go. Valinor's own estimates (what
/// its control delays and traffic priors take off a road's default speed, on the same
/// scale) now fill in the scale between those, so the levels want revisiting.
///
/// [`Severe`]: DirectionsCongestion::Severe
const CONGESTION_LEVELS: [(u64, DirectionsCongestion); 4] = [
    (1, DirectionsCongestion::Low),
    (16, DirectionsCongestion::Moderate),
    (32, DirectionsCongestion::Heavy),
    (48, DirectionsCongestion::Severe),
];

/// The most congestion there is on Valhalla's scale ([`CONGESTION_LEVELS`]).
const MOST_CONGESTION: u64 = 63;

impl DirectionsCongestion {
    /// The word an answer gives it in; any word this doesn't know is [`Unknown`].
    ///
    /// [`Unknown`]: DirectionsCongestion::Unknown
    fn of(word: &str) -> Self {
        match word {
            "low" => Self::Low,
            "moderate" => Self::Moderate,
            "heavy" => Self::Heavy,
            "severe" => Self::Severe,
            _ => Self::Unknown,
        }
    }

    /// Its level for a number on Valhalla's scale ([`CONGESTION_LEVELS`]): [`Unknown`] for
    /// 0, which is no live traffic, and for any number past the scale.
    ///
    /// [`Unknown`]: DirectionsCongestion::Unknown
    fn of_number(number: u64) -> Self {
        if number > MOST_CONGESTION {
            return Self::Unknown;
        }
        CONGESTION_LEVELS
            .iter()
            .rev()
            .find(|(start, _)| number >= *start)
            .map_or(Self::Unknown, |(_, level)| *level)
    }

    /// Its level for a value of an answer's `annotation.congestion`: a word ([`of`]) or a
    /// whole number ([`of_number`]). Anything else is [`Unknown`].
    ///
    /// [`of`]: DirectionsCongestion::of
    /// [`of_number`]: DirectionsCongestion::of_number
    /// [`Unknown`]: DirectionsCongestion::Unknown
    fn of_value(value: &serde_json::Value) -> Self {
        match value {
            serde_json::Value::String(word) => Self::of(word),
            serde_json::Value::Number(number) => {
                number.as_u64().map_or(Self::Unknown, Self::of_number)
            }
            _ => Self::Unknown,
        }
    }

    /// It if traffic slows the way down there: moderate, heavy or severe.
    pub(crate) fn slowdown(self) -> Option<Self> {
        match self {
            Self::Moderate | Self::Heavy | Self::Severe => Some(self),
            Self::Unknown | Self::Low => None,
        }
    }
}

/// A stretch of a route that's all one kind of road at about one speed, in one level of
/// traffic where the router says. A route's runs follow one another from its start to its
/// end, and make its speed profile.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectionsRun {
    /// How long it takes, in seconds, with the turns along it.
    pub duration: f64,
    /// How far it goes, in meters.
    pub distance: f64,
    /// How fast the router expects it to go, in meters per second: its distance over its
    /// duration. Zero for a run that takes no time.
    pub speed: f64,
    /// Whether it's on a motorway.
    pub motorway: bool,
    /// Whether it's tolled.
    pub toll: bool,
    /// Whether it's a ferry crossing.
    pub ferry: bool,
    /// What kind of way it's on. None for a ferry crossing, and for every run of an
    /// answer from a router that doesn't say.
    pub kind: Option<DirectionsRunKind>,
    /// How heavy the traffic is on it, from a router that knows the traffic: moderate,
    /// heavy or severe all along it, or else [`Low`] if it's light all along it and
    /// [`Unknown`] if it's light or not known. None for every run of a route without
    /// traffic data. A drive from Valinor, the device's router included, has the router's
    /// own estimate where nothing is measured: what it expects signals, stop signs and the
    /// hour to cost.
    ///
    /// [`Low`]: DirectionsCongestion::Low
    /// [`Unknown`]: DirectionsCongestion::Unknown
    pub congestion: Option<DirectionsCongestion>,
}

/// How high a route is along the way.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectionsElevation {
    /// How far apart the heights are along the route, in meters.
    pub interval: f64,
    /// Meters above sea level: at the route's start, then every `interval` along it, and
    /// last at its end, which is less than an interval past the one before. At least two.
    pub heights: Vec<f32>,
    /// How far it climbs in all, in meters, not counting rises and dips of under 3 m,
    /// which are as likely the terrain model's ripple as the road's.
    pub climb: f64,
    /// How far it descends in all, in meters, counted the same way.
    pub descent: f64,
}

/// The kind of sign a country posts its speed limits on, as Valhalla says for each step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeedLimitSign {
    /// The United States' (and a few others'): a white rectangle reading "Speed limit"
    /// over the number.
    Mutcd,
    /// The Vienna Convention's, as in most of the world: a red ring around the number.
    Vienna,
}

/// The unit a country's speed-limit signs are in, as Valhalla says for each step.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SpeedLimitUnit {
    KilometersPerHour,
    MilesPerHour,
}

/// How a step's speed limits are signed where it is: what Valhalla's OSRM answer gives
/// each step as `speedLimitSign` and `speedLimitUnit`, which Ferrostar's parser drops.
/// Dart has them on each `NavStep`.
#[frb(ignore)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct StepSigns {
    pub(crate) sign: Option<SpeedLimitSign>,
    pub(crate) unit: Option<SpeedLimitUnit>,
}

/// The little of an OSRM answer that Ferrostar's parser leaves out and the app wants:
/// each step's speed-limit sign and unit, its road, its maneuver and the classes of its
/// intersections, and each leg's annotation and, from Valinor, its details. Everything
/// else in the answer is skipped.
#[derive(Deserialize)]
struct OsrmAnswer {
    #[serde(default)]
    routes: Vec<OsrmRoute>,
}

#[derive(Deserialize)]
struct OsrmRoute {
    /// The whole line, as a polyline: only how many points it has is read here.
    #[serde(default)]
    geometry: String,
    #[serde(default)]
    legs: Vec<OsrmLeg>,
}

#[derive(Deserialize)]
struct OsrmLeg {
    #[serde(default)]
    steps: Vec<OsrmStep>,
    /// The countries the leg passes through, which its intersections refer to.
    #[serde(default)]
    admins: Vec<OsrmAdmin>,
    annotation: Option<OsrmAnnotation>,
    /// Meters.
    #[serde(default)]
    distance: f64,
    /// What Valinor adds when asked (`valinor_leg_details`); an older Valinor, or
    /// another router, has none.
    valinor_details: Option<OsrmLegDetails>,
}

/// A leg's `valinor_details` (see `valinor/docs/osrm-leg-details.md`).
#[derive(Deserialize)]
struct OsrmLegDetails {
    /// The leg's roads from its start to its end.
    #[serde(default)]
    runs: Vec<OsrmRun>,
    /// How far apart `elevation`'s heights are, in meters; none without elevation.
    elevation_interval: Option<f64>,
    /// Meters above sea level along the leg.
    #[serde(default)]
    elevation: Vec<f32>,
}

/// One of a leg's runs. A word this doesn't know reads as it comes, and one that's
/// missing as empty, which is no kind of road.
#[derive(Deserialize)]
struct OsrmRun {
    /// Seconds.
    #[serde(default)]
    duration: f64,
    /// Meters.
    #[serde(default)]
    distance: f64,
    #[serde(default)]
    travel_mode: String,
    #[serde(default)]
    road_class: String,
    #[serde(default, rename = "use")]
    road_use: String,
    cycle_lane: Option<String>,
    #[serde(default)]
    toll: bool,
}

impl<'a> From<&'a OsrmRun> for RouterRun<'a> {
    fn from(run: &'a OsrmRun) -> Self {
        Self {
            duration: run.duration,
            distance: run.distance,
            travel_mode: &run.travel_mode,
            road_class: &run.road_class,
            road_use: &run.road_use,
            cycle_lane: run.cycle_lane.as_deref(),
            toll: run.toll,
        }
    }
}

#[derive(Deserialize)]
struct OsrmAdmin {
    iso_3166_1: Option<String>,
}

/// A leg's `annotation`: a value for each segment of its line.
#[derive(Deserialize)]
struct OsrmAnnotation {
    /// Seconds, without the time turns take.
    #[serde(default)]
    duration: Vec<f64>,
    /// Meters.
    #[serde(default)]
    distance: Vec<f64>,
    /// A level for each segment, from a router that reports congestion: OSRM's words
    /// (`unknown`, `low`, `moderate`, `heavy` or `severe`), or Valhalla's numbers, as
    /// Valinor gives them when asked (see [`DirectionsCongestion::of_value`]). None from
    /// one that doesn't. Read as any JSON at all, so that congestion this can't read
    /// leaves the rest of the answer read.
    congestion: Option<serde_json::Value>,
}

#[derive(Deserialize)]
struct OsrmStep {
    /// The street's names, `; `-separated; empty if it has none.
    #[serde(default)]
    name: String,
    /// The road's route numbers, `; `-separated.
    #[serde(rename = "ref")]
    refs: Option<String>,
    /// Meters.
    #[serde(default)]
    distance: f64,
    #[serde(default)]
    intersections: Vec<OsrmIntersection>,
    #[serde(rename = "speedLimitSign")]
    sign: Option<String>,
    #[serde(rename = "speedLimitUnit")]
    unit: Option<String>,
    maneuver: Option<OsrmManeuver>,
}

/// A step's `maneuver`, as far as its words for what it is. Ferrostar reads the same
/// words only of the banners, which are about the step after.
#[derive(Deserialize)]
struct OsrmManeuver {
    /// `turn`, `depart`, `off ramp` and so on.
    #[serde(rename = "type")]
    kind: Option<String>,
    /// `left`, `slight right`, `uturn` and so on.
    modifier: Option<String>,
}

impl OsrmManeuver {
    /// What it is, broadly; none if it doesn't say or the word is one Ferrostar doesn't
    /// have. The words are OSRM's, which Ferrostar's own type reads.
    fn maneuver_type(&self) -> Option<ManeuverType> {
        let kind = self.kind.as_deref()?.into_deserializer();
        FerrostarManeuverType::deserialize::<serde::de::value::StrDeserializer<ValueError>>(kind)
            .ok()
            .map(Into::into)
    }

    /// Which way it goes; none if it doesn't say or the word is one Ferrostar doesn't
    /// have.
    fn modifier(&self) -> Option<ManeuverModifier> {
        let modifier = self.modifier.as_deref()?.into_deserializer();
        FerrostarModifier::deserialize::<serde::de::value::StrDeserializer<ValueError>>(modifier)
            .ok()
            .map(Into::into)
    }
}

#[derive(Deserialize)]
struct OsrmIntersection {
    /// The index of its point in the leg's line.
    geometry_index: Option<usize>,
    /// The index of its country in the leg's `admins`.
    admin_index: Option<usize>,
    /// What the road leaving it is: `toll`, `motorway`, `ferry` and others.
    #[serde(default)]
    classes: Vec<String>,
    /// Seconds the turn onto the road leaving it takes.
    #[serde(default)]
    turn_duration: f64,
}

impl From<&OsrmStep> for StepSigns {
    fn from(step: &OsrmStep) -> Self {
        Self {
            sign: match step.sign.as_deref() {
                Some("mutcd") => Some(SpeedLimitSign::Mutcd),
                Some("vienna") => Some(SpeedLimitSign::Vienna),
                _ => None,
            },
            unit: match step.unit.as_deref() {
                Some("km/h") => Some(SpeedLimitUnit::KilometersPerHour),
                Some("mph") => Some(SpeedLimitUnit::MilesPerHour),
                _ => None,
            },
        }
    }
}

impl OsrmLeg {
    /// The first intersection describes the road leaving the maneuver.
    fn step_details(&self, step: &OsrmStep) -> StepDetails {
        let start = step.intersections.first();
        let classes = start
            .map(|i| RoadClasses::of(&i.classes))
            .unwrap_or_default();
        let country = start
            .and_then(|intersection| self.admins.get(intersection.admin_index?))
            .and_then(|admin| admin.iso_3166_1.as_deref());
        let maneuver = step.maneuver.as_ref();
        StepDetails {
            signs: step.into(),
            motorway: classes.motorway,
            road_name: road_name(
                &step.name,
                step.refs.as_deref(),
                classes,
                country == Some("US"),
            ),
            maneuver_type: maneuver.and_then(OsrmManeuver::maneuver_type),
            maneuver_modifier: maneuver.and_then(OsrmManeuver::modifier),
        }
    }

    /// How many segments the leg's line has, by its annotation; none without one.
    fn segments(&self) -> usize {
        self.annotation.as_ref().map_or(0, |annotation| {
            annotation.duration.len().max(annotation.distance.len())
        })
    }

    /// The leg's congestion, one for each of its segments, if it has a list of them with
    /// one for each.
    fn congestion(&self) -> Option<Vec<DirectionsCongestion>> {
        let levels = self.annotation.as_ref()?.congestion.as_ref()?.as_array()?;
        (levels.len() == self.segments())
            .then(|| levels.iter().map(DirectionsCongestion::of_value).collect())
    }

    /// The leg as its speed profile needs it, with `congestion` for each segment of its
    /// line, or none. A leg with an intersection that doesn't say where on the line it is
    /// can't have its annotation matched to its roads, so it's given as one with no
    /// annotation.
    fn profile(&self, congestion: Vec<DirectionsCongestion>) -> ProfileLeg {
        let intersections: Option<Vec<ProfileIntersection>> = self
            .steps
            .iter()
            .flat_map(|step| &step.intersections)
            .map(|intersection| {
                Some(ProfileIntersection {
                    geometry_index: intersection.geometry_index?,
                    classes: RoadClasses::of(&intersection.classes),
                    turn_duration: intersection.turn_duration,
                })
            })
            .collect();
        match (&self.annotation, intersections) {
            (Some(annotation), Some(intersections)) => ProfileLeg {
                durations: annotation.duration.clone(),
                distances: annotation.distance.clone(),
                intersections,
                congestion,
            },
            _ => ProfileLeg::default(),
        }
    }

    /// The leg's elevation, if Valinor gave it.
    fn elevation(&self) -> Option<LegElevation<'_>> {
        let details = self.valinor_details.as_ref()?;
        Some(LegElevation {
            interval: details.elevation_interval?,
            heights: &details.elevation,
            length: self.distance,
        })
    }
}

impl OsrmRoute {
    /// The route's congestion, one for each segment of its line, from its start to its
    /// end: each leg's, and [`Unknown`] all along a leg that has none or doesn't have one
    /// for each of its segments, if any leg has some. Empty if none has, or if all of it
    /// is [`Unknown`], or if they don't add up to a value for each segment of the route's
    /// line, so they can't be placed on it.
    ///
    /// Congestion that's all unknown is none: Valinor answers with 0 all along a route
    /// it has no live traffic for, as it does for every free route, and such a route is
    /// to look and read exactly as one from a router that says nothing.
    ///
    /// [`Unknown`]: DirectionsCongestion::Unknown
    fn congestion(&self) -> Vec<DirectionsCongestion> {
        let legs: Vec<Option<Vec<DirectionsCongestion>>> =
            self.legs.iter().map(OsrmLeg::congestion).collect();
        let known = |levels: &Vec<DirectionsCongestion>| {
            levels
                .iter()
                .any(|&level| level != DirectionsCongestion::Unknown)
        };
        if !legs.iter().flatten().any(known) {
            return Vec::new();
        }
        let congestion: Vec<DirectionsCongestion> = legs
            .into_iter()
            .zip(&self.legs)
            .flat_map(|(congestion, leg)| {
                congestion.unwrap_or_else(|| vec![DirectionsCongestion::Unknown; leg.segments()])
            })
            .collect();
        if congestion.len() + 1 != polyline_points(&self.geometry) {
            return Vec::new();
        }
        congestion
    }

    /// Each leg's part of the route's `congestion` ([`OsrmRoute::congestion`]): the next
    /// of it for each of the leg's segments, in order. None for every leg if the route has
    /// none.
    fn leg_congestion<'c>(
        &self,
        congestion: &'c [DirectionsCongestion],
    ) -> Vec<Option<&'c [DirectionsCongestion]>> {
        if congestion.is_empty() {
            return vec![None; self.legs.len()];
        }
        let mut rest = congestion;
        self.legs
            .iter()
            .map(|leg| {
                let (this, after) = rest.split_at(leg.segments().min(rest.len()));
                rest = after;
                Some(this)
            })
            .collect()
    }

    /// The route's speed profile: from Valinor's own runs if every leg has them, else
    /// from the legs' annotations and their intersections' classes, as for a router that
    /// has no such runs. Either way the runs are split where the traffic changes if the
    /// route has `congestion` (see [`OsrmRoute::congestion`]): Valinor's are placed on
    /// the segments the congestion is for ([`router_profile`]).
    fn runs(&self, congestion: &[DirectionsCongestion]) -> Vec<DirectionsRun> {
        let details: Option<Vec<&OsrmLegDetails>> = self
            .legs
            .iter()
            .map(|leg| leg.valinor_details.as_ref())
            .collect();
        let congestion = self.leg_congestion(congestion);
        match details {
            Some(details) if !details.is_empty() => {
                let legs: Vec<RouterLeg> = self
                    .legs
                    .iter()
                    .zip(details)
                    .zip(congestion)
                    .map(|((leg, details), congestion)| RouterLeg {
                        runs: details.runs.iter().map(RouterRun::from).collect(),
                        traffic: congestion.map(|congestion| {
                            let annotation = leg.annotation.as_ref();
                            LegTraffic {
                                congestion,
                                durations: annotation.map_or(&[], |a| &a.duration),
                                distances: annotation.map_or(&[], |a| &a.distance),
                            }
                        }),
                    })
                    .collect();
                router_profile(&legs)
            }
            _ => {
                let legs: Vec<ProfileLeg> = self
                    .legs
                    .iter()
                    .zip(congestion)
                    .map(|(leg, congestion)| leg.profile(congestion.unwrap_or_default().to_vec()))
                    .collect();
                speed_profile(&legs)
            }
        }
    }

    /// The route's elevation, if Valinor gave every leg's.
    fn elevation(&self) -> Option<DirectionsElevation> {
        let legs: Vec<Option<LegElevation>> = self.legs.iter().map(OsrmLeg::elevation).collect();
        route_elevation(&legs)
    }
}

/// What the answer says of one step that Ferrostar's parser drops.
#[frb(ignore)]
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct StepDetails {
    pub(crate) signs: StepSigns,
    motorway: bool,
    /// What a driver calls the road it's on, if anything.
    pub(crate) road_name: Option<String>,
    /// What its maneuver is, if the answer said in words this knows.
    pub(crate) maneuver_type: Option<ManeuverType>,
    /// Which way its maneuver goes, likewise.
    pub(crate) maneuver_modifier: Option<ManeuverModifier>,
}

/// What the answer says of one route that Ferrostar's parser drops, and what's worked
/// out from that.
#[frb(ignore)]
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct RouteDetails {
    /// Step by step as Ferrostar lays a route's steps out: every leg's, in order.
    pub(crate) steps: Vec<StepDetails>,
    /// The roads the route is named after, in the order they're travelled
    /// ([`route_names`]).
    pub(crate) road_names: Vec<String>,
    /// Every class any of its intersections has.
    pub(crate) classes: RoadClasses,
    /// Its speed profile ([`OsrmRoute::runs`]).
    pub(crate) runs: Vec<DirectionsRun>,
    /// Its elevation, if the answer gave it.
    pub(crate) elevation: Option<DirectionsElevation>,
    /// Its congestion along its line ([`OsrmRoute::congestion`]).
    pub(crate) congestion: Vec<DirectionsCongestion>,
}

/// Each route's [`RouteDetails`] in an OSRM answer's `body`, in the answer's order. Empty
/// if the answer doesn't parse, which leaves every route without them.
fn route_details(body: &[u8]) -> Vec<RouteDetails> {
    let Ok(answer) = serde_json::from_slice::<OsrmAnswer>(body) else {
        return Vec::new();
    };
    let mut routes: Vec<RouteDetails> = Vec::with_capacity(answer.routes.len());
    // Each route's steps as naming it needs them. The routes are named together, so
    // that those the answer gives side by side are told apart.
    let mut roads: Vec<Vec<StepRoad>> = Vec::with_capacity(answer.routes.len());
    for route in &answer.routes {
        let mut details = RouteDetails::default();
        let mut route_roads = Vec::new();
        for leg in &route.legs {
            for step in &leg.steps {
                let step_details = leg.step_details(step);
                route_roads.push(StepRoad {
                    name: step_details.road_name.clone(),
                    length: step.distance,
                });
                details.steps.push(step_details);
                for intersection in &step.intersections {
                    details.classes = details.classes.or(RoadClasses::of(&intersection.classes));
                }
            }
        }
        details.congestion = route.congestion();
        details.runs = route.runs(&details.congestion);
        details.elevation = route.elevation();
        routes.push(details);
        roads.push(route_roads);
    }
    for (details, road_names) in routes.iter_mut().zip(route_names(&roads)) {
        details.road_names = road_names;
    }
    routes
}

/// A route as Ferrostar parsed it, whole: what navigation follows. Opaque to Dart.
///
/// [`DirectionsRoute`] summarizes it for the directions sheet; navigation starts from this,
/// so it follows exactly the route the sheet showed.
#[frb(opaque)]
#[derive(Clone, Debug)]
pub struct NavigableRoute {
    pub(crate) route: Route,
    /// Alternate shapes seen so far. Logs only need the route actually navigated.
    pub(crate) choices: Choices,
    /// The locale its instructions are in, as [`valhalla_language`] resolved the one asked
    /// for: what the announcements are spoken in.
    pub(crate) language: &'static str,
    /// How each of the route's steps has its speed limits signed, one for each of
    /// `route.steps`; or none at all if the answer didn't say for every step.
    pub(crate) signs: Vec<StepSigns>,
}

impl NavigableRoute {
    /// How the step at `index` has its speed limits signed; unsaid if the answer didn't.
    pub(crate) fn step_signs(&self, index: usize) -> StepSigns {
        self.signs.get(index).copied().unwrap_or_default()
    }
}

/// The version of the format [`NavigableRoute::to_log_json`] writes. A reader refuses any
/// other rather than misread it.
const LOG_JSON_VERSION: u32 = 1;

/// A route as a session log keeps it, for writing: the whole of a [`NavigableRoute`], so a
/// replay follows exactly the route the trip did.
#[derive(Serialize)]
struct LoggedRoute<'a> {
    version: u32,
    /// Through Ferrostar's own serde representation.
    route: &'a Route,
    /// The locale tag, which [`valhalla_language`] gives back as itself.
    language: &'a str,
    signs: &'a [StepSigns],
}

/// A route a session log kept, as read back.
#[derive(Deserialize)]
struct LoadedRoute {
    route: Route,
    language: String,
    signs: Vec<StepSigns>,
}

/// Just the version of a route a session log kept, read before the rest, so a route of
/// another version is refused for its version rather than for whatever else changed.
#[derive(Deserialize)]
struct LoggedVersion {
    version: u32,
}

impl NavigableRoute {
    /// The route as a session log keeps it.
    pub(crate) fn to_log_json(&self) -> Vec<u8> {
        let logged = LoggedRoute {
            version: LOG_JSON_VERSION,
            route: &self.route,
            language: self.language,
            signs: &self.signs,
        };
        // Serializing to JSON fails only for a map with keys that aren't strings or a
        // value whose `Serialize` errs. A route's maps are keyed by strings, and nothing
        // in it serializes itself by hand but its incidents' times, which are always
        // representable.
        serde_json::to_vec(&logged).expect("a route always serializes to JSON")
    }

    /// The route a session log kept. Not part of the Dart API.
    ///
    /// Errs for anything [`Self::to_log_json`] wouldn't have written: bytes that aren't
    /// such a route, a version other than its own, or a language the router doesn't have.
    #[frb(ignore)]
    pub fn from_log_json(bytes: &[u8]) -> Result<NavigableRoute, String> {
        let LoggedVersion { version } = serde_json::from_slice(bytes)
            .map_err(|error| format!("not a logged route: {error}"))?;
        if version != LOG_JSON_VERSION {
            return Err(format!(
                "unsupported logged route version {version} (expected {LOG_JSON_VERSION})"
            ));
        }
        let LoadedRoute {
            route,
            language,
            signs,
        } = serde_json::from_slice(bytes)
            .map_err(|error| format!("not a logged route: {error}"))?;
        // A route's language is always one the resolver gives back as itself; anything
        // else it would turn into another language, which the route isn't in.
        let resolved = valhalla_language(&language);
        if resolved != language {
            return Err(format!("unknown route language {language:?}"));
        }
        Ok(NavigableRoute {
            route,
            language: resolved,
            choices: Choices::default(),
            signs,
        })
    }
}

impl NavigableRoute {
    /// The locale the route's banners and announcements are in, a BCP-47 tag such as
    /// `pt-PT`: the nearest Valhalla has to the language asked for, which may not be it, so
    /// the voice that speaks them is chosen from this rather than from the device's.
    ///
    /// `#[frb(sync)]`: it's a field.
    #[frb(sync)]
    pub fn language(&self) -> String {
        self.language.to_owned()
    }
}

/// A way to get there.
///
/// Not `PartialEq`: Ferrostar's [`Route`] isn't, and Dart compares routes by identity.
/// `non_opaque`, since flutter_rust_bridge would otherwise make it opaque for its opaque
/// field, and Dart reads the rest of it as plain data.
#[frb(non_opaque)]
#[derive(Clone, Debug)]
pub struct DirectionsRoute {
    /// The line it follows.
    pub geometry: Vec<DirectionsPoint>,
    /// How far it goes, in meters.
    pub distance: f64,
    /// How long it takes, in seconds.
    pub duration: f64,
    pub steps: Vec<DirectionsStep>,
    /// The roads to call it by, in the order they're travelled, such as "I-5 North" then
    /// "Mercer Street": the roads that make up most of it, with more where it would
    /// otherwise be called the same as another of the routes it came with. Empty if none
    /// of its roads has a name, or the answer didn't say.
    pub road_names: Vec<String>,
    /// Whether any of it is tolled.
    pub has_toll: bool,
    /// Whether any of it is a ferry crossing.
    pub has_ferry: bool,
    /// Whether any of it is on a motorway.
    pub has_motorway: bool,
    /// Its speed profile: the runs it's made of, from its start to its end.
    ///
    /// From Valinor, which says what each of a route's roads is, every run has a `kind`
    /// (but a ferry crossing), is tolled only where the road is, and the runs' durations
    /// and distances add up to the route's, to the millisecond and within a meter.
    ///
    /// From a router that doesn't say (an older Valinor, or Valhalla), the runs are made
    /// from the route's line instead: none has a `kind`, a run is tolled wherever the
    /// maneuver it's part of is tolled at all, and they add up to the route's to within a
    /// fraction of a percent, since they're measured along the line and the route's own
    /// totals from its roads' lengths in whole meters. Empty if that answer has no
    /// annotation to make them from.
    pub runs: Vec<DirectionsRun>,
    /// How high it is along the way, and how far it climbs. None if the answer didn't
    /// say, which it does only from Valinor, for a ride or a walk, where the map it
    /// routes on has elevation.
    pub elevation: Option<DirectionsElevation>,
    /// The share of its distance, 0 to 1, on trails if it's a ride, or on paths if it's a
    /// walk. Nothing if its runs have no kinds.
    #[frb(default = 0.0)]
    pub trail_share: f64,
    /// The share of its distance, 0 to 1, in bike lanes. Nothing if its runs have no
    /// kinds.
    #[frb(default = 0.0)]
    pub bike_lane_share: f64,
    /// Whether any of it is stairs. False if its runs have no kinds.
    #[frb(default = false)]
    pub has_stairs: bool,
    /// How heavy the traffic is along it, one for each segment of [`geometry`], segment
    /// `k` running from point `k` to point `k + 1`; from a router that knows the traffic.
    /// Empty without traffic data, which is no data, not light traffic: a route from a
    /// router that doesn't say, and one whose congestion doesn't line up with its line.
    ///
    /// [`geometry`]: DirectionsRoute::geometry
    #[frb(default = "const []")]
    pub congestion: Vec<DirectionsCongestion>,
    /// The whole route, to navigate.
    pub navigable: NavigableRoute,
}

impl DirectionsRoute {
    /// `route`, its instructions in `language`, with what else the answer said of it.
    /// `details.steps` are used only if there's one for each of the route's steps: if
    /// not, no step has signs, a road name or a maneuver, rather than some other step's.
    fn new(mut route: Route, language: &'static str, details: RouteDetails) -> Self {
        let mut step_details = details.steps;
        if step_details.len() != route.steps.len() {
            step_details.clear();
        }
        // Ferrostar only reads `name`. Give navigation the same motorway label as the sheet.
        for (step, details) in route.steps.iter_mut().zip(&step_details) {
            if details.motorway {
                step.road_name.clone_from(&details.road_name);
            }
        }
        let signs = step_details.iter().map(|step| step.signs).collect();
        let mut step_details = step_details.into_iter();
        let shares = WayShares::of(&details.runs);
        Self {
            geometry: route.geometry.iter().copied().map(Into::into).collect(),
            distance: route.distance,
            // Ferrostar's routes have no total of their own.
            duration: route.steps.iter().map(|step| step.duration).sum(),
            steps: route
                .steps
                .iter()
                .map(|step| DirectionsStep::new(step, step_details.next()))
                .collect(),
            road_names: details.road_names,
            has_toll: details.classes.toll,
            has_ferry: details.classes.ferry,
            has_motorway: details.classes.motorway,
            runs: details.runs,
            elevation: details.elevation,
            trail_share: shares.trail,
            bike_lane_share: shares.bike_lane,
            has_stairs: shares.stairs,
            congestion: details.congestion,
            navigable: NavigableRoute {
                route,
                choices: Choices::default(),
                language,
                signs,
            },
        }
    }
}

/// An HTTP POST to make.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectionsRequest {
    pub url: String,
    pub headers: HashMap<String, String>,
    pub body: Vec<u8>,
}

/// What kind of problem left no routes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DirectionsErrorKind {
    /// The router found no way between the two points, or no road near one of them.
    NoRoute,
    /// The request couldn't be made, or the answer wasn't understood.
    Failed,
}

/// Why there are no routes.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectionsError {
    /// What kind of problem it is.
    pub kind: DirectionsErrorKind,
    /// A description for logs.
    pub message: String,
}

impl DirectionsError {
    pub(crate) fn failed(error: impl ToString) -> Self {
        Self {
            kind: DirectionsErrorKind::Failed,
            message: error.to_string(),
        }
    }
}

/// Answers from the router that mean there's no way to get there, as opposed to something
/// having gone wrong.
const NO_ROUTE_CODES: [&str; 3] = ["NoRoute", "NoSegment", "DistanceExceeded"];

impl From<ParsingError> for DirectionsError {
    fn from(error: ParsingError) -> Self {
        let kind = match &error {
            ParsingError::InvalidStatusCode { code, .. }
                if NO_ROUTE_CODES.contains(&code.as_str()) =>
            {
                DirectionsErrorKind::NoRoute
            }
            _ => DirectionsErrorKind::Failed,
        };
        Self {
            kind,
            message: error.to_string(),
        }
    }
}

/// The units a route's instructions give distances in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DistanceUnits {
    Kilometers,
    Miles,
}

impl DistanceUnits {
    /// Valhalla's name for them.
    fn valhalla(self) -> &'static str {
        match self {
            DistanceUnits::Kilometers => "kilometers",
            DistanceUnits::Miles => "miles",
        }
    }
}

/// The language Valhalla has instructions in that's nearest `tag` (a BCP-47 tag such as
/// `es-MX`): the tag's own locale if it has one, else its language's (`es-ES`), else `en-US`.
///
/// Valhalla matches a request's language exactly against its locales and their aliases,
/// and answers any other in `en-US` without saying so, so `es-MX` as it stands would get
/// English. The locales are Ilúvatar's, which are the router's own.
fn valhalla_language(tag: &str) -> &'static str {
    let language = tag.split(['-', '_']).next().unwrap_or(tag);
    illuvatar::locale_tag(tag)
        .or_else(|| illuvatar::locale_tag(language))
        .unwrap_or("en-US")
}

/// Ferrostar's adapter for one way of traveling. Opaque to Dart.
#[frb(opaque)]
pub struct DirectionsAdapter {
    adapter: RouteAdapter,
    /// The locale asked for, which the routes it reads are in.
    language: &'static str,
}

impl DirectionsAdapter {
    /// An adapter for a Valhalla server's route endpoint and a costing such as `auto`,
    /// asking for up to `alternates` routes besides the best one, with instructions in
    /// `language` (a BCP-47 tag such as `pt-PT`, as [`valhalla_language`] resolves it) and
    /// distances in `units`. With `wheelchair`, the routes are ones a wheelchair can take:
    /// Valhalla's `pedestrian` costing of type `wheelchair`, which is the only costing it
    /// goes with.
    ///
    /// Every request asks Valinor for its legs' details (`valinor_leg_details`), which
    /// the routes' runs are made from, and a ride or a walk for its elevation too, every
    /// 30 m ([`ELEVATION_INTERVAL`]): a drive's row draws its speeds, not its hills. A
    /// router that has no such details ignores the one and answers the other with
    /// nothing, and the routes are read as they were before there were any.
    ///
    /// Every request departs now (`"date_time": {"type": 0}`), which the router takes as
    /// the moment it gets the request, so an adapter kept for later never sends a stale
    /// time: with a time the router uses its speeds for that time of day (historical, and
    /// live with `auto_traffic`), which it doesn't without one. And every request sets
    /// `prioritize_bidirectional`, so a timed request keeps the bidirectional search and
    /// its alternates rather than a time-dependent search's single route. Ferrostar sets
    /// neither; a reroute ([`Self::request_through`]) carries both, as any request does.
    #[frb(sync)]
    pub fn valhalla(
        endpoint_url: String,
        costing: String,
        alternates: u32,
        language: String,
        units: DistanceUnits,
        wheelchair: bool,
    ) -> Result<DirectionsAdapter, DirectionsError> {
        let language = valhalla_language(&language);
        // Ferrostar sets each of these keys at the top of the request, over its own.
        let mut options = json!({
            "alternates": alternates,
            "language": language,
            "units": units.valhalla(),
            "valinor_leg_details": true,
            // Depart now, as the router reckons it when the request arrives.
            "date_time": { "type": 0 },
            // Alternates for a timed request too.
            "prioritize_bidirectional": true,
        });
        if costing == BICYCLE || costing == PEDESTRIAN {
            options["elevation_interval"] = json!(ELEVATION_INTERVAL);
        }
        if wheelchair {
            if costing != PEDESTRIAN {
                return Err(DirectionsError::failed(format!(
                    "a wheelchair route needs {PEDESTRIAN} costing, not {costing}"
                )));
            }
            options["costing_options"] = json!({ (PEDESTRIAN): { "type": "wheelchair" } });
        }
        // Ferrostar's filter, with the congestion too ([`SHAPE_ATTRIBUTES`]).
        options["filters"] = json!({ "action": "include", "attributes": SHAPE_ATTRIBUTES });
        let adapter =
            RouteAdapter::from_well_known_route_provider(WellKnownRouteProvider::Valhalla {
                endpoint_url,
                profile: costing,
                options_json: Some(options.to_string()),
            })
            .map_err(DirectionsError::failed)?;
        Ok(Self { adapter, language })
    }

    /// The request for routes from `from` to `to`.
    #[frb(sync)]
    pub fn request(
        &self,
        from: DirectionsPoint,
        to: DirectionsPoint,
    ) -> Result<DirectionsRequest, DirectionsError> {
        let start = UserLocation {
            coordinates: from.into(),
            horizontal_accuracy: START_ACCURACY,
            course_over_ground: None,
            timestamp: SystemTime::now(),
            speed: None,
        };
        let end = Waypoint {
            coordinate: to.into(),
            kind: WaypointKind::Break,
            properties: None,
        };
        self.request_through(start, vec![end])
    }

    /// The request for a route from `start` through `waypoints`, the last its end.
    pub(crate) fn request_through(
        &self,
        start: UserLocation,
        waypoints: Vec<Waypoint>,
    ) -> Result<DirectionsRequest, DirectionsError> {
        let request = self
            .adapter
            .generate_request(start, waypoints)
            .map_err(DirectionsError::failed)?;
        match request {
            RouteRequest::HttpPost { url, headers, body } => {
                Ok(DirectionsRequest { url, headers, body })
            }
            RouteRequest::HttpGet { url, .. } => Err(DirectionsError::failed(format!(
                "expected a POST to {url}, not a GET"
            ))),
        }
    }

    /// The routes in an answer's body, the best first.
    ///
    /// Not `#[frb(sync)]`: an answer can be megabytes of JSON, so this runs off the UI
    /// thread. The status of the answer doesn't matter, since an error's body says what
    /// went wrong.
    ///
    /// Ferrostar's parser reads the routes; the answer is read again only for what it
    /// leaves out: each step's speed-limit sign and unit, its road and its maneuver, and
    /// what the intersections' classes and the legs' annotations and details say of each
    /// route, which is whether it has tolls, a ferry or a motorway, its speed profile,
    /// and its elevation. The routes
    /// are named here too, together, so that no two are called the same if their roads
    /// can tell them apart.
    pub fn parse(&self, body: Vec<u8>) -> Result<Vec<DirectionsRoute>, DirectionsError> {
        let details = route_details(&body);
        let routes = self.adapter.parse_response(body)?;
        let choices = Choices::planning(&routes);
        let mut details = details.into_iter();
        Ok(routes
            .into_iter()
            .zip(choices)
            .map(|(route, choices)| {
                let mut result =
                    DirectionsRoute::new(route, self.language, details.next().unwrap_or_default());
                result.navigable.choices = choices;
                result
            })
            .collect())
    }

    /// Choose a fresh route using the trip at request time. Only the winner and
    /// its instructions cross the bridge, even on a large alternate search.
    pub fn parse_reroute(
        &self,
        body: Vec<u8>,
        previous: &NavigableRoute,
        geometry_index: u32,
        origin: NavLocation,
        fixes: Vec<NavLocation>,
    ) -> Result<DirectionsRoute, DirectionsError> {
        let details = route_details(&body);
        let mut routes = self.adapter.parse_response(body)?;
        if routes.is_empty() {
            return Err(DirectionsError::failed(
                "the router answered with no routes",
            ));
        }
        let index = reroute::choose(previous, geometry_index as usize, origin, &fixes, &routes);
        let mut result = DirectionsRoute::new(
            // Keep the server's order among the remaining alternatives.
            routes.remove(index),
            self.language,
            details.into_iter().nth(index).unwrap_or_default(),
        );
        result.navigable.choices = previous.choices.rerouted(origin, routes);
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn adapter() -> DirectionsAdapter {
        DirectionsAdapter::valhalla(
            "http://router/route".into(),
            "bicycle".into(),
            2,
            "es-MX".into(),
            DistanceUnits::Miles,
            false,
        )
        .unwrap()
    }

    fn walking(wheelchair: bool) -> Result<DirectionsAdapter, DirectionsError> {
        DirectionsAdapter::valhalla(
            "http://router/route".into(),
            "pedestrian".into(),
            3,
            "en-US".into(),
            DistanceUnits::Kilometers,
            wheelchair,
        )
    }

    fn body(adapter: DirectionsAdapter) -> serde_json::Value {
        serde_json::from_slice(&adapter.request(FROM, TO).unwrap().body).unwrap()
    }

    const FROM: DirectionsPoint = DirectionsPoint {
        lat: 10.5,
        lng: 20.25,
    };
    const TO: DirectionsPoint = DirectionsPoint {
        lat: 11.75,
        lng: 21.5,
    };

    #[test]
    fn the_request_is_a_post_of_ferrostars_valhalla_body() {
        let request = adapter().request(FROM, TO).unwrap();
        assert_eq!(request.url, "http://router/route");
        assert_eq!(request.headers["Content-Type"], "application/json");
        let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        assert_eq!(body["format"], "osrm");
        assert_eq!(body["costing"], "bicycle");
        assert_eq!(body["alternates"], 2);
        assert_eq!(body["language"], "es-ES");
        assert_eq!(body["units"], "miles");
        assert_eq!(body["locations"][0]["lat"], 10.5);
        assert_eq!(body["locations"][1]["lon"], 21.5);
        assert_eq!(body["locations"][1]["type"], "break");
    }

    #[test]
    fn the_request_asks_for_the_annotation_the_speed_profile_is_made_from() {
        // Ferrostar's own filter: Valhalla annotates a leg only with what's asked for.
        let filters = &body(adapter())["filters"];
        assert_eq!(filters["action"], "include");
        let attributes = filters["attributes"].as_array().unwrap();
        for attribute in ["shape_attributes.time", "shape_attributes.length"] {
            assert!(attributes.contains(&attribute.into()), "{attribute}");
        }
    }

    #[test]
    fn the_request_asks_for_ferrostars_annotation_and_the_congestion() {
        // Ferrostar's own filter, as it asks without options.
        let bare = RouteAdapter::from_well_known_route_provider(WellKnownRouteProvider::Valhalla {
            endpoint_url: "http://router/route".into(),
            profile: "auto".into(),
            options_json: None,
        })
        .unwrap();
        let start = UserLocation {
            coordinates: FROM.into(),
            horizontal_accuracy: START_ACCURACY,
            course_over_ground: None,
            timestamp: SystemTime::now(),
            speed: None,
        };
        let end = Waypoint {
            coordinate: TO.into(),
            kind: WaypointKind::Break,
            properties: None,
        };
        let RouteRequest::HttpPost {
            body: bare_body, ..
        } = bare.generate_request(start, vec![end]).unwrap()
        else {
            panic!("expected a POST");
        };
        let ferrostars: serde_json::Value = serde_json::from_slice(&bare_body).unwrap();
        // Ours is the same, with the congestion added: if Ferrostar's changes, so must
        // ours.
        let mut expected = ferrostars["filters"].clone();
        expected["attributes"]
            .as_array_mut()
            .unwrap()
            .push("shape_attributes.congestion".into());
        for costing in ["auto", "bicycle", "pedestrian"] {
            let adapter = DirectionsAdapter::valhalla(
                "http://router/route".into(),
                costing.into(),
                1,
                "en-US".into(),
                DistanceUnits::Kilometers,
                false,
            )
            .unwrap();
            assert_eq!(body(adapter)["filters"], expected, "{costing}");
        }
        assert_eq!(body(walking(true).unwrap())["filters"], expected);
    }

    #[test]
    fn a_language_falls_back_to_its_nearest_locale() {
        for (tag, expected) in [
            ("es-MX", "es-ES"),
            ("de-AT", "de-DE"),
            ("pt-BR", "pt-BR"),
            ("pt", "pt-PT"),
            ("en-GB", "en-GB"),
            ("en-CA", "en-US"),
            ("zh-CN", "en-US"),
            ("", "en-US"),
        ] {
            assert_eq!(valhalla_language(tag), expected, "{tag}");
        }
    }

    #[test]
    fn a_wheelchair_route_is_asked_for_with_pedestrian_costing_of_that_type() {
        let body = body(walking(true).unwrap());
        assert_eq!(body["costing"], "pedestrian");
        assert_eq!(body["costing_options"]["pedestrian"]["type"], "wheelchair");
        assert_eq!(body["alternates"], 3);
        assert_eq!(body["language"], "en-US");
        assert_eq!(body["units"], "kilometers");
        // Ferrostar's own keys are still there.
        assert_eq!(body["format"], "osrm");
        assert_eq!(body["voice_instructions"], true);
    }

    #[test]
    fn a_walking_route_has_no_costing_options() {
        let body = body(walking(false).unwrap());
        assert_eq!(body["costing"], "pedestrian");
        assert!(body["costing_options"].is_null());
    }

    #[test]
    fn every_request_departs_now_with_alternates_search() {
        for (costing, wheelchair) in [
            ("auto", false),
            ("auto_traffic", false),
            ("bicycle", false),
            ("pedestrian", false),
            ("pedestrian", true),
        ] {
            for alternates in [0, 3, 10] {
                let adapter = DirectionsAdapter::valhalla(
                    "http://router/route".into(),
                    costing.into(),
                    alternates,
                    "en-US".into(),
                    DistanceUnits::Kilometers,
                    wheelchair,
                )
                .unwrap();
                let first = adapter.request(FROM, TO).unwrap().body;
                // A reroute's: from a fix, through the stops left.
                let start = UserLocation {
                    coordinates: FROM.into(),
                    horizontal_accuracy: 10.0,
                    course_over_ground: None,
                    timestamp: SystemTime::now(),
                    speed: None,
                };
                let end = Waypoint {
                    coordinate: TO.into(),
                    kind: WaypointKind::Break,
                    properties: None,
                };
                let reroute = adapter.request_through(start, vec![end]).unwrap().body;
                for made in [first, reroute] {
                    let body: serde_json::Value = serde_json::from_slice(&made).unwrap();
                    let what = format!("{costing} {wheelchair} {alternates}");
                    assert_eq!(body["date_time"], json!({ "type": 0 }), "{what}");
                    assert_eq!(body["prioritize_bidirectional"], true, "{what}");
                    assert_eq!(body["costing"], costing, "{what}");
                    assert_eq!(body["alternates"], alternates, "{what}");
                }
            }
        }
    }

    #[test]
    fn a_wheelchair_is_not_a_kind_of_other_costing() {
        let made = DirectionsAdapter::valhalla(
            "http://router/route".into(),
            "auto".into(),
            3,
            "en-US".into(),
            DistanceUnits::Kilometers,
            true,
        );
        assert_eq!(made.err().unwrap().kind, DirectionsErrorKind::Failed);
    }

    #[test]
    fn no_way_there_is_told_apart_from_failure() {
        for code in NO_ROUTE_CODES {
            let body =
                format!(r#"{{"code":"{code}","message":"none","routes":[],"waypoints":[]}}"#);
            assert_eq!(
                adapter().parse(body.into_bytes()).unwrap_err().kind,
                DirectionsErrorKind::NoRoute
            );
        }
        let body = br#"{"code":"InvalidUrl","message":"bad","routes":[],"waypoints":[]}"#;
        assert_eq!(
            adapter().parse(body.to_vec()).unwrap_err().kind,
            DirectionsErrorKind::Failed
        );
    }

    #[test]
    fn an_answer_that_is_not_json_is_a_failure() {
        assert_eq!(
            adapter().parse(b"<html>".to_vec()).unwrap_err().kind,
            DirectionsErrorKind::Failed
        );
    }

    /// A router's answer from a fixture.
    fn fixture(path: &str) -> serde_json::Value {
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(path);
        let mut body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        // Valinor's captures hold the answer under `body`.
        if let Some(inner) = body.get_mut("body") {
            body = inner.take();
        }
        body
    }

    /// The routes in an answer, as the app's adapter reads them.
    fn parse(body: &serde_json::Value) -> Vec<DirectionsRoute> {
        adapter().parse(serde_json::to_vec(body).unwrap()).unwrap()
    }

    /// The routes in a fixture of a router's answer, as the app's adapter reads them.
    fn parse_fixture(path: &str) -> Vec<DirectionsRoute> {
        parse(&fixture(path))
    }

    /// Valinor's three routes across Seattle, from Columbia City to Ballard: two by
    /// Interstate 5 and one through the tolled State Route 99 tunnel. Asked for without
    /// Ferrostar's filter, so it has no annotation.
    const SEATTLE_ALTERNATES: &str =
        "../../valinor/valinor-tyr/fixtures/captures/seattle/auto_alternates/osrm/response.json";

    /// Valinor's answer to Ferrostar's request for a drive the length of Andorra, which
    /// ends through the tolled Envalira tunnel.
    const ANDORRA_CROSS_COUNTRY: &str = "../../valinor/valinor-tyr/fixtures/captures/andorra/ferrostar_auto_cross_country/osrm/response.json";

    #[test]
    fn routes_are_named_after_their_main_roads() {
        let names = |routes: &[DirectionsRoute]| -> Vec<Vec<String>> {
            routes
                .iter()
                .map(|route| route.road_names.clone())
                .collect()
        };
        let mut body = fixture(SEATTLE_ALTERNATES);
        let routes = parse(&body);
        // The second leaves the Interstate halfway for a street that's over a quarter of
        // it. The tiles this was captured from have no countries, so the Interstate is
        // as OpenStreetMap tags it.
        assert_eq!(
            names(&routes),
            [
                vec!["I 5 North"],
                vec!["I 5 North", "9th Avenue North"],
                vec!["SR 99"],
            ]
        );
        // Each step has its road: a street's name, a motorway's number, or nothing on a
        // ramp.
        let step_roads: Vec<Option<&str>> = routes[0]
            .steps
            .iter()
            .map(|step| step.road_name.as_deref())
            .collect();
        assert_eq!(
            step_roads[..8],
            [
                None,
                Some("Rainier Avenue South"),
                Some("South Alaska Street"),
                Some("15th Avenue South"),
                Some("South Columbian Way"),
                Some("I 5 North"),
                None,
                None,
            ]
        );
        // A street with a number still goes by its name.
        assert_eq!(
            routes[2].steps[7].road_name.as_deref(),
            Some("Edgar Martinez Drive South")
        );

        // In the United States, the Interstate is written as it's signed.
        for route in body["routes"].as_array_mut().unwrap() {
            route["legs"][0]["admins"] = json!([{ "iso_3166_1": "US" }]);
        }
        let routes = parse(&body);
        assert_eq!(
            names(&routes),
            [
                vec!["I-5 North"],
                vec!["I-5 North", "9th Avenue North"],
                vec!["SR 99"],
            ]
        );
        assert_eq!(routes[0].steps[5].road_name.as_deref(), Some("I-5 North"));

        // Andorra's main road goes by its number, where it has no street name.
        let routes = parse_fixture(ANDORRA_CROSS_COUNTRY);
        assert_eq!(names(&routes), [["CG-2"]]);
    }

    #[test]
    fn only_motorways_prefer_the_route_number_to_the_street_name() {
        let mut body = fixture(SEATTLE_ALTERNATES);
        let leg = &mut body["routes"][0]["legs"][0];
        leg["admins"] = json!([{ "iso_3166_1": "US" }]);
        let step = &mut leg["steps"][5];
        step["name"] = json!("Seattle Freeway");
        step["ref"] = json!(" ; I 5 North; US 2");
        step["intersections"][0]["classes"] = json!(["toll", "motorway"]);

        let check = |body: &serde_json::Value, expected: &str| {
            let routes = parse(body);
            let route = &routes[0];
            assert_eq!(route.road_names, [expected]);
            assert_eq!(route.steps[5].road_name.as_deref(), Some(expected));
            assert_eq!(
                route.navigable.steps()[5].road_name.as_deref(),
                Some(expected)
            );
        };
        check(&body, "I-5 North");

        // Later intersections on the same step are still on the motorway.
        body["routes"][0]["legs"][0]["steps"][5]["intersections"][0]["classes"] = json!(["toll"]);
        check(&body, "Seattle Freeway");
    }

    #[test]
    fn routes_named_alike_are_told_apart() {
        // Cut the second route off where it leaves the Interstate, so that it's named as
        // the first is, and they differ in how they get off: the first by Northeast 45th
        // Street, the second by Mercer Street.
        let mut body = fixture(SEATTLE_ALTERNATES);
        let steps = body["routes"][1]["legs"][0]["steps"]
            .as_array_mut()
            .unwrap();
        let arrival = steps.pop().unwrap();
        steps.truncate(7);
        steps.push(arrival);
        let routes = parse(&body);
        assert_eq!(routes[0].road_names, ["I 5 North", "North Midvale Place"]);
        assert_eq!(routes[1].road_names, ["I 5 North", "Mercer Street"]);
        assert_eq!(routes[2].road_names, ["SR 99"]);
    }

    #[test]
    fn a_route_says_whether_it_has_tolls_a_ferry_or_a_motorway() {
        let facts = |route: &DirectionsRoute| (route.has_toll, route.has_ferry, route.has_motorway);
        let mut body = fixture(SEATTLE_ALTERNATES);
        let routes = parse(&body);
        assert_eq!(facts(&routes[0]), (false, false, true));
        assert_eq!(facts(&routes[1]), (false, false, true));
        // By the Interstate, then the tunnel.
        assert_eq!(facts(&routes[2]), (true, false, true));

        // Andorra has a tolled tunnel and no motorways.
        let routes = parse_fixture(ANDORRA_CROSS_COUNTRY);
        assert_eq!(facts(&routes[0]), (true, false, false));
        // Mainline's route across Wallingford is all streets.
        let routes = parse_fixture("fixtures/wallingford_osrm.json");
        assert_eq!(facts(&routes[0]), (false, false, false));

        // One intersection anywhere is enough: here, the last before arriving leaves by
        // a ferry.
        let steps = body["routes"][0]["legs"][0]["steps"]
            .as_array_mut()
            .unwrap();
        let before_arriving = steps.len() - 2;
        steps[before_arriving]["intersections"][0]["classes"] = json!(["ferry", "restricted"]);
        let routes = parse(&body);
        assert_eq!(facts(&routes[0]), (false, true, true));
        assert_eq!(facts(&routes[1]), (false, false, true));
    }

    /// Checks that `route`'s runs cover it: that their durations and distances add up to
    /// what its `legs` in the answer say they take, and each run's speed is its own
    /// distance over its duration.
    fn check_runs_cover(route: &DirectionsRoute, legs: &serde_json::Value) {
        let legs = legs.as_array().unwrap();
        let total = |key: &str| -> f64 { legs.iter().map(|leg| leg[key].as_f64().unwrap()).sum() };
        let duration: f64 = route.runs.iter().map(|run| run.duration).sum();
        let distance: f64 = route.runs.iter().map(|run| run.distance).sum();
        // The runs are exactly the annotation's segments and the intersections' turns.
        let annotated = |key: &str| -> f64 {
            legs.iter()
                .flat_map(|leg| leg["annotation"][key].as_array().unwrap())
                .map(|value| value.as_f64().unwrap())
                .sum()
        };
        let turns: f64 = legs
            .iter()
            .flat_map(|leg| leg["steps"].as_array().unwrap())
            .flat_map(|step| step["intersections"].as_array().unwrap())
            .filter_map(|intersection| intersection["turn_duration"].as_f64())
            .sum();
        assert!((duration - (annotated("duration") + turns)).abs() < 1e-6);
        assert!((distance - annotated("distance")).abs() < 1e-6);
        // Which is the leg's own totals but for rounding. The annotation times and
        // measures each segment along the line, to the millisecond and the decimeter;
        // the leg's totals are of its roads, whose lengths the graph keeps to the whole
        // meter. That's up to half a meter a road, which on these routes comes to a
        // tenth of a percent over tens of kilometers and two tenths over two.
        assert!(
            (duration - total("duration")).abs() <= 0.005 * total("duration"),
            "{duration} s of {}",
            total("duration")
        );
        assert!(
            (distance - total("distance")).abs() <= 0.005 * total("distance"),
            "{distance} m of {}",
            total("distance")
        );
        // Ferrostar's totals, which Dart has, are the same.
        assert!((route.duration - total("duration")).abs() < 0.01);
        assert!((route.distance - total("distance")).abs() < 0.01);
        for run in &route.runs {
            assert!(run.duration > 0.0 && run.distance > 0.0, "{run:?}");
            assert_eq!(run.speed, run.distance / run.duration);
        }
    }

    #[test]
    fn a_routes_runs_cover_it() {
        let body = fixture(ANDORRA_CROSS_COUNTRY);
        let legs = &body["routes"][0]["legs"];
        // 477 stretches of road between intersections, over 1731 segments of line.
        assert_eq!(
            legs[0]["annotation"]["duration"].as_array().unwrap().len(),
            1731
        );
        let routes = parse(&body);
        let route = &routes[0];
        check_runs_cover(route, legs);
        assert_eq!(route.runs.len(), 34);
        // No run is under a hundredth of the route unless it's a different kind of road
        // from those beside it.
        let shortest = route.duration / 100.0;
        assert!(route.runs.iter().all(|run| run.duration >= shortest));
        // The tolled tunnel and its approach, 3.6 km, are the only tolled runs, and are
        // side by side near the end.
        let tolled: Vec<usize> = (0..route.runs.len())
            .filter(|&run| route.runs[run].toll)
            .collect();
        assert_eq!(tolled, [30, 31]);
        let tolled_distance: f64 = tolled.iter().map(|&run| route.runs[run].distance).sum();
        assert!((tolled_distance - 3604.0).abs() < 10.0, "{tolled_distance}");
        assert!(route.runs.iter().all(|run| !run.motorway && !run.ferry));
        // Through the tunnel is the fastest of it, at about 80 km/h.
        let tunnel = &route.runs[31];
        assert!((tunnel.speed - 21.9).abs() < 0.1, "{tunnel:?}");
        assert!(route.runs.iter().all(|run| run.speed <= tunnel.speed + 0.5));

        // A route through a waypoint that isn't a stop is one leg, and a short one has
        // fewer, shorter runs.
        for (capture, runs) in [("ferrostar_auto_via", 23), ("ferrostar_auto", 26)] {
            let body = fixture(&format!(
                "../../valinor/valinor-tyr/fixtures/captures/andorra/{capture}/osrm/response.json"
            ));
            let routes = parse(&body);
            check_runs_cover(&routes[0], &body["routes"][0]["legs"]);
            assert_eq!(routes[0].runs.len(), runs, "{capture}");
        }

        // Mainline Valhalla's answer has the same annotation.
        let body = fixture("fixtures/wallingford_osrm.json");
        let routes = parse(&body);
        check_runs_cover(&routes[0], &body["routes"][0]["legs"]);
    }

    /// A made-up OSRM-shaped driving answer with each leg's `annotation.congestion`, as a
    /// router that reports congestion gives it (our own, once Valinor has GTFS-RT
    /// traffic), with a full `polyline6` line: two routes on an invented grid of streets,
    /// the first mostly by Cedar Street. Its congestion is low, with some moderate and
    /// some unknown, and its intersections give no `turn_duration`.
    /// `make_synthetic_osrm_congestion.py` writes it; no router's real answer may be
    /// committed in its place.
    const OSRM_CONGESTION: &str = "fixtures/synthetic_osrm_congestion.json";

    /// The congestion of `body`'s route `route`, as its words, every leg's in order.
    fn congestion_words(body: &serde_json::Value, route: usize) -> Vec<String> {
        body["routes"][route]["legs"]
            .as_array()
            .unwrap()
            .iter()
            .flat_map(|leg| leg["annotation"]["congestion"].as_array().unwrap())
            .map(|word| word.as_str().unwrap().to_owned())
            .collect()
    }

    #[test]
    fn a_route_with_congestion_has_it_along_its_line() {
        let body = fixture(OSRM_CONGESTION);
        let routes = parse(&body);
        assert_eq!(routes.len(), 2);
        for (index, route) in routes.iter().enumerate() {
            // One for each segment of the line, as the answer gives them.
            assert_eq!(route.congestion.len() + 1, route.geometry.len());
            let words = congestion_words(&body, index);
            assert_eq!(
                route.congestion,
                words
                    .iter()
                    .map(|word| DirectionsCongestion::of(word))
                    .collect::<Vec<_>>()
            );
            assert!(route.congestion.contains(&DirectionsCongestion::Moderate));
            // The runs cover it as any router's do, and every one says its traffic.
            check_runs_cover(route, &body["routes"][index]["legs"]);
            assert!(route.runs.iter().all(|run| run.congestion.is_some()));
            assert!(route.runs.iter().all(|run| run.kind.is_none()));
            // The moderate runs are exactly the moderate segments, which have no turns.
            let annotation = &body["routes"][index]["legs"][0]["annotation"];
            let moderate = |key: &str| -> f64 {
                words
                    .iter()
                    .zip(annotation[key].as_array().unwrap())
                    .filter(|(word, _)| *word == "moderate")
                    .map(|(_, value)| value.as_f64().unwrap())
                    .sum()
            };
            let runs = |of: fn(&DirectionsRun) -> f64| -> f64 {
                route
                    .runs
                    .iter()
                    .filter(|run| run.congestion == Some(DirectionsCongestion::Moderate))
                    .map(of)
                    .sum()
            };
            assert!((runs(|run| run.duration) - moderate("duration")).abs() < 1e-6);
            assert!((runs(|run| run.distance) - moderate("distance")).abs() < 1e-6);
            // And the rest are light: low, or unknown in part.
            assert!(route.runs.iter().all(|run| matches!(
                run.congestion,
                Some(
                    DirectionsCongestion::Low
                        | DirectionsCongestion::Unknown
                        | DirectionsCongestion::Moderate
                )
            )));
        }
        // Without Valinor's leg details there are no kinds of way: its runs are made
        // from its line, as Valhalla's are.
        assert_eq!(routes[0].road_names[0], "Cedar Street");
    }

    #[test]
    fn a_route_from_a_router_without_traffic_has_no_congestion() {
        for path in ["fixtures/wallingford_osrm.json", ANDORRA_CROSS_COUNTRY] {
            let routes = parse_fixture(path);
            assert!(routes[0].congestion.is_empty(), "{path}");
            assert!(!routes[0].runs.is_empty());
            assert!(routes[0].runs.iter().all(|run| run.congestion.is_none()));
        }
        // Nor do Valinor's runs of its own say any.
        let routes = parse_fixture("fixtures/seattle_auto_alternates_details.json");
        assert!(routes[0].runs.iter().all(|run| run.congestion.is_none()));
    }

    #[test]
    fn congestion_that_does_not_line_up_with_the_line_is_none() {
        let mut body = fixture(OSRM_CONGESTION);
        // One short of the line's segments: it can't be placed on it.
        body["routes"][0]["legs"][0]["annotation"]["congestion"]
            .as_array_mut()
            .unwrap()
            .pop();
        let routes = parse(&body);
        assert!(routes[0].congestion.is_empty());
        assert!(!routes[0].runs.is_empty());
        assert!(routes[0].runs.iter().all(|run| run.congestion.is_none()));
        // The other routes keep theirs.
        assert_eq!(routes[1].congestion.len() + 1, routes[1].geometry.len());

        // Words this doesn't know are unknown, not light.
        let mut body = fixture(OSRM_CONGESTION);
        body["routes"][0]["legs"][0]["annotation"]["congestion"][0] = json!("gridlock");
        let routes = parse(&body);
        assert_eq!(routes[0].congestion[0], DirectionsCongestion::Unknown);
    }

    /// [`OSRM_CONGESTION`] as Valinor answers when asked for its legs' details: each leg
    /// with `valinor_details.runs`, one a street, but Cedar Street's two, its class
    /// changing inside its moderate stretch. The runs measure the streets 0.3% longer
    /// than the line, as the router's graph might. `make_synthetic_osrm_congestion.py
    /// --valinor` writes it.
    const VALINOR_CONGESTION: &str = "fixtures/synthetic_valinor_congestion.json";

    /// A run as its kind and its traffic.
    fn kinds_and_traffic(
        runs: &[DirectionsRun],
    ) -> Vec<(Option<DirectionsRunKind>, Option<DirectionsCongestion>)> {
        runs.iter().map(|run| (run.kind, run.congestion)).collect()
    }

    #[test]
    fn valinors_runs_carry_the_congestion_of_the_segments_they_cover() {
        use DirectionsCongestion::{Low, Moderate, Unknown};
        use DirectionsRunKind::{MainRoad, Street};
        let body = fixture(VALINOR_CONGESTION);
        let routes = parse(&body);
        assert_eq!(routes.len(), 2);
        for (index, route) in routes.iter().enumerate() {
            // The congestion along the line is as without the details.
            let words = congestion_words(&body, index);
            assert_eq!(route.congestion.len(), words.len());
            // The runs are Valinor's, and cover the route as Valinor's do.
            check_valinors_runs_cover(route);
            assert!(route.runs.iter().all(|run| run.kind.is_some()));
            assert!(route.runs.iter().all(|run| run.congestion.is_some()));
            // The moderate runs are the moderate segments: their time exactly, as the
            // runs' times are the annotation's, and their length as the router measures
            // it, to within the rounding of the runs' lengths.
            let leg = &body["routes"][index]["legs"][0];
            let moderate = |key: &str| -> f64 {
                words
                    .iter()
                    .zip(leg["annotation"][key].as_array().unwrap())
                    .filter(|(word, _)| *word == "moderate")
                    .map(|(_, value)| value.as_f64().unwrap())
                    .sum()
            };
            let slowed = route
                .runs
                .iter()
                .filter(|run| run.congestion == Some(Moderate));
            let duration: f64 = slowed.clone().map(|run| run.duration).sum();
            let distance: f64 = slowed.map(|run| run.distance).sum();
            assert!(
                (duration - moderate("duration")).abs() < 0.005,
                "{duration}"
            );
            assert!(
                (distance - moderate("distance") * 1.003).abs() < 0.2,
                "{distance}"
            );
        }
        // The first route: Alder Street, unknown at its start, joins Birch Avenue's low
        // as unknown, as any light runs that aren't all low do. Cedar Street's class
        // changes inside its moderate stretch, which is split between its two runs,
        // and Dogwood Lane's run is split around its moderate stretch, its light ends
        // joining the low streets on either side.
        assert_eq!(
            kinds_and_traffic(&routes[0].runs),
            [
                (Some(Street), Some(Unknown)),
                (Some(MainRoad), Some(Low)),
                (Some(MainRoad), Some(Moderate)),
                (Some(Street), Some(Moderate)),
                (Some(Street), Some(Low)),
                (Some(Street), Some(Moderate)),
                (Some(Street), Some(Low)),
            ]
        );
        // The parts of a split run take their times from their segments', so a part
        // the annotation has slower is drawn slower.
        let cedar = &routes[0].runs[1..=2];
        assert!((cedar[0].speed - 11.0 * 1.003).abs() < 0.05, "{cedar:?}");
        assert!((cedar[1].speed - 4.5 * 1.003).abs() < 0.05, "{cedar:?}");
    }

    /// `body` with its congestion in Valhalla's numbers, as Valinor writes it: the
    /// numbers the conflator writes for each word.
    fn in_numbers(mut body: serde_json::Value) -> serde_json::Value {
        for route in body["routes"].as_array_mut().unwrap() {
            for leg in route["legs"].as_array_mut().unwrap() {
                for level in leg["annotation"]["congestion"].as_array_mut().unwrap() {
                    *level = json!(match level.as_str().unwrap() {
                        "low" => 1,
                        "moderate" => 17,
                        "heavy" => 32,
                        "severe" => 51,
                        _ => 0,
                    });
                }
            }
        }
        body
    }

    #[test]
    fn congestion_in_valhallas_numbers_is_read_as_in_words() {
        for path in [OSRM_CONGESTION, VALINOR_CONGESTION] {
            let words = parse_fixture(path);
            let numbers = parse(&in_numbers(fixture(path)));
            assert_eq!(numbers.len(), words.len(), "{path}");
            for (numbers, words) in numbers.iter().zip(&words) {
                assert_eq!(numbers.congestion, words.congestion, "{path}");
                assert_eq!(numbers.runs, words.runs, "{path}");
                // The rest of the answer is read as well.
                assert_eq!(numbers.road_names, words.road_names, "{path}");
            }
        }
    }

    #[test]
    fn congestion_all_unknown_is_none() {
        // As Valinor answers for a route it has no live traffic for: 0 all along, or
        // `unknown` in words. Such a route reads exactly as one without congestion.
        for path in [OSRM_CONGESTION, VALINOR_CONGESTION] {
            let mut without = fixture(path);
            let mut zeros = fixture(path);
            let mut words = fixture(path);
            for route in 0..2 {
                let segments = |body: &serde_json::Value| {
                    body["routes"][route]["legs"][0]["annotation"]["congestion"]
                        .as_array()
                        .unwrap()
                        .len()
                };
                let n = segments(&without);
                let annotation = format!("/routes/{route}/legs/0/annotation");
                without
                    .pointer_mut(&annotation)
                    .unwrap()
                    .as_object_mut()
                    .unwrap()
                    .remove("congestion");
                zeros.pointer_mut(&annotation).unwrap()["congestion"] = json!(vec![0; n]);
                words.pointer_mut(&annotation).unwrap()["congestion"] = json!(vec!["unknown"; n]);
            }
            let without = parse(&without);
            for unknown in [parse(&zeros), parse(&words)] {
                for (unknown, without) in unknown.iter().zip(&without) {
                    assert!(unknown.congestion.is_empty(), "{path}");
                    assert_eq!(unknown.runs, without.runs, "{path}");
                    assert!(unknown.runs.iter().all(|run| run.congestion.is_none()));
                }
            }
        }
        // But a leg all unknown beside one that knows is unknown, as its runs are.
        let quiet = (
            vec![(100.0, 10.0, "residential")],
            vec![(50.0, 5.0, Some("unknown")), (50.0, 5.0, Some("unknown"))],
        );
        let busy = (
            vec![(100.0, 10.0, "primary")],
            vec![(50.0, 5.0, Some("low")), (50.0, 5.0, Some("low"))],
        );
        let body = valinor_answer(&[quiet, busy]);
        assert_eq!(
            kinds_and_traffic(&runs_of(&body)),
            [
                (
                    Some(DirectionsRunKind::Street),
                    Some(DirectionsCongestion::Unknown)
                ),
                (
                    Some(DirectionsRunKind::MainRoad),
                    Some(DirectionsCongestion::Low)
                ),
            ]
        );
    }

    #[test]
    fn congestion_is_read_whatever_each_value_is() {
        use DirectionsCongestion::{Heavy, Low, Moderate, Severe, Unknown};
        let mut body = fixture(OSRM_CONGESTION);
        let levels = body["routes"][0]["legs"][0]["annotation"]["congestion"]
            .as_array_mut()
            .unwrap();
        let read = [
            (json!(0), Unknown),
            (json!(1), Low),
            (json!(15), Low),
            (json!(16), Moderate),
            (json!(31), Moderate),
            (json!(32), Heavy),
            (json!(47), Heavy),
            (json!(48), Severe),
            (json!(63), Severe),
            // Past Valhalla's scale, or not a whole number: nothing it knows.
            (json!(64), Unknown),
            (json!(1000), Unknown),
            (json!(-1), Unknown),
            (json!(17.5), Unknown),
            (json!(null), Unknown),
            (json!(true), Unknown),
            (json!({"level": 17}), Unknown),
            (json!("heavy"), Heavy),
            (json!("17"), Unknown),
        ];
        for (k, (value, _)) in read.iter().enumerate() {
            levels[k] = value.clone();
        }
        let routes = parse(&body);
        let expected: Vec<DirectionsCongestion> = read.iter().map(|(_, level)| *level).collect();
        assert_eq!(routes[0].congestion[..read.len()], expected);
        // Congestion that isn't a list is none, and the rest of the answer is read.
        // (Ferrostar refuses such an answer whole, so this reads it as the app's own
        // reading does, without Ferrostar.)
        body["routes"][0]["legs"][0]["annotation"]["congestion"] = json!({"low": 3});
        let details = route_details(&serde_json::to_vec(&body).unwrap());
        assert!(details[0].congestion.is_empty());
        assert_eq!(details[0].road_names[0], "Cedar Street");
        assert!(!details[0].runs.is_empty());
    }

    /// A leg of [`valinor_answer`]: its runs, as `(meters, seconds, road class)`, and its
    /// annotation's segments, as `(meters, seconds, congestion)`.
    type MadeUpLeg<'a> = (Vec<(f64, f64, &'a str)>, Vec<(f64, f64, Option<&'a str>)>);

    /// A made-up answer from Valinor of one route of `legs` ([`MadeUpLeg`]), with no
    /// congestion in a leg's annotation if none of its segments has any. Its line has a
    /// point at each segment's ends (all in one place: only how many there are is read).
    fn valinor_answer(legs: &[MadeUpLeg]) -> serde_json::Value {
        let segments: usize = legs.iter().map(|(_, segments)| segments.len()).sum();
        let legs: Vec<serde_json::Value> = legs
            .iter()
            .map(|(runs, segments)| {
                let runs: Vec<serde_json::Value> = runs
                    .iter()
                    .map(|&(distance, duration, road_class)| {
                        json!({
                            "duration": duration,
                            "distance": distance,
                            "travel_mode": "drive",
                            "road_class": road_class,
                            "use": "road",
                        })
                    })
                    .collect();
                let mut annotation = json!({
                    "distance": segments.iter().map(|s| s.0).collect::<Vec<_>>(),
                    "duration": segments.iter().map(|s| s.1).collect::<Vec<_>>(),
                });
                if segments.iter().any(|s| s.2.is_some()) {
                    annotation["congestion"] =
                        json!(segments.iter().map(|s| s.2).collect::<Vec<_>>());
                }
                json!({
                    "steps": [],
                    "annotation": annotation,
                    "valinor_details": { "runs": runs },
                })
            })
            .collect();
        // A point at 0, 0 is two zeros, each `?`.
        json!({ "routes": [{ "geometry": "??".repeat(segments + 1), "legs": legs }] })
    }

    /// The runs of the route in `body`, as [`route_details`] reads them.
    fn runs_of(body: &serde_json::Value) -> Vec<DirectionsRun> {
        route_details(&serde_json::to_vec(body).unwrap())
            .remove(0)
            .runs
    }

    /// A run as `(seconds, meters, kind, traffic)`, to the millisecond and the
    /// millimeter.
    fn timed(
        runs: &[DirectionsRun],
    ) -> Vec<(
        f64,
        f64,
        Option<DirectionsRunKind>,
        Option<DirectionsCongestion>,
    )> {
        let round = |value: f64| (value * 1000.0).round() / 1000.0;
        runs.iter()
            .map(|run| {
                (
                    round(run.duration),
                    round(run.distance),
                    run.kind,
                    run.congestion,
                )
            })
            .collect()
    }

    #[test]
    fn a_valinor_run_spanning_a_change_of_traffic_is_split_where_it_changes() {
        use DirectionsCongestion::{Heavy, Low};
        use DirectionsRunKind::{MainRoad, Street};
        // Two runs of two segments each, measured a little longer than the line, the
        // heavy traffic across the change of class between them.
        let segments = vec![
            (50.0, 4.0, Some("low")),
            (50.0, 6.0, Some("heavy")),
            (50.0, 6.0, Some("heavy")),
            (50.0, 4.0, Some("low")),
        ];
        let runs = vec![(101.0, 10.0, "primary"), (101.0, 10.0, "residential")];
        let body = valinor_answer(&[(runs, segments)]);
        // Each part takes its segments' share of its run's time and length.
        assert_eq!(
            timed(&runs_of(&body)),
            [
                (4.0, 50.5, Some(MainRoad), Some(Low)),
                (6.0, 50.5, Some(MainRoad), Some(Heavy)),
                (6.0, 50.5, Some(Street), Some(Heavy)),
                (4.0, 50.5, Some(Street), Some(Low)),
            ]
        );

        // Light segments of different levels don't split a run: it's low only if all
        // of it is known to be.
        let segments = vec![
            (50.0, 5.0, Some("low")),
            (50.0, 5.0, Some("unknown")),
            (50.0, 5.0, Some("low")),
            (50.0, 5.0, Some("low")),
        ];
        let runs = vec![(100.0, 10.0, "primary"), (100.0, 10.0, "residential")];
        let body = valinor_answer(&[(runs, segments)]);
        assert_eq!(
            timed(&runs_of(&body)),
            [
                (
                    10.0,
                    100.0,
                    Some(MainRoad),
                    Some(DirectionsCongestion::Unknown)
                ),
                (10.0, 100.0, Some(Street), Some(Low)),
            ]
        );
    }

    #[test]
    fn a_slowdown_whose_time_rounds_to_nothing_keeps_its_part_of_a_valinor_run() {
        use DirectionsCongestion::{Heavy, Low};
        use DirectionsRunKind::MainRoad;
        // The heavy segment has a length and no time. Its part, with a share of the run's
        // length and none of its time, would have no speed, and be lost in the run before
        // it: both are shared by the segments' lengths, so its slowdown stays.
        let segments = vec![
            (40.0, 4.0, Some("low")),
            (20.0, 0.0, Some("heavy")),
            (40.0, 4.0, Some("low")),
        ];
        let runs = vec![(100.0, 10.0, "primary")];
        let body = valinor_answer(&[(runs, segments)]);
        assert_eq!(
            timed(&runs_of(&body)),
            [
                (4.0, 40.0, Some(MainRoad), Some(Low)),
                (2.0, 20.0, Some(MainRoad), Some(Heavy)),
                (4.0, 40.0, Some(MainRoad), Some(Low)),
            ]
        );
        // So too at the run's end.
        let segments = vec![(50.0, 4.0, Some("low")), (50.0, 0.0, Some("heavy"))];
        let runs = vec![(100.0, 10.0, "primary")];
        let body = valinor_answer(&[(runs, segments)]);
        assert_eq!(
            timed(&runs_of(&body)),
            [
                (5.0, 50.0, Some(MainRoad), Some(Low)),
                (5.0, 50.0, Some(MainRoad), Some(Heavy)),
            ]
        );
    }

    #[test]
    fn a_valinor_run_too_short_for_a_segment_takes_the_traffic_where_it_is() {
        use DirectionsCongestion::{Heavy, Low};
        use DirectionsRunKind::{MainRoad, Street};
        // A short street on the first segment, which is heavy, past its middle: no
        // segment's middle is in it. It's no shorter than a hundredth of the route, so
        // it stays a run of its own.
        let segments = vec![(1000.0, 200.0, Some("heavy")), (1000.0, 100.0, Some("low"))];
        let runs = vec![
            (900.0, 180.0, "primary"),
            (50.0, 10.0, "residential"),
            (1050.0, 105.0, "primary"),
        ];
        let body = valinor_answer(&[(runs, segments)]);
        assert_eq!(
            timed(&runs_of(&body)),
            [
                (180.0, 900.0, Some(MainRoad), Some(Heavy)),
                (10.0, 50.0, Some(Street), Some(Heavy)),
                // The low segment's middle is in the last run, and the heavy one's isn't.
                (105.0, 1050.0, Some(MainRoad), Some(Low)),
            ]
        );
        // But not where the run is all on the low segment.
        let segments = vec![(1000.0, 200.0, Some("heavy")), (1000.0, 100.0, Some("low"))];
        let runs = vec![
            (1100.0, 220.0, "primary"),
            (100.0, 10.0, "residential"),
            (800.0, 80.0, "primary"),
        ];
        let body = valinor_answer(&[(runs, segments)]);
        assert_eq!(
            kinds_and_traffic(&runs_of(&body)),
            [
                (Some(MainRoad), Some(Heavy)),
                (Some(Street), Some(Low)),
                (Some(MainRoad), Some(Low)),
            ]
        );
    }

    #[test]
    fn a_valinor_leg_without_congestion_beside_one_with_it_is_unknown() {
        use DirectionsCongestion::{Moderate, Unknown};
        use DirectionsRunKind::{MainRoad, Street};
        let quiet = (
            vec![(100.0, 10.0, "residential")],
            vec![(50.0, 5.0, None), (50.0, 5.0, None)],
        );
        let busy = (
            vec![(100.0, 20.0, "primary")],
            vec![
                (50.0, 10.0, Some("moderate")),
                (50.0, 10.0, Some("moderate")),
            ],
        );
        let body = valinor_answer(&[quiet, busy]);
        assert_eq!(
            kinds_and_traffic(&runs_of(&body)),
            [
                (Some(Street), Some(Unknown)),
                (Some(MainRoad), Some(Moderate))
            ]
        );
    }

    #[test]
    fn valinors_runs_without_congestion_to_place_are_as_they_were() {
        let runs = || vec![(100.0, 10.0, "primary"), (100.0, 10.0, "residential")];
        let segments = |congestion: [Option<&'static str>; 4]| {
            congestion
                .into_iter()
                .map(|congestion| (50.0, 5.0, congestion))
                .collect::<Vec<_>>()
        };
        // As they are without an annotation at all, which Valinor's runs don't need.
        let mut bare = valinor_answer(&[(runs(), segments([None; 4]))]);
        bare["routes"][0]["legs"][0]
            .as_object_mut()
            .unwrap()
            .remove("annotation");
        let unplaced = runs_of(&bare);
        assert_eq!(unplaced.len(), 2);
        assert!(unplaced.iter().all(|run| run.congestion.is_none()));

        // No congestion at all.
        let body = valinor_answer(&[(runs(), segments([None; 4]))]);
        assert_eq!(runs_of(&body), unplaced);

        // Congestion one short of the leg's segments, which can't be placed.
        let heavy = Some("heavy");
        let mut body = valinor_answer(&[(runs(), segments([heavy; 4]))]);
        body["routes"][0]["legs"][0]["annotation"]["congestion"]
            .as_array_mut()
            .unwrap()
            .pop();
        assert_eq!(runs_of(&body), unplaced);

        // Congestion for each of the leg's segments, but not for each of the line's.
        let mut body = valinor_answer(&[(runs(), segments([heavy; 4]))]);
        body["routes"][0]["geometry"] = json!("??".repeat(6));
        assert_eq!(runs_of(&body), unplaced);
    }

    #[test]
    fn a_route_without_an_annotation_has_no_runs() {
        // Asked for without Ferrostar's filter.
        let routes = parse_fixture(SEATTLE_ALTERNATES);
        assert!(routes.iter().all(|route| route.runs.is_empty()));
        assert!(routes[0].has_motorway);

        // Nor does one whose annotation can't be matched to its roads, for an
        // intersection that doesn't say where it is.
        let mut body = fixture(ANDORRA_CROSS_COUNTRY);
        assert!(!parse(&body)[0].runs.is_empty());
        body["routes"][0]["legs"][0]["steps"][3]["intersections"][0]
            .as_object_mut()
            .unwrap()
            .remove("geometry_index");
        let routes = parse(&body);
        assert!(routes[0].runs.is_empty());
        assert_eq!(routes[0].road_names, ["CG-2"]);
    }

    #[test]
    fn each_step_keeps_its_speed_limit_sign_and_unit() {
        // Mainline Valhalla's answer in Seattle, which signs in mph on MUTCD signs.
        let routes = parse_fixture("fixtures/wallingford_osrm.json");
        let navigable = &routes[0].navigable;
        assert_eq!(navigable.route.steps.len(), 8);
        assert_eq!(navigable.signs.len(), 8);
        for i in 0..8 {
            assert_eq!(
                navigable.step_signs(i),
                StepSigns {
                    sign: Some(SpeedLimitSign::Mutcd),
                    unit: Some(SpeedLimitUnit::MilesPerHour),
                }
            );
        }

        // Valinor's in Andorra, through a waypoint, on Vienna signs in km/h: the legs'
        // steps are one list, as Ferrostar's are.
        let routes = parse_fixture(
            "../../valinor/valinor-tyr/fixtures/captures/andorra/ferrostar_auto_via/osrm/response.json",
        );
        let navigable = &routes[0].navigable;
        assert!(navigable.route.steps.len() > 2);
        assert_eq!(navigable.signs.len(), navigable.route.steps.len());
        assert!(navigable.signs.iter().all(|signs| *signs
            == StepSigns {
                sign: Some(SpeedLimitSign::Vienna),
                unit: Some(SpeedLimitUnit::KilometersPerHour),
            }));
    }

    #[test]
    fn signs_are_unsaid_where_the_answer_does_not_say() {
        // An unknown sign or unit is none, and the other still counts.
        let step = |sign: Option<&str>, unit: Option<&str>| {
            let step = json!({ "speedLimitSign": sign, "speedLimitUnit": unit });
            StepSigns::from(&serde_json::from_value::<OsrmStep>(step).unwrap())
        };
        assert_eq!(
            step(Some("china"), Some("mph")),
            StepSigns {
                sign: None,
                unit: Some(SpeedLimitUnit::MilesPerHour),
            }
        );
        assert_eq!(step(None, None), StepSigns::default());
        assert!(route_details(b"<html>").is_empty());

        // An answer whose steps don't line up with Ferrostar's has none for any step,
        // rather than some step's for another.
        let path = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("fixtures/wallingford_osrm.json");
        let mut body: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let mut details = route_details(&serde_json::to_vec(&body).unwrap());
        assert_eq!(details.len(), 1);
        details[0].steps.pop();
        let route = adapter()
            .adapter
            .parse_response(serde_json::to_vec(&body).unwrap())
            .unwrap()
            .swap_remove(0);
        let route = DirectionsRoute::new(route, "en-US", details.swap_remove(0));
        assert!(route.steps.iter().all(|step| step.road_name.is_none()));
        // What's said of the route as a whole doesn't depend on the steps lining up.
        assert_eq!(
            route.road_names,
            ["Woodlawn Avenue North", "North 45th Street"]
        );
        let navigable = route.navigable;
        assert!(navigable.signs.is_empty());
        assert_eq!(navigable.step_signs(0), StepSigns::default());

        // Nor does one without them.
        for step in body["routes"][0]["legs"][0]["steps"]
            .as_array_mut()
            .unwrap()
        {
            let step = step.as_object_mut().unwrap();
            step.remove("speedLimitSign");
            step.remove("speedLimitUnit");
        }
        let routes = adapter().parse(serde_json::to_vec(&body).unwrap()).unwrap();
        assert_eq!(routes[0].navigable.step_signs(3), StepSigns::default());
    }

    /// What Ferrostar parses from the offline router's answer to the request its own
    /// generator makes, through the adapter the app makes for `costing`, `language` and
    /// `units`.
    fn ferrostar_routes(
        router: &crate::api::router::OfflineRouter,
        costing: &str,
        language: &str,
        units: DistanceUnits,
        from: DirectionsPoint,
        to: DirectionsPoint,
    ) -> Vec<Route> {
        let adapter = DirectionsAdapter::valhalla(
            "http://router/route".into(),
            costing.into(),
            0,
            language.into(),
            units,
            false,
        )
        .unwrap();
        let request = adapter.request(from, to).unwrap();
        let response = router.route(request.body);
        let body = String::from_utf8(response.body).unwrap();
        assert_eq!(
            response.status, 200,
            "{costing} {language} {units:?}: {body}"
        );
        adapter.adapter.parse_response(body.into_bytes()).unwrap()
    }

    /// Checks what turn-by-turn guidance needs of each step, and returns every spoken text.
    ///
    /// Every step but the arrival has banners and announcements (the arrival, which has no
    /// length, has neither, as in mainline), and each triggers within its step,
    /// farthest from the maneuver first.
    fn check_guidance(routes: &[Route], context: &str) -> Vec<String> {
        assert!(!routes.is_empty(), "{context}: no routes");
        let mut spoken = Vec::new();
        for route in routes {
            let (arrival, steps) = route.steps.split_last().unwrap();
            assert!(!steps.is_empty(), "{context}: only an arrival");
            assert!(arrival.visual_instructions.is_empty(), "{context}");
            assert!(arrival.spoken_instructions.is_empty(), "{context}");
            for (i, step) in steps.iter().enumerate() {
                let context = format!("{context}, step {i} ({})", step.instruction);
                assert!(
                    !step.visual_instructions.is_empty(),
                    "{context}: no banners"
                );
                assert!(
                    !step.spoken_instructions.is_empty(),
                    "{context}: no announcements"
                );
                // Announcement distances are written with one decimal, so they may round up
                // past the step's length by half a decimeter.
                let within = |distance: f64| (0.0..=step.distance + 0.05).contains(&distance);
                let mut previous = f64::INFINITY;
                for banner in &step.visual_instructions {
                    let primary = &banner.primary_content;
                    assert!(!primary.text.is_empty(), "{context}: empty banner");
                    assert!(
                        primary.maneuver_type.is_some(),
                        "{context}: no maneuver type"
                    );
                    let distance = banner.trigger_distance_before_maneuver;
                    assert!(within(distance), "{context}: banner at {distance}");
                    assert!(distance <= previous, "{context}: banners out of order");
                    previous = distance;
                }
                previous = f64::INFINITY;
                for announcement in &step.spoken_instructions {
                    assert!(
                        !announcement.text.is_empty(),
                        "{context}: empty announcement"
                    );
                    assert_eq!(
                        announcement.ssml.as_deref(),
                        Some(format!("<speak>{}</speak>", announcement.text).as_str()),
                        "{context}"
                    );
                    let distance = announcement.trigger_distance_before_maneuver;
                    assert!(
                        within(distance),
                        "{context}: announcement at {distance} of {}",
                        step.distance
                    );
                    assert!(
                        distance <= previous,
                        "{context}: announcements out of order"
                    );
                    previous = distance;
                    spoken.push(announcement.text.clone());
                }
            }
            // The departure is announced as the trip starts.
            let first = &steps[0];
            let departure = first.spoken_instructions[0].trigger_distance_before_maneuver;
            assert!(
                (departure - first.distance).abs() <= 0.05,
                "{context}: departure announced at {departure} of {}",
                first.distance
            );
        }
        spoken
    }

    /// Whether any announcement says one of `words`.
    fn says(spoken: &[String], words: &[&str]) -> bool {
        spoken
            .iter()
            .any(|text| words.iter().any(|word| text.contains(word)))
    }

    /// Ferrostar's own request and parser around the offline router, for each costing,
    /// in English and kilometers, in German and miles, and in a language Valhalla doesn't
    /// have.
    fn check_ferrostar_guidance(
        router: &crate::api::router::OfflineRouter,
        trips: &[(&str, DirectionsPoint, DirectionsPoint)],
    ) {
        use DistanceUnits::{Kilometers, Miles};
        for &(costing, from, to) in trips {
            let english = check_guidance(
                &ferrostar_routes(router, costing, "en-US", Kilometers, from, to),
                &format!("{costing} en-US kilometers"),
            );
            assert!(says(&english, &["destination"]), "{costing}: {english:?}");
            assert!(says(&english, &[" meters", "kilometer"]), "{costing}");
            assert!(!says(&english, &[" feet", " mile"]), "{costing}");

            let german = check_guidance(
                &ferrostar_routes(router, costing, "de-DE", Miles, from, to),
                &format!("{costing} de-DE miles"),
            );
            assert!(says(&german, &["Ziel"]), "{costing}: {german:?}");
            assert!(says(&german, &["Fuß", "Meile"]), "{costing}");
            assert!(!says(&german, &[" Meter", "Kilometer"]), "{costing}");

            // A language Valhalla doesn't have is asked for in en-US (`valhalla_language`),
            // as mainline would answer it anyway.
            let fallback = check_guidance(
                &ferrostar_routes(router, costing, "xx-XX", Kilometers, from, to),
                &format!("{costing} xx-XX kilometers"),
            );
            assert_eq!(fallback, english, "{costing}");
        }
    }

    fn point(lat: f64, lng: f64) -> DirectionsPoint {
        DirectionsPoint { lat, lng }
    }

    #[test]
    fn ferrostar_parses_guidance_for_every_step() {
        let tiles = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../valinor/valhalla-graphtile/fixtures/andorra-tiles.tar");
        let router =
            crate::api::router::OfflineRouter::open(vec![tiles.to_string_lossy().into()], None)
                .ok()
                .unwrap();
        let start = point(42.5078, 1.5211);
        check_ferrostar_guidance(
            &router,
            &[
                ("auto", start, point(42.5355, 1.583)),
                ("pedestrian", start, point(42.5099, 1.5357)),
                ("bicycle", start, point(42.5562, 1.5331)),
            ],
        );

        // A roundabout's banner says which way its exit lies.
        let routes = ferrostar_routes(
            &router,
            "auto",
            "en-US",
            DistanceUnits::Kilometers,
            point(42.505, 1.52),
            point(42.505, 1.515),
        );
        check_guidance(&routes, "roundabout");
        let roundabouts: Vec<_> = routes[0]
            .steps
            .iter()
            .flat_map(|step| &step.visual_instructions)
            .filter(|banner| {
                banner.primary_content.maneuver_type == Some(FerrostarManeuverType::Roundabout)
            })
            .collect();
        assert!(!roundabouts.is_empty());
        for banner in roundabouts {
            assert!(banner.primary_content.roundabout_exit_degrees.is_some());
        }
    }

    /// The same over Seattle, with lanes and exit numbers on the highway,
    /// from `CARDINAL_SEATTLE_TILES` (street tiles covering Seattle; real data,
    /// so not in the repository).
    #[test]
    #[ignore = "needs CARDINAL_SEATTLE_TILES"]
    fn ferrostar_parses_guidance_for_every_step_in_seattle() {
        let tiles = std::env::var("CARDINAL_SEATTLE_TILES").expect("CARDINAL_SEATTLE_TILES");
        let router = crate::api::router::OfflineRouter::open(vec![tiles], None)
            .ok()
            .unwrap();
        check_ferrostar_guidance(
            &router,
            &[
                ("auto", point(47.7062, -122.3255), point(47.4502, -122.3088)),
                (
                    "pedestrian",
                    point(47.6094, -122.3422),
                    point(47.6205, -122.3493),
                ),
                (
                    "bicycle",
                    point(47.6510, -122.3500),
                    point(47.6553, -122.3035),
                ),
            ],
        );

        let routes = ferrostar_routes(
            &router,
            "auto",
            "en-US",
            DistanceUnits::Kilometers,
            point(47.7062, -122.3255),
            point(47.4502, -122.3088),
        );
        let banners: Vec<_> = routes[0]
            .steps
            .iter()
            .flat_map(|step| &step.visual_instructions)
            .collect();
        assert!(
            banners
                .iter()
                .any(|banner| !banner.primary_content.exit_numbers.is_empty())
        );
        assert!(banners.iter().any(|banner| {
            banner
                .sub_content
                .as_ref()
                .is_some_and(|sub| sub.lane_info.is_some())
        }));
    }

    #[test]
    fn the_request_asks_valinor_for_its_legs_details() {
        // A ride and a walk, by wheelchair too, ask for their elevation as well.
        for adapter in [adapter(), walking(false).unwrap(), walking(true).unwrap()] {
            let body = body(adapter);
            assert_eq!(body["valinor_leg_details"], true);
            assert_eq!(body["elevation_interval"], 30);
            // Ferrostar's own keys are still there.
            assert_eq!(body["format"], "osrm");
            assert_eq!(body["filters"]["action"], "include");
        }
        // A drive doesn't.
        for costing in ["auto", "motorcycle", "truck"] {
            let adapter = DirectionsAdapter::valhalla(
                "http://router/route".into(),
                costing.into(),
                2,
                "en-US".into(),
                DistanceUnits::Miles,
                false,
            )
            .unwrap();
            let body = body(adapter);
            assert_eq!(body["valinor_leg_details"], true, "{costing}");
            assert!(body.get("elevation_interval").is_none(), "{costing}");
        }
    }

    /// Valinor's answers, with its legs' details, to mainline Valhalla's own trips across
    /// Seattle: the routes of [`SEATTLE_ALTERNATES`], two rides and two walks. Written
    /// by `write_leg_details_fixtures` in `valinor-tyr`. The trips were built without
    /// elevation, so these have none.
    fn seattle_details(case: &str) -> serde_json::Value {
        fixture(&format!("fixtures/seattle_{case}_details.json"))
    }

    /// How many runs Valinor gives each route of `body`.
    fn valinor_run_counts(body: &serde_json::Value) -> Vec<usize> {
        body["routes"]
            .as_array()
            .unwrap()
            .iter()
            .map(|route| {
                route["legs"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|leg| leg["valinor_details"]["runs"].as_array().unwrap().len())
                    .sum()
            })
            .collect()
    }

    /// Checks that `route`'s runs, made from Valinor's, cover it: that they add up to
    /// what Ferrostar says it takes, to the 2 ms and the decimeter that rounding each
    /// step and each run leaves, and each run's speed is its own distance over its
    /// duration.
    fn check_valinors_runs_cover(route: &DirectionsRoute) {
        let duration: f64 = route.runs.iter().map(|run| run.duration).sum();
        let distance: f64 = route.runs.iter().map(|run| run.distance).sum();
        assert!(
            (duration - route.duration).abs() < 0.005,
            "{duration} s of {}",
            route.duration
        );
        assert!(
            (distance - route.distance).abs() < 0.1,
            "{distance} m of {}",
            route.distance
        );
        for run in &route.runs {
            assert!(run.duration > 0.0 && run.distance > 0.0, "{run:?}");
            assert_eq!(run.speed, run.distance / run.duration);
        }
    }

    /// Where each of `runs` starts along the route, to the meter, with the run.
    fn placed(runs: &[DirectionsRun]) -> Vec<(f64, &DirectionsRun)> {
        let mut start = 0.0;
        runs.iter()
            .map(|run| {
                let placed = (f64::round(start), run);
                start += run.distance;
                placed
            })
            .collect()
    }

    #[test]
    fn a_drives_runs_from_valinor_have_kinds_and_the_toll_where_it_is() {
        use DirectionsRunKind::{Freeway, MainRoad, Street};
        let body = seattle_details("auto_alternates");
        let routes = parse(&body);
        assert_eq!(routes.len(), 3);
        // Valinor's runs, which split wherever the router's speed changes, come down to
        // about a dozen.
        assert_eq!(valinor_run_counts(&body), [52, 63, 49]);
        let counts: Vec<usize> = routes.iter().map(|route| route.runs.len()).collect();
        assert_eq!(counts, [7, 11, 13]);
        for route in &routes {
            check_valinors_runs_cover(route);
            assert!(route.elevation.is_none());
            assert_eq!((route.trail_share, route.bike_lane_share), (0.0, 0.0));
            assert!(!route.has_stairs);
            for run in &route.runs {
                // A drive's three kinds, and a motorway is a freeway.
                assert!(matches!(run.kind, Some(Freeway | MainRoad | Street)));
                assert_eq!(run.motorway, run.kind == Some(Freeway), "{run:?}");
                assert!(!run.ferry);
            }
        }

        // The first is a street to start, main roads, 10.3 km of Interstate 5, and main
        // roads again.
        let kinds: Vec<(f64, Option<DirectionsRunKind>)> = placed(&routes[0].runs)
            .iter()
            .map(|(start, run)| (*start, run.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                (0.0, Some(Street)),
                (54.0, Some(MainRoad)),
                (595.0, Some(MainRoad)),
                (3390.0, Some(Freeway)),
                (4079.0, Some(Freeway)),
                (13735.0, Some(MainRoad)),
                (13946.0, Some(MainRoad)),
            ]
        );
        assert!(routes[0].runs.iter().all(|run| !run.toll));
        assert!(routes[1].runs.iter().all(|run| !run.toll));

        // The third takes State Route 99 through its tolled tunnel. The answer marks
        // every intersection of its 7.8 km step on SR 99 as tolled, since the maneuver
        // is, in part. The runs are tolled for the 3.8 km that the road is: the ramp
        // down to the tunnel, then the tunnel and the road out of it, a motorway.
        let tolled: Vec<(f64, f64, Option<DirectionsRunKind>)> = placed(&routes[2].runs)
            .iter()
            .filter(|(_, run)| run.toll)
            .map(|(start, run)| (*start, run.distance.round(), run.kind))
            .collect();
        assert_eq!(
            tolled,
            [
                (7379.0, 272.0, Some(MainRoad)),
                (7651.0, 3485.0, Some(Freeway)),
            ]
        );
        let step = &body["routes"][2]["legs"][0]["steps"][10];
        assert_eq!(step["ref"], "SR 99");
        assert_eq!(step["distance"], 7803.0);
        assert!(
            step["intersections"]
                .as_array()
                .unwrap()
                .iter()
                .all(|intersection| intersection["classes"]
                    .as_array()
                    .unwrap()
                    .contains(&json!("toll")))
        );
        // What the route as a whole has is as the intersections say, as before.
        assert!(routes[2].has_toll && routes[2].has_motorway && !routes[2].has_ferry);
    }

    #[test]
    fn a_rides_runs_from_valinor_say_how_much_is_trail_and_bike_lane() {
        use DirectionsRunKind::{BikeLane, SharedRoad, Trail};
        // From Capitol Hill to Columbia City: nearly half in bike lanes, a sixth on
        // trails.
        let body = seattle_details("bicycle_capitol_hill_to_columbia_city");
        let routes = parse(&body);
        let route = &routes[0];
        check_valinors_runs_cover(route);
        // A ride's speed follows the grade, so Valinor's runs are many; they come down
        // to the stretches of each kind.
        assert_eq!(valinor_run_counts(&body), [171]);
        assert_eq!(route.runs.len(), 16);
        for run in &route.runs {
            assert!(matches!(run.kind, Some(Trail | BikeLane | SharedRoad)));
            assert!(!run.motorway && !run.toll && !run.ferry);
        }
        assert!((route.trail_share - 0.170).abs() < 0.001, "{route:?}");
        assert!((route.bike_lane_share - 0.481).abs() < 0.001);
        assert!(!route.has_stairs);
        // The longest run is 3.2 km of bike lane down the middle of it.
        let longest = route
            .runs
            .iter()
            .max_by(|a, b| a.distance.total_cmp(&b.distance))
            .unwrap();
        assert_eq!(longest.kind, Some(BikeLane));
        assert!((longest.distance - 3165.0).abs() < 1.0);

        // From Fremont to the university, along the Burke-Gilman Trail: mostly trail.
        let body = seattle_details("bicycle_fremont_to_uw");
        let routes = parse(&body);
        let route = &routes[0];
        check_valinors_runs_cover(route);
        assert_eq!(valinor_run_counts(&body), [81]);
        let kinds: Vec<Option<DirectionsRunKind>> = route.runs.iter().map(|run| run.kind).collect();
        assert_eq!(
            kinds,
            [
                Some(SharedRoad),
                Some(BikeLane),
                Some(BikeLane),
                Some(Trail),
                Some(Trail),
                Some(SharedRoad),
            ]
        );
        assert!((route.trail_share - 0.661).abs() < 0.001);
        assert!((route.bike_lane_share - 0.143).abs() < 0.001);
    }

    #[test]
    fn a_walks_runs_from_valinor_say_whether_it_has_stairs() {
        use DirectionsRunKind::{Path, Sidewalk, Stairs};
        // From Westlake to Capitol Hill: out of the station by its stairs, along the
        // street, and into the other by steps and an escalator.
        let body = seattle_details("pedestrian_westlake_to_capitol_hill");
        let routes = parse(&body);
        let route = &routes[0];
        check_valinors_runs_cover(route);
        assert_eq!(valinor_run_counts(&body), [67]);
        let kinds: Vec<(f64, Option<DirectionsRunKind>)> = placed(&route.runs)
            .iter()
            .map(|(start, run)| (*start, run.kind))
            .collect();
        assert_eq!(
            kinds,
            [
                (0.0, Some(Stairs)),
                (10.0, Some(Path)),
                (64.0, Some(Sidewalk)),
                (1712.0, Some(Path)),
                (1752.0, Some(Stairs)),
                (1757.0, Some(Path)),
                (1763.0, Some(Stairs)),
                (1768.0, Some(Path)),
            ]
        );
        assert!(route.has_stairs);
        assert!((route.trail_share - 0.058).abs() < 0.001);
        assert_eq!(route.bike_lane_share, 0.0);

        // From Pike Place Market to the Space Needle there are none. Each block's
        // footway and each crossing between is a run of its own, a path and a sidewalk
        // in turn, since kinds never join.
        let body = seattle_details("pedestrian_pike_place_to_space_needle");
        let routes = parse(&body);
        let route = &routes[0];
        check_valinors_runs_cover(route);
        assert_eq!(valinor_run_counts(&body), [53]);
        assert_eq!(route.runs.len(), 22);
        assert!(!route.has_stairs);
        for run in &route.runs {
            assert!(matches!(run.kind, Some(Path | Sidewalk)));
        }
        assert!((route.trail_share - 0.616).abs() < 0.001);
    }

    #[test]
    fn each_step_has_its_maneuver() {
        use ManeuverModifier::{Left, SlightLeft, SlightRight};
        let mut body = seattle_details("auto_alternates");
        let routes = parse(&body);
        let maneuvers: Vec<(Option<ManeuverType>, Option<ManeuverModifier>)> = routes[0]
            .steps
            .iter()
            .map(|step| (step.maneuver_type, step.maneuver_modifier))
            .collect();
        assert_eq!(
            maneuvers,
            [
                (Some(ManeuverType::Depart), None),
                (Some(ManeuverType::Turn), Some(Left)),
                (Some(ManeuverType::Turn), Some(Left)),
                (Some(ManeuverType::Turn), Some(SlightRight)),
                (Some(ManeuverType::Fork), Some(SlightLeft)),
                (Some(ManeuverType::OffRamp), Some(SlightLeft)),
                (Some(ManeuverType::Fork), Some(SlightRight)),
                (Some(ManeuverType::OffRamp), Some(SlightLeft)),
                (Some(ManeuverType::Turn), Some(Left)),
                (Some(ManeuverType::Turn), Some(SlightRight)),
                (Some(ManeuverType::Arrive), None),
            ]
        );
        assert!(
            routes[0]
                .steps
                .iter()
                .all(|step| step.roundabout_exit.is_none())
        );
        // The other routes have an on ramp and the end of a road, and a ride new names.
        let types = |route: &DirectionsRoute| -> Vec<ManeuverType> {
            route
                .steps
                .iter()
                .filter_map(|step| step.maneuver_type)
                .collect()
        };
        assert!(types(&routes[1]).contains(&ManeuverType::OnRamp));
        assert!(types(&routes[1]).contains(&ManeuverType::EndOfRoad));
        let ride = parse(&seattle_details("bicycle_fremont_to_uw"));
        assert!(types(&ride[0]).contains(&ManeuverType::NewName));
        // An arrival says which side the place is on, where the router knows.
        let arrival = ride[0].steps.last().unwrap();
        assert_eq!(
            (arrival.maneuver_type, arrival.maneuver_modifier),
            (Some(ManeuverType::Arrive), Some(Left))
        );

        // A word this doesn't know, or none at all, is no maneuver, and nothing else of
        // the answer is lost for it.
        let steps = body["routes"][0]["legs"][0]["steps"]
            .as_array_mut()
            .unwrap();
        steps[1]["maneuver"]["type"] = json!("levitate");
        steps[2]["maneuver"]["modifier"] = json!("upward");
        steps[3]["maneuver"]
            .as_object_mut()
            .unwrap()
            .remove("modifier");
        let routes = parse(&body);
        let steps = &routes[0].steps;
        assert_eq!(
            (steps[1].maneuver_type, steps[1].maneuver_modifier),
            (None, Some(Left))
        );
        assert_eq!(
            (steps[2].maneuver_type, steps[2].maneuver_modifier),
            (Some(ManeuverType::Turn), None)
        );
        assert_eq!(
            (steps[3].maneuver_type, steps[3].maneuver_modifier),
            (Some(ManeuverType::Turn), None)
        );
        assert_eq!(steps[1].road_name.as_deref(), Some("Rainier Avenue South"));
        assert_eq!(routes[0].runs.len(), 7);
    }

    #[test]
    fn every_word_valinor_has_for_a_maneuver_is_read() {
        let read = |kind: &str, modifier: &str| {
            let maneuver = OsrmManeuver {
                kind: Some(kind.into()),
                modifier: Some(modifier.into()),
            };
            (maneuver.maneuver_type(), maneuver.modifier())
        };
        // The types Valinor's serializer writes (`valinor-tyr/src/tyr/osrm/maneuvers.rs`),
        // and OSRM's `roundabout turn`, which it doesn't.
        for (word, kind) in [
            ("depart", ManeuverType::Depart),
            ("arrive", ManeuverType::Arrive),
            ("turn", ManeuverType::Turn),
            ("continue", ManeuverType::Continue),
            ("new name", ManeuverType::NewName),
            ("merge", ManeuverType::Merge),
            ("on ramp", ManeuverType::OnRamp),
            ("off ramp", ManeuverType::OffRamp),
            ("fork", ManeuverType::Fork),
            ("end of road", ManeuverType::EndOfRoad),
            ("roundabout", ManeuverType::Roundabout),
            ("rotary", ManeuverType::Rotary),
            ("roundabout turn", ManeuverType::RoundaboutTurn),
            ("exit roundabout", ManeuverType::ExitRoundabout),
            ("exit rotary", ManeuverType::ExitRotary),
            ("notification", ManeuverType::Notification),
        ] {
            assert_eq!(read(word, "").0, Some(kind), "{word}");
        }
        for (word, modifier) in [
            ("uturn", ManeuverModifier::UTurn),
            ("sharp right", ManeuverModifier::SharpRight),
            ("right", ManeuverModifier::Right),
            ("slight right", ManeuverModifier::SlightRight),
            ("straight", ManeuverModifier::Straight),
            ("slight left", ManeuverModifier::SlightLeft),
            ("left", ManeuverModifier::Left),
            ("sharp left", ManeuverModifier::SharpLeft),
        ] {
            assert_eq!(read("", word).1, Some(modifier), "{word}");
        }
        assert_eq!(read("", ""), (None, None));
        assert_eq!(read("Turn", "LEFT"), (None, None));
        let unsaid = OsrmManeuver {
            kind: None,
            modifier: None,
        };
        assert_eq!((unsaid.maneuver_type(), unsaid.modifier()), (None, None));
    }

    #[test]
    fn an_answer_without_valinors_details_is_read_as_before() {
        // Mainline Valhalla's, and Valinor's own from before it had any: the runs are
        // made from the annotation, and say nothing of kinds or elevation.
        for path in ["fixtures/wallingford_osrm.json", ANDORRA_CROSS_COUNTRY] {
            let body = fixture(path);
            let routes = parse(&body);
            let route = &routes[0];
            check_runs_cover(route, &body["routes"][0]["legs"]);
            assert!(route.runs.iter().all(|run| run.kind.is_none()), "{path}");
            assert!(route.elevation.is_none());
            assert_eq!((route.trail_share, route.bike_lane_share), (0.0, 0.0));
            assert!(!route.has_stairs);
        }

        // With its details taken out, Valinor's answer has no runs to make from an
        // annotation it wasn't asked for, and the rest is as it was.
        let detailed = seattle_details("auto_alternates");
        let mut plain = detailed.clone();
        for route in plain["routes"].as_array_mut().unwrap() {
            let details = route["legs"][0]
                .as_object_mut()
                .unwrap()
                .remove("valinor_details");
            assert!(details.is_some());
        }
        assert_eq!(plain, fixture(SEATTLE_ALTERNATES));
        let (detailed, plain) = (parse(&detailed), parse(&plain));
        for (detailed, plain) in detailed.iter().zip(&plain) {
            assert!(plain.runs.is_empty() && !detailed.runs.is_empty());
            assert_eq!(detailed.steps, plain.steps);
            assert_eq!(detailed.road_names, plain.road_names);
            assert_eq!(detailed.has_toll, plain.has_toll);
            assert_eq!(detailed.has_motorway, plain.has_motorway);
            assert_eq!(detailed.duration, plain.duration);
            assert_eq!(detailed.distance, plain.distance);
        }

        // A route with details for only some of its legs falls back for all of it.
        let mut body = fixture(
            "../../valinor/valinor-tyr/fixtures/captures/andorra/auto_three_legs/osrm/response.json",
        );
        let legs = body["routes"][0]["legs"].as_array_mut().unwrap();
        assert_eq!(legs.len(), 2);
        legs[0]["valinor_details"] = json!({ "runs": [{
            "duration": 60.0, "distance": 600.0, "speed": 10.0, "travel_mode": "drive",
            "road_class": "primary", "use": "road",
        }] });
        let routes = parse(&body);
        assert!(routes[0].runs.iter().all(|run| run.kind.is_none()));
    }

    /// The offline router over the Andorra fixture's tiles, which have elevation.
    fn andorra_router() -> crate::api::router::OfflineRouter {
        let tiles = std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../valinor/valhalla-graphtile/fixtures/andorra-tiles.tar");
        crate::api::router::OfflineRouter::open(vec![tiles.to_string_lossy().into()], None)
            .ok()
            .unwrap()
    }

    /// The app's adapter for `costing`, and the router's answer to its request for a
    /// way from Andorra la Vella to `to`, departing in a Wednesday's evening peak and
    /// not now: the router's control delays, and so the congestion that cuts a drive's
    /// runs, differ by the hour.
    fn andorra_answer(
        router: &crate::api::router::OfflineRouter,
        costing: &str,
        to: DirectionsPoint,
    ) -> (DirectionsAdapter, Vec<u8>) {
        let adapter = DirectionsAdapter::valhalla(
            "http://router/route".into(),
            costing.into(),
            0,
            "en-US".into(),
            DistanceUnits::Kilometers,
            false,
        )
        .unwrap();
        let request = adapter.request(point(42.5078, 1.5211), to).unwrap();
        let mut body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
        body["date_time"] = json!({ "type": 1, "value": "2026-12-09T17:30" });
        let response = router.route(serde_json::to_vec(&body).unwrap());
        assert_eq!(response.status, 200, "{costing}");
        (adapter, response.body)
    }

    #[test]
    fn a_ride_and_a_walk_from_the_router_have_their_elevation() {
        let router = andorra_router();
        // A ride up the valley to Ordino, 7.9 km, and a walk across town, 1.5 km.
        for (costing, to, heights, first, last, climb, descent) in [
            (
                "bicycle",
                point(42.5562, 1.5331),
                263,
                1038.6,
                1296.2,
                378.0,
                123.0,
            ),
            (
                "pedestrian",
                point(42.5099, 1.5357),
                52,
                1038.8,
                1028.0,
                10.2,
                21.0,
            ),
        ] {
            let (adapter, answer) = andorra_answer(&router, costing, to);
            let routes = adapter.parse(answer).unwrap();
            let route = &routes[0];
            check_valinors_runs_cover(route);
            assert!(route.runs.iter().all(|run| run.kind.is_some()), "{costing}");
            let elevation = route.elevation.as_ref().expect(costing);
            assert_eq!(elevation.interval, 30.0);
            // One at the start, one every 30 m, and one at the end.
            assert_eq!(elevation.heights.len(), heights, "{costing}");
            assert_eq!(
                elevation.heights.len(),
                (route.distance / 30.0).floor() as usize + 2
            );
            let (start, end) = (elevation.heights[0], elevation.heights[heights - 1]);
            assert!((start - first).abs() < 0.05, "{costing}: {start}");
            assert!((end - last).abs() < 0.05, "{costing}: {end}");
            assert!(
                (elevation.climb - climb).abs() < 0.05,
                "{costing}: {elevation:?}"
            );
            assert!((elevation.descent - descent).abs() < 0.05, "{costing}");
            // The climbs less the descents is the rise from one end to the other, but
            // for under 3 m of ripple at each end.
            let rise = f64::from(end - start);
            assert!((elevation.climb - elevation.descent - rise).abs() < 6.0);
        }
    }

    #[test]
    fn a_drive_from_the_router_has_runs_of_its_roads_and_no_elevation() {
        use DirectionsRunKind::MainRoad;
        let router = andorra_router();
        // The length of Andorra, to the far end of the tolled Envalira tunnel.
        let (adapter, answer) = andorra_answer(&router, "auto", point(42.5425, 1.7336));
        let body: serde_json::Value = serde_json::from_slice(&answer).unwrap();
        let routes = adapter.parse(answer.clone()).unwrap();
        let route = &routes[0];
        check_valinors_runs_cover(route);
        assert!(route.elevation.is_none());
        assert_eq!(valinor_run_counts(&body), [162]);
        // The router's own delays at the traffic signals on the way are congestion on the
        // approach to each, which cuts a run or two more than the roads alone do.
        assert_eq!(route.runs.len(), 37);
        assert!(
            route
                .runs
                .iter()
                .any(|run| run.congestion == Some(DirectionsCongestion::Moderate))
        );
        // The toll is on the tunnel and its approach, 3.3 km, and not on the 263 m of
        // free road between the two that the maneuver takes in.
        let tolled: Vec<(f64, Option<DirectionsRunKind>)> = route
            .runs
            .iter()
            .filter(|run| run.toll)
            .map(|run| (run.distance.round(), run.kind))
            .collect();
        assert_eq!(
            tolled,
            [
                (173.0, Some(MainRoad)),
                (193.0, Some(MainRoad)),
                (2975.0, Some(MainRoad)),
            ]
        );
        assert!(route.has_toll);

        // The same answer without its details is read from its annotation, as an older
        // server's is: no kinds, and the toll on the whole maneuver, 3.6 km.
        let mut plain = body.clone();
        plain["routes"][0]["legs"][0]
            .as_object_mut()
            .unwrap()
            .remove("valinor_details");
        let routes = adapter.parse(serde_json::to_vec(&plain).unwrap()).unwrap();
        let fallback = &routes[0];
        check_runs_cover(fallback, &plain["routes"][0]["legs"]);
        assert!(fallback.runs.iter().all(|run| run.kind.is_none()));
        let tolled: f64 = fallback
            .runs
            .iter()
            .filter(|run| run.toll)
            .map(|run| run.distance)
            .sum();
        assert!((tolled - 3604.0).abs() < 10.0, "{tolled}");
        assert_eq!(fallback.steps, route.steps);
        assert_eq!(fallback.road_names, route.road_names);
    }

    #[test]
    fn a_roundabouts_step_says_which_exit() {
        let router = andorra_router();
        let adapter = DirectionsAdapter::valhalla(
            "http://router/route".into(),
            "auto".into(),
            0,
            "en-US".into(),
            DistanceUnits::Kilometers,
            false,
        )
        .unwrap();
        let request = adapter
            .request(point(42.505, 1.52), point(42.505, 1.515))
            .unwrap();
        let routes = adapter.parse(router.route(request.body).body).unwrap();
        let exits: Vec<(Option<ManeuverType>, Option<u8>)> = routes[0]
            .steps
            .iter()
            .filter(|step| step.roundabout_exit.is_some())
            .map(|step| (step.maneuver_type, step.roundabout_exit))
            .collect();
        // Into the one roundabout on the way, and out by its third exit.
        assert_eq!(exits, [(Some(ManeuverType::Roundabout), Some(3))]);
    }
}
