//! Turn-by-turn navigation along a [`NavigableRoute`], on Ferrostar's navigation controller.
//!
//! Ferrostar has no Flutter layer, so what its Kotlin and Swift `FerrostarCore` do is split:
//! the state the controller threads through each fix stays here, in a [`NavigationSession`],
//! since it holds Rust step-advance conditions Dart can't carry; when to reroute, which
//! announcements to speak, where fixes come from, and what to draw are Dart's. Nothing here
//! assumes a screen, so the same session can feed the phone, Android Auto or CarPlay.
//!
//! Each fix comes back as a [`NavUpdate`]: only what changes as you go, with indexes into
//! what Dart already has (the route's steps and line), rather than a copy of the whole state.

use super::directions::{
    DirectionsAdapter, DirectionsError, DirectionsPoint, DirectionsRequest, NavigableRoute,
    SpeedLimitSign, SpeedLimitUnit,
};
use super::matching::MatchedPosition;
use super::route_context::RouteContext;
use crate::off_route::{self, Detector, Estimate, Level, Observation};
use crate::session_log;
use ferrostar::algorithms::deviation_from_line;
use ferrostar::deviation_detection::{
    DeviationKind, RouteDeviation, RouteDeviationDetector, RouteDeviationTracking,
};
use ferrostar::models::{
    CourseOverGround, DrivingSide, LaneInfo, ManeuverModifier as FerrostarModifier,
    ManeuverType as FerrostarManeuverType, Route, RouteStep, Speed, SpokenInstruction,
    UserLocation, VisualInstruction, VisualInstructionContent,
};
use ferrostar::navigation_controller::models::{
    CourseFiltering, NavState, NavigationControllerConfig, TripState, WaypointAdvanceMode,
};
use ferrostar::navigation_controller::step_advance::conditions::DistanceToEndOfStepCondition;
use ferrostar::navigation_controller::step_advance::{
    SerializableStepAdvanceCondition, StepAdvanceCondition, StepAdvanceConditionSerializable,
    StepAdvanceResult,
};
use ferrostar::navigation_controller::{Navigator, create_navigator};
use ferrostar::simulation::{
    LocationBias, LocationSimulationState, advance_location_simulation,
    location_simulation_from_coordinates,
};
use flutter_rust_bridge::frb;
use geo::{Coord, LineString, Point};
use nav_log::proto::{self, route::Reason, text_log};
use std::sync::{Arc, Mutex};
use std::time::{Duration, UNIX_EPOCH};

/// A fix from the device's location provider, or a simulated one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavLocation {
    pub lat: f64,
    pub lng: f64,
    /// How far off the fix may be, in meters.
    pub horizontal_accuracy: f64,
    /// The direction of travel, in degrees clockwise from true north.
    pub course: Option<f64>,
    /// How far off the course may be, in degrees. Ignored without a course.
    pub course_accuracy: Option<f64>,
    /// In meters per second.
    pub speed: Option<f64>,
    /// How far off the speed may be, in meters per second. Ignored without a speed.
    pub speed_accuracy: Option<f64>,
    /// When the fix was taken, in milliseconds since the Unix epoch.
    pub timestamp_ms: i64,
    /// Arrival order within a recorded trip. Timestamps alone need not be unique.
    pub fix_id: Option<u32>,
}

impl From<NavLocation> for UserLocation {
    fn from(l: NavLocation) -> Self {
        let millis = Duration::from_millis(l.timestamp_ms.unsigned_abs());
        let timestamp = if l.timestamp_ms >= 0 {
            UNIX_EPOCH + millis
        } else {
            UNIX_EPOCH - millis
        };
        Self {
            coordinates: DirectionsPoint {
                lat: l.lat,
                lng: l.lng,
            }
            .into(),
            horizontal_accuracy: l.horizontal_accuracy,
            course_over_ground: l.course.filter(|c| c.is_finite()).map(|course| {
                // Ferrostar keeps whole degrees in [0, 360), so 359.6 is 0.
                let degrees = (course.rem_euclid(360.0).round() as u16) % 360;
                CourseOverGround {
                    degrees,
                    accuracy: l.course_accuracy.map(whole_degrees),
                }
            }),
            timestamp,
            speed: l.speed.map(|value| Speed {
                value,
                accuracy: l.speed_accuracy,
            }),
        }
    }
}

/// `degrees` as Ferrostar keeps a course's accuracy, in whole degrees.
fn whole_degrees(degrees: f64) -> u16 {
    degrees.round().clamp(0.0, f64::from(u16::MAX)) as u16
}

impl From<UserLocation> for NavLocation {
    fn from(l: UserLocation) -> Self {
        let timestamp_ms = match l.timestamp.duration_since(UNIX_EPOCH) {
            Ok(after) => after.as_millis() as i64,
            Err(before) => -(before.duration().as_millis() as i64),
        };
        Self {
            lat: l.coordinates.lat,
            lng: l.coordinates.lng,
            horizontal_accuracy: l.horizontal_accuracy,
            course: l.course_over_ground.map(|c| f64::from(c.degrees)),
            course_accuracy: l.course_over_ground.and_then(|c| c.accuracy).map(f64::from),
            speed: l.speed.map(|s| s.value),
            speed_accuracy: l.speed.and_then(|s| s.accuracy),
            fix_id: None,
            timestamp_ms,
        }
    }
}

/// How you're traveling, which decides when a step is done and when you're off the route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavigationMode {
    Driving,
    Cycling,
    Walking,
}

/// How near the end of a step a car must come before the step can be done, in meters.
///
/// A step's end is its maneuver's point, in the middle of the intersection. At 50 km/h a
/// car covers 14 m between fixes a second apart, so 30 m catches two or more fixes there
/// even with the fix a few meters off, while a parallel street a block away is farther.
const DRIVING_ENTRY: u16 = 30;

/// How far a car must then be from the step's line before the next step starts, in meters.
///
/// Small, so the banner turns over as soon as the car is around the corner, not a block
/// later; it only has to be past the noise of a fix taken while still in the intersection.
const DRIVING_EXIT: u16 = 5;

/// The worst accuracy a fix may have to advance a car's step, in meters: a fix any worse
/// than the entry radius can't say which side of the intersection the car is on.
const DRIVING_ADVANCE_ACCURACY: u16 = 32;

/// How near the destination a car must come to arrive, in meters.
///
/// The destination is the point Valhalla snapped to the road; a car pulls up at the curb or
/// into a driveway beside it, a few car lengths away, and the trip should end there rather
/// than wait for the car to drive over the point.
const DRIVING_ARRIVAL: u16 = 20;

/// How far from the route a car may be before it's off it, in meters, where its fix
/// couldn't be matched to a road (see [`DRIVING_MATCHED_DEVIATION`] for where it could).
///
/// Wide enough for a divided highway's far side and for fixes thrown 20 to 30 m in a city's
/// canyons, which would otherwise ask for a new route on every block; narrow enough that a
/// turn onto the wrong street shows within a few seconds.
const DRIVING_DEVIATION: f64 = 50.0;

/// The worst accuracy a fix may have to count a car as off the route, in meters: half the
/// deviation, so that noise alone can't put a fix past it.
const DRIVING_DEVIATION_ACCURACY: u16 = 25;

/// How near the end of a step a bicycle must come before the step can be done, in meters.
///
/// Between a car's and a walker's: a bicycle covers 5 m or so between fixes, but rides on
/// paths and cycle tracks set back from the road the step follows.
const CYCLING_ENTRY: u16 = 25;

/// How far past the end of the step the bicycle's position on the route must move before
/// the next step starts, in meters.
///
/// Measured along the route rather than from the fix, since riders cross at crosswalks and
/// ride on the far side of the street; as small as a car's for the same reason as a car's.
const CYCLING_EXIT: u16 = 5;

/// The worst accuracy a fix may have to advance a bicycle's step, in meters, as for a car.
const CYCLING_ADVANCE_ACCURACY: u16 = 32;

/// How near the destination a bicycle must come to arrive, in meters: it's ridden up to the
/// door or the rack, closer than a car can park.
const CYCLING_ARRIVAL: u16 = 15;

/// How far from the route a bicycle may be before it's off it, in meters, where its fix
/// couldn't be matched to a road: a path beside a road or across a park is often 20 m or
/// more from the street Valhalla routed along.
const CYCLING_DEVIATION: f64 = 40.0;

/// The worst accuracy a fix may have to count a bicycle as off the route, in meters: half
/// the deviation, as for a car.
const CYCLING_DEVIATION_ACCURACY: u16 = 20;

/// How near the end of a step a walker must come before the step can be done, in meters:
/// Ferrostar's recommendation for walking, which covers either side of a wide street.
const WALKING_ENTRY: u16 = 20;

/// How far past the end of the step the walker's position on the route must move before the
/// next step starts, in meters.
///
/// Measured along the route, as for a bicycle, since walkers keep to whichever sidewalk
/// they're on; Ferrostar recommends 2 to 5 m, and at walking pace 3 m is a step or two
/// around the corner.
const WALKING_EXIT: u16 = 3;

/// The worst accuracy a fix may have to advance a walker's step, in meters: Ferrostar's
/// default, a little worse than a phone in a pocket among buildings usually reports.
const WALKING_ADVANCE_ACCURACY: u16 = 25;

/// How near the destination a walker must come to arrive, in meters: at the door, or across
/// the street from it.
const WALKING_ARRIVAL: u16 = 10;

/// How far from the route a walker may be before they're off it, in meters, where their
/// fix couldn't be matched to a way: a wide street's far sidewalk, or a shortcut across a
/// plaza, is still on the way.
const WALKING_DEVIATION: f64 = 30.0;

/// The worst accuracy a fix may have to count a walker as off the route, in meters: half the
/// deviation, as for a car.
const WALKING_DEVIATION_ACCURACY: u16 = 15;

/// How far from the route a car's matched position may be before it's off it, in meters.
///
/// A matched position is on a road's centerline, and the route's line is drawn along the
/// same centerlines, so on the route the two are a meter or so apart, whatever the fix's
/// noise. Off it, the matched road is another road: a parallel street 15 m away, or the
/// frontage road beside a highway, which the unmatched 50 m can't tell from the route.
/// 10 m leaves room for where the two lines are drawn differently, as at the corners of
/// a turn, and is less than the narrowest gap between two parallel roads that matters.
const DRIVING_MATCHED_DEVIATION: f64 = 10.0;

/// How far from the route a bicycle's matched position may be before it's off it, in
/// meters: as for a car, since a cycle track or path is its own way in the tiles, and the
/// route follows it when it's the way to go.
const CYCLING_MATCHED_DEVIATION: f64 = 10.0;

/// How far from the route a walker's matched position may be before they're off it, in
/// meters: wider than a car's, since the tiles often draw a sidewalk as its own way beside
/// the street the route takes, and a walker crosses between them freely.
const WALKING_MATCHED_DEVIATION: f64 = 20.0;

/// The least distance a match may be from its fix before it's implausible, in meters, for
/// a fix that says it's accurate. See [`match_limit`].
const MATCH_LIMIT_FLOOR: f64 = 30.0;

/// How many times its own accuracy a match may be from its fix before it's implausible.
/// See [`match_limit`].
const MATCH_LIMIT_ACCURACIES: f64 = 2.0;

/// The fraction of [`match_limit`] a match must be within to be trusted again after one
/// wasn't, so that a match hovering at the limit doesn't flip the position between the road
/// and the fix on every fix.
const MATCH_RETURN: f64 = 0.7;

/// The accuracy a new route's start is asked for with when it's a matched position, in
/// meters.
///
/// Ferrostar sends `max(5, accuracy)` as the start's `street_side_tolerance`, and a matched
/// position is on the road's centerline, not wherever the fix's noise put it: 5 m, Ferrostar's
/// least, says so, rather than the raw fix's 20 or 30 m in a city's canyons.
const REROUTE_MATCHED_ACCURACY: f64 = 5.0;

/// How near a step's line a stop along the route must be to count as passed when the step
/// is done, in meters.
///
/// The router puts each stop on the road, so the line goes through it; this only allows for
/// rounding, and stays small so that a route that passes a stop's street before reaching
/// the stop doesn't count it early.
const WAYPOINT_RANGE: f64 = 15.0;

/// How far a match may be from its fix, in meters, before it's implausible and the fix is
/// used as it came: 30 m, or twice the fix's own accuracy if that's more.
///
/// A good fix is within a few meters of where you are, and you're on a road, so a match
/// farther off than that has put you on the wrong road, or on a road while you're in a
/// parking lot or a plaza. A poor fix may be honestly that far off, so the limit grows with
/// it, rather than throwing away a match exactly when it's most useful.
pub(crate) fn match_limit(horizontal_accuracy: f64) -> f64 {
    MATCH_LIMIT_FLOOR.max(MATCH_LIMIT_ACCURACIES * horizontal_accuracy)
}

/// The distance between two points along the ground, in meters.
pub(crate) fn meters_between(a_lat: f64, a_lng: f64, b_lat: f64, b_lng: f64) -> f64 {
    const EARTH_RADIUS: f64 = 6_371_008.8;
    let (a_lat, b_lat) = (a_lat.to_radians(), b_lat.to_radians());
    let d_lat = b_lat - a_lat;
    let d_lng = (b_lng - a_lng).to_radians();
    let h = (d_lat / 2.0).sin().powi(2) + a_lat.cos() * b_lat.cos() * (d_lng / 2.0).sin().powi(2);
    2.0 * EARTH_RADIUS * h.sqrt().asin()
}

/// Whether to use each fix's match or the fix itself, with hysteresis.
///
/// Starts trusting matches, so the first plausible one is used.
#[frb(ignore)]
#[derive(Clone, Copy, Debug, Default)]
struct MatchSelection {
    /// Whether the last fix was used as it came, so a match must be within
    /// [`MATCH_RETURN`] of the limit to be used again.
    on_raw: bool,
}

impl MatchSelection {
    /// Where navigation puts you for `raw`, given its `matched` position if it had one, and
    /// whether that's the match.
    ///
    /// The match keeps the fix's accuracy, speed and time, so Ferrostar's accuracy gates
    /// still judge it by how good the fix was; its course is the road's heading there, or
    /// the fix's own course where the match has no heading.
    fn effective(
        &mut self,
        raw: NavLocation,
        matched: Option<MatchedPosition>,
    ) -> (NavLocation, bool) {
        let limit = match_limit(raw.horizontal_accuracy);
        let allowed = if self.on_raw {
            MATCH_RETURN * limit
        } else {
            limit
        };
        let plausible =
            matched.filter(|m| meters_between(raw.lat, raw.lng, m.lat, m.lng) <= allowed);
        self.on_raw = plausible.is_none();
        match plausible {
            Some(m) => (
                NavLocation {
                    lat: m.lat,
                    lng: m.lng,
                    course: m.heading.or(raw.course),
                    // The road's heading is as good as the tiles, not the fix's estimate.
                    course_accuracy: if m.heading.is_some() {
                        None
                    } else {
                        raw.course_accuracy
                    },
                    ..raw
                },
                true,
            ),
            None => (raw, false),
        }
    }
}

/// The locations navigation fed Ferrostar lately, and whether each was a match, for
/// [`MatchAwareDeviation`] to look up; and, while a fix is being given to Ferrostar, the
/// off-route detector's verdict on it, when that verdict is what puts the fix off the
/// route or keeps it on.
///
/// Ferrostar asks its detector about a trip state, which holds a location but not how it
/// was made. It asks about the state before the fix it's given (one fix late), so the last
/// two locations fed are kept, and each is found by its position and time; that way the
/// detector is right whichever of them Ferrostar asks about.
#[frb(ignore)]
#[derive(Debug, Default)]
struct FedLocations {
    recent: Mutex<Vec<(NavLocation, bool)>>,
    /// Whether the off-route detector puts the fix being given to Ferrostar off the route,
    /// while its estimate decides that ([`NavigationSession::set_estimate_decides`]); none
    /// otherwise, and between fixes.
    ///
    /// It holds for every question Ferrostar asks while it takes the fix: the first, about
    /// the location before it, and those about the fix itself after a step is done. All of
    /// them go into the one update for the fix, so the update is off the route exactly
    /// when the estimate for the fix is.
    off_route_verdict: Mutex<Option<(bool, NavLocation)>>,
}

impl FedLocations {
    /// Sets [`Self::off_route_verdict`].
    fn set_verdict(&self, verdict: Option<(bool, NavLocation)>) {
        *self
            .off_route_verdict
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = verdict;
    }

    fn verdict(&self) -> Option<(bool, NavLocation)> {
        *self
            .off_route_verdict
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }

    fn push(&self, location: NavLocation, matched: bool) {
        let mut recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        if recent.len() >= 2 {
            recent.remove(0);
        }
        recent.push((location, matched));
    }

    /// Whether `location` was fed as a match; false for one not fed lately, so it's held to
    /// the wider unmatched threshold.
    fn was_matched(&self, location: &NavLocation) -> bool {
        let recent = self.recent.lock().unwrap_or_else(|e| e.into_inner());
        recent.iter().rev().any(|(fed, matched)| {
            *matched
                && fed.lat == location.lat
                && fed.lng == location.lng
                && fed.timestamp_ms == location.timestamp_ms
        })
    }
}

/// Ferrostar's static distance from the route's line, with a threshold that depends on
/// whether the location checked was matched to a road.
///
/// A matched position is on a centerline, as the route's line is, so a small distance
/// already means another road; a raw fix carries its noise, so it needs the wide threshold.
/// Otherwise this is Ferrostar's `StaticThreshold` check: fixes worse than the accuracy
/// gate say nothing, and a location near a later step is off the step but on the route.
///
/// While the off-route detector's estimate decides ([`FedLocations::off_route_verdict`]),
/// the thresholds no longer say whether the location is off the route; the estimate does:
///
/// - Off: the location is off the route, as far from it as the current step's line,
///   which is the distance the thresholds would have reported. The accuracy gate doesn't
///   apply, since the estimate has already weighed the fix's accuracy.
/// - Not off: what the thresholds say, except that off the route becomes no deviation. Off
///   the step but on a later one stays as it is: it isn't a reason for a new route, and
///   [`PastStepOr`] relies on it to move on from a step the location went past.
struct MatchAwareDeviation {
    /// The threshold for a matched position, in meters.
    matched: f64,
    /// The threshold for a fix used as it came, in meters.
    raw: f64,
    /// The worst accuracy a fix may have to count as off the route, in meters.
    minimum_horizontal_accuracy: f64,
    fed: Arc<FedLocations>,
}

impl RouteDeviationDetector for MatchAwareDeviation {
    fn check_route_deviation(&self, _route: Route, trip_state: TripState) -> RouteDeviation {
        let TripState::Navigating {
            user_location,
            remaining_steps,
            ..
        } = trip_state
        else {
            return RouteDeviation::NoDeviation;
        };
        match self.fed.verdict() {
            // Ferrostar starts with the previous location. The verdict and
            // its distance must both describe the current effective fix.
            Some((true, at)) => off_route_from_steps(Point::new(at.lng, at.lat), &remaining_steps),
            Some((false, _)) => match self.by_thresholds(user_location, &remaining_steps) {
                RouteDeviation::Deviation {
                    kind: DeviationKind::CompletelyOffRoute { .. },
                } => RouteDeviation::NoDeviation,
                on_route => on_route,
            },
            None => self.by_thresholds(user_location, &remaining_steps),
        }
    }
}

impl MatchAwareDeviation {
    /// What the thresholds say of `user_location`, with the steps left.
    fn by_thresholds(
        &self,
        user_location: UserLocation,
        remaining_steps: &[RouteStep],
    ) -> RouteDeviation {
        if user_location.horizontal_accuracy > self.minimum_horizontal_accuracy {
            return RouteDeviation::NoDeviation;
        }
        let max = if self.fed.was_matched(&user_location.into()) {
            self.matched
        } else {
            self.raw
        };
        deviation_from_steps(Point::from(user_location), remaining_steps, max)
    }
}

/// `at` off the route, as far from it as from the current step's line, as
/// [`deviation_from_steps`] measures it; no deviation when there are no steps left to be
/// off.
fn off_route_from_steps(at: Point, remaining_steps: &[RouteStep]) -> RouteDeviation {
    let Some(current) = remaining_steps.first() else {
        return RouteDeviation::NoDeviation;
    };
    RouteDeviation::Deviation {
        kind: DeviationKind::CompletelyOffRoute {
            deviation_from_route_line: deviation_from_line(&at, &step_line(current)).unwrap_or(0.0),
        },
    }
}

/// A step's line as geo's, x the longitude, as Ferrostar's own (crate-private) conversion.
fn step_line(step: &RouteStep) -> LineString {
    step.geometry
        .iter()
        .map(|c| Coord { x: c.lng, y: c.lat })
        .collect()
}

/// How far `at` is from the steps left, against `max`, as Ferrostar's `StaticThreshold`
/// decides it.
fn deviation_from_steps(at: Point, remaining_steps: &[RouteStep], max: f64) -> RouteDeviation {
    let Some(current) = remaining_steps.first() else {
        return RouteDeviation::NoDeviation;
    };
    let from_step = deviation_from_line(&at, &step_line(current)).unwrap_or(0.0);
    if from_step <= max {
        return RouteDeviation::NoDeviation;
    }
    let on_later_step = remaining_steps[1..]
        .iter()
        .any(|step| deviation_from_line(&at, &step_line(step)).unwrap_or(f64::MAX) <= max);
    RouteDeviation::Deviation {
        kind: if on_later_step {
            DeviationKind::OffStepOnRoute {
                deviation_from_step_line: from_step,
            }
        } else {
            DeviationKind::CompletelyOffRoute {
                deviation_from_route_line: from_step,
            }
        },
    }
}

/// Ferrostar's entry-and-exit step advance, which can also advance a step the location went
/// past without coming near its end.
///
/// The entry-and-exit conditions only finish a step once the location has come within the
/// entry distance of its end. A location that jumps past a short step never does: a match
/// held at a roundabout's entrance while the car goes around it and up the next street, or a
/// gap in the fixes. Ferrostar then finds it on a later step
/// ([`DeviationKind::OffStepOnRoute`]), which isn't a reason for a new route, and the trip
/// would wait on the step forever. So the step is also done when the deviation detector puts
/// the location on a later step and farther from this one's line than `beyond`, the entry
/// distance: as far off the step as the entry allows near its end, so a fix's noise at the
/// corner, or a parallel street the route takes later, doesn't skip it. The detector's
/// accuracy gate applies, so a poor fix can't.
///
/// Ferrostar asks about the location against the step it's checking: one fix late as a fix
/// comes in, and then, after a step is done, the same fix again against the next, so a
/// location past several short steps is carried through all of them at once.
struct PastStepOr {
    inner: Arc<dyn StepAdvanceCondition>,
    /// In meters.
    beyond: f64,
}

impl PastStepOr {
    fn past_step(&self, trip_state: &TripState) -> bool {
        matches!(
            trip_state,
            TripState::Navigating {
                deviation: RouteDeviation::Deviation {
                    kind: DeviationKind::OffStepOnRoute {
                        deviation_from_step_line,
                    },
                },
                ..
            } if *deviation_from_step_line > self.beyond
        )
    }
}

impl StepAdvanceCondition for PastStepOr {
    fn should_advance_step(&self, trip_state: TripState) -> StepAdvanceResult {
        if self.past_step(&trip_state) {
            return StepAdvanceResult::advance_to_new_instance(self);
        }
        let inner = self.inner.should_advance_step(trip_state);
        if inner.should_advance() {
            StepAdvanceResult::advance_to_new_instance(self)
        } else {
            StepAdvanceResult::continue_with_state(Arc::new(PastStepOr {
                inner: inner.next_iteration,
                beyond: self.beyond,
            }))
        }
    }

    fn new_instance(&self) -> Arc<dyn StepAdvanceCondition> {
        Arc::new(PastStepOr {
            inner: self.inner.new_instance(),
            beyond: self.beyond,
        })
    }
}

impl StepAdvanceConditionSerializable for PastStepOr {
    /// Only for Ferrostar's web build, which this isn't: the condition it wraps.
    fn to_js(&self) -> SerializableStepAdvanceCondition {
        self.inner.to_js()
    }
}

impl NavigationMode {
    /// How far from the route this way of traveling may be before it's off it: for a
    /// matched position, for a fix used as it came, and the worst accuracy a fix may have to
    /// count either way, in meters.
    fn deviation(self) -> (f64, f64, u16) {
        match self {
            NavigationMode::Driving => (
                DRIVING_MATCHED_DEVIATION,
                DRIVING_DEVIATION,
                DRIVING_DEVIATION_ACCURACY,
            ),
            NavigationMode::Cycling => (
                CYCLING_MATCHED_DEVIATION,
                CYCLING_DEVIATION,
                CYCLING_DEVIATION_ACCURACY,
            ),
            NavigationMode::Walking => (
                WALKING_MATCHED_DEVIATION,
                WALKING_DEVIATION,
                WALKING_DEVIATION_ACCURACY,
            ),
        }
    }

    /// Ferrostar's controller configuration for traveling this way, checking deviation
    /// against the route's line with [`MatchAwareDeviation`], which looks up in `fed`
    /// whether each location was matched.
    fn config(self, fed: Arc<FedLocations>) -> NavigationControllerConfig {
        let (step_advance, entry, arrival, course_filtering) = match self {
            NavigationMode::Driving => (
                SerializableStepAdvanceCondition::DistanceEntryExit {
                    distance_to_end_of_step: DRIVING_ENTRY,
                    distance_after_end_step: DRIVING_EXIT,
                    minimum_horizontal_accuracy: DRIVING_ADVANCE_ACCURACY,
                    has_reached_end_of_current_step: false,
                },
                DRIVING_ENTRY,
                (DRIVING_ARRIVAL, DRIVING_ADVANCE_ACCURACY),
                // A car goes where the road goes; the snapped course keeps the map steady
                // through the noise of a fix's own.
                CourseFiltering::SnapToRoute,
            ),
            NavigationMode::Cycling => (
                SerializableStepAdvanceCondition::DistanceEntryAndSnappedExit {
                    distance_to_end_of_step: CYCLING_ENTRY,
                    distance_after_end_step: CYCLING_EXIT,
                    minimum_horizontal_accuracy: CYCLING_ADVANCE_ACCURACY,
                    has_reached_end_of_current_step: false,
                },
                CYCLING_ENTRY,
                (CYCLING_ARRIVAL, CYCLING_ADVANCE_ACCURACY),
                CourseFiltering::SnapToRoute,
            ),
            NavigationMode::Walking => (
                SerializableStepAdvanceCondition::DistanceEntryAndSnappedExit {
                    distance_to_end_of_step: WALKING_ENTRY,
                    distance_after_end_step: WALKING_EXIT,
                    minimum_horizontal_accuracy: WALKING_ADVANCE_ACCURACY,
                    has_reached_end_of_current_step: false,
                },
                WALKING_ENTRY,
                (WALKING_ARRIVAL, WALKING_ADVANCE_ACCURACY),
                // Walkers cut across plazas and stop to look around; the route's direction
                // would point them the wrong way.
                CourseFiltering::Raw,
            ),
        };
        let (arrival_distance, arrival_accuracy) = arrival;
        let (matched, raw, deviation_accuracy) = self.deviation();
        NavigationControllerConfig {
            waypoint_advance: WaypointAdvanceMode::WaypointAlongAdvancingStep(WAYPOINT_RANGE),
            // Ferrostar's constructors for the entry-and-exit conditions are only in its
            // UniFFI build; its serializable form makes the same conditions.
            step_advance_condition: Arc::new(PastStepOr {
                inner: step_advance.into(),
                beyond: f64::from(entry),
            }),
            arrival_step_advance_condition: Arc::new(DistanceToEndOfStepCondition {
                distance: arrival_distance,
                minimum_horizontal_accuracy: arrival_accuracy,
            }),
            route_deviation_tracking: RouteDeviationTracking::Custom {
                detector: Arc::new(MatchAwareDeviation {
                    matched,
                    raw,
                    minimum_horizontal_accuracy: f64::from(deviation_accuracy),
                    fed,
                }),
            },
            snapped_location_course_filtering: course_filtering,
        }
    }
}

/// Where a trip stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TripStatus {
    /// There's no trip.
    Idle,
    /// On the way.
    Navigating,
    /// Arrived.
    Complete,
}

/// How far from the route you are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDeviation {
    /// On the current step.
    OnRoute,
    /// Off the current step, but on a later one: a shortcut, or a fix that put you ahead.
    /// The route still holds.
    OffStep,
    /// Off the route altogether, which is when to ask for a new one.
    OffRoute,
}

/// What a maneuver is, broadly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManeuverType {
    Turn,
    NewName,
    Depart,
    Arrive,
    Merge,
    OnRamp,
    OffRamp,
    Fork,
    EndOfRoad,
    Continue,
    Roundabout,
    Rotary,
    RoundaboutTurn,
    Notification,
    ExitRoundabout,
    ExitRotary,
}

impl From<FerrostarManeuverType> for ManeuverType {
    fn from(t: FerrostarManeuverType) -> Self {
        match t {
            FerrostarManeuverType::Turn => ManeuverType::Turn,
            FerrostarManeuverType::NewName => ManeuverType::NewName,
            FerrostarManeuverType::Depart => ManeuverType::Depart,
            FerrostarManeuverType::Arrive => ManeuverType::Arrive,
            FerrostarManeuverType::Merge => ManeuverType::Merge,
            FerrostarManeuverType::OnRamp => ManeuverType::OnRamp,
            FerrostarManeuverType::OffRamp => ManeuverType::OffRamp,
            FerrostarManeuverType::Fork => ManeuverType::Fork,
            FerrostarManeuverType::EndOfRoad => ManeuverType::EndOfRoad,
            FerrostarManeuverType::Continue => ManeuverType::Continue,
            FerrostarManeuverType::Roundabout => ManeuverType::Roundabout,
            FerrostarManeuverType::Rotary => ManeuverType::Rotary,
            FerrostarManeuverType::RoundaboutTurn => ManeuverType::RoundaboutTurn,
            FerrostarManeuverType::Notification => ManeuverType::Notification,
            FerrostarManeuverType::ExitRoundabout => ManeuverType::ExitRoundabout,
            FerrostarManeuverType::ExitRotary => ManeuverType::ExitRotary,
        }
    }
}

/// Which way a maneuver goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ManeuverModifier {
    UTurn,
    SharpRight,
    Right,
    SlightRight,
    Straight,
    SlightLeft,
    Left,
    SharpLeft,
}

impl From<FerrostarModifier> for ManeuverModifier {
    fn from(m: FerrostarModifier) -> Self {
        match m {
            FerrostarModifier::UTurn => ManeuverModifier::UTurn,
            FerrostarModifier::SharpRight => ManeuverModifier::SharpRight,
            FerrostarModifier::Right => ManeuverModifier::Right,
            FerrostarModifier::SlightRight => ManeuverModifier::SlightRight,
            FerrostarModifier::Straight => ManeuverModifier::Straight,
            FerrostarModifier::SlightLeft => ManeuverModifier::SlightLeft,
            FerrostarModifier::Left => ManeuverModifier::Left,
            FerrostarModifier::SharpLeft => ManeuverModifier::SharpLeft,
        }
    }
}

/// Which side of the road traffic keeps to, which decides which way roundabouts turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NavDrivingSide {
    Left,
    Right,
}

impl From<DrivingSide> for NavDrivingSide {
    fn from(side: DrivingSide) -> Self {
        match side {
            DrivingSide::Left => NavDrivingSide::Left,
            DrivingSide::Right => NavDrivingSide::Right,
        }
    }
}

/// One lane at a maneuver, as a banner's lane guidance shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct NavLane {
    /// Whether this lane can be used for the maneuver.
    pub active: bool,
    /// The ways the lane's arrows point, such as `left` or `straight`.
    pub directions: Vec<String>,
    /// The arrow to take, of those in an active lane.
    pub active_direction: Option<String>,
}

impl From<LaneInfo> for NavLane {
    fn from(lane: LaneInfo) -> Self {
        Self {
            active: lane.active,
            directions: lane.directions,
            active_direction: lane.active_direction,
        }
    }
}

/// One line of a banner.
#[derive(Clone, Debug, PartialEq)]
pub struct NavInstructionContent {
    pub text: String,
    pub maneuver_type: Option<ManeuverType>,
    pub maneuver_modifier: Option<ManeuverModifier>,
    /// For a roundabout, how far around it to go before leaving, in degrees: 180 leaves
    /// in the direction you came in.
    pub roundabout_exit_degrees: Option<u16>,
    /// The lanes, when the banner has lane guidance.
    pub lanes: Vec<NavLane>,
    /// The numbers (or names, such as `8B`) of the exit to take.
    pub exit_numbers: Vec<String>,
}

impl From<VisualInstructionContent> for NavInstructionContent {
    fn from(c: VisualInstructionContent) -> Self {
        Self {
            text: c.text,
            maneuver_type: c.maneuver_type.map(Into::into),
            maneuver_modifier: c.maneuver_modifier.map(Into::into),
            roundabout_exit_degrees: c.roundabout_exit_degrees,
            lanes: c
                .lane_info
                .unwrap_or_default()
                .into_iter()
                .map(Into::into)
                .collect(),
            exit_numbers: c.exit_numbers,
        }
    }
}

/// A banner for the coming maneuver.
#[derive(Clone, Debug, PartialEq)]
pub struct NavVisualInstruction {
    pub primary: NavInstructionContent,
    pub secondary: Option<NavInstructionContent>,
    /// The line under the banner, such as lane guidance or the maneuver after this one.
    pub sub: Option<NavInstructionContent>,
    /// How far before the maneuver the banner shows, in meters.
    pub trigger_distance_before_maneuver: f64,
}

impl From<VisualInstruction> for NavVisualInstruction {
    fn from(v: VisualInstruction) -> Self {
        Self {
            primary: v.primary_content.into(),
            secondary: v.secondary_content.map(Into::into),
            sub: v.sub_content.map(Into::into),
            trigger_distance_before_maneuver: v.trigger_distance_before_maneuver,
        }
    }
}

/// An announcement for the coming maneuver.
#[derive(Clone, Debug, PartialEq)]
pub struct NavSpokenInstruction {
    pub text: String,
    /// The announcement in SSML, for a speech engine that takes it.
    pub ssml: Option<String>,
    /// What tells this announcement apart from every other on the route, including others
    /// with the same words, so it's spoken once.
    ///
    /// Made when the route is read, so a new route's announcements are new.
    pub utterance_id: String,
    /// How far before the maneuver it's spoken, in meters.
    pub trigger_distance_before_maneuver: f64,
}

impl From<SpokenInstruction> for NavSpokenInstruction {
    fn from(s: SpokenInstruction) -> Self {
        Self {
            text: s.text,
            ssml: s.ssml,
            utterance_id: s.utterance_id.to_string(),
            trigger_distance_before_maneuver: s.trigger_distance_before_maneuver,
        }
    }
}

/// One maneuver and the road after it, with everything navigation shows and says for it.
#[derive(Clone, Debug, PartialEq)]
pub struct NavStep {
    /// The road the step follows.
    pub road_name: Option<String>,
    /// What to do, in words.
    pub instruction: String,
    /// How far this step goes, in meters.
    pub distance: f64,
    /// How long this step takes, in seconds.
    pub duration: f64,
    /// The names or numbers of the exit the step takes.
    pub exits: Vec<String>,
    /// The banners along the step, each shown from its trigger distance.
    pub visual_instructions: Vec<NavVisualInstruction>,
    /// The announcements along the step, each spoken at its trigger distance.
    pub spoken_instructions: Vec<NavSpokenInstruction>,
    /// The step's line, from the maneuver to the next one.
    pub geometry: Vec<DirectionsPoint>,
    /// The index in the route's line where this step's line starts.
    pub geometry_start: u32,
    pub driving_side: Option<NavDrivingSide>,
    /// For a roundabout, the exit to take (1 is the first).
    pub roundabout_exit_number: Option<u32>,
    /// The kind of sign speed limits are posted on where the step is; none if the
    /// router didn't say.
    pub speed_limit_sign: Option<SpeedLimitSign>,
    /// The unit speed limits are posted in where the step is, whatever unit the app
    /// shows distances in; none if the router didn't say.
    pub speed_limit_unit: Option<SpeedLimitUnit>,
}

/// Where in the route's line each step's line starts.
///
/// Each step starts where the one before it ends, so the step lines are the route's line
/// cut at the maneuvers, sharing the cut points. The exception is the arrival step at the
/// end of each leg, whose line is the destination twice over: the route's line has it
/// once, so the arrival step covers nothing.
fn step_starts(route: &Route) -> Vec<usize> {
    let mut starts = Vec::with_capacity(route.steps.len());
    let mut start = 0;
    for step in &route.steps {
        starts.push(start);
        let first = step.geometry.first();
        if step.geometry.iter().any(|point| Some(point) != first) {
            start += step.geometry.len() - 1;
        }
    }
    starts
}

impl NavigableRoute {
    /// The route's steps, with their banners, announcements and lines.
    ///
    /// `#[frb(sync)]`: the route is never changed, so nothing waits on it, and Dart asks for
    /// its steps once per route.
    #[frb(sync)]
    pub fn steps(&self) -> Vec<NavStep> {
        let starts = step_starts(&self.route);
        self.route
            .steps
            .iter()
            .zip(starts)
            .enumerate()
            .map(|(i, (step, start))| nav_step(step, start, self.step_signs(i)))
            .collect()
    }
}

fn nav_step(step: &RouteStep, start: usize, signs: super::directions::StepSigns) -> NavStep {
    let step = step.clone();
    NavStep {
        road_name: step.road_name,
        instruction: step.instruction,
        distance: step.distance,
        duration: step.duration,
        exits: step.exits,
        visual_instructions: step
            .visual_instructions
            .into_iter()
            .map(Into::into)
            .collect(),
        spoken_instructions: step
            .spoken_instructions
            .into_iter()
            .map(Into::into)
            .collect(),
        geometry: step.geometry.into_iter().map(Into::into).collect(),
        geometry_start: start as u32,
        driving_side: step.driving_side.map(Into::into),
        roundabout_exit_number: step.roundabout_exit_number.map(u32::from),
        speed_limit_sign: signs.sign,
        speed_limit_unit: signs.unit,
    }
}

/// What a speed limit is, as a route's annotations say.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpeedLimitKind {
    /// There's a limit, [`NavSpeedLimit::kph`].
    Limited,
    /// There's no limit, as on parts of Germany's autobahns.
    Unlimited,
    /// The map doesn't say.
    Unknown,
}

/// The speed limit where you are.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavSpeedLimit {
    pub kind: SpeedLimitKind,
    /// The limit in km/h, as annotations always give it, even where signs are in mph;
    /// only when [`SpeedLimitKind::Limited`].
    pub kph: Option<f64>,
}

impl NavSpeedLimit {
    const UNKNOWN: Self = Self {
        kind: SpeedLimitKind::Unknown,
        kph: None,
    };

    /// The limit in an annotation's JSON, as Ferrostar gives the stretch you're on
    /// (`TripState::Navigating.annotation_json`): its `maxspeed`, which is
    /// `{"speed": 97, "unit": "km/h"}`, `{"none": true}` or `{"unknown": true}`. Anything
    /// else, a missing annotation or `maxspeed` included, is unknown.
    fn from_annotation(json: Option<&str>) -> Self {
        let Some(annotation) =
            json.and_then(|json| serde_json::from_str::<serde_json::Value>(json).ok())
        else {
            return Self::UNKNOWN;
        };
        let maxspeed = &annotation["maxspeed"];
        if maxspeed["none"] == true {
            return Self {
                kind: SpeedLimitKind::Unlimited,
                kph: None,
            };
        }
        let speed = maxspeed["speed"].as_f64().filter(|speed| *speed > 0.0);
        // Valhalla converts every limit to km/h, and mainline says so; a limit in any
        // other unit would be read wrong, so it isn't read.
        let kph = match maxspeed["unit"].as_str() {
            Some("km/h") | None => speed,
            Some("mph") => speed.map(|mph| mph * 1.609_344),
            Some(_) => None,
        };
        match kph {
            Some(kph) => Self {
                kind: SpeedLimitKind::Limited,
                kph: Some(kph),
            },
            None => Self::UNKNOWN,
        }
    }
}

/// How far there is to go.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct NavProgress {
    /// To the next maneuver, in meters.
    pub distance_to_next_maneuver: f64,
    /// To the next maneuver, in seconds.
    pub duration_to_next_maneuver: f64,
    /// To the destination, in meters.
    pub distance_remaining: f64,
    /// To the destination, in seconds.
    pub duration_remaining: f64,
}

/// Where navigation stands after a fix: what changes as you go, and nothing that doesn't.
#[derive(Clone, Debug, PartialEq)]
pub struct NavUpdate {
    pub status: TripStatus,
    /// The fix as it came; none when idle without one.
    pub location: Option<NavLocation>,
    /// Where navigation put you for the fix, which is what Ferrostar followed the route
    /// with: the fix's matched position on the road, with the road's heading as its course,
    /// or the fix itself where the match was missing or implausible (see [`Self::matched`]).
    /// None when idle without a fix.
    pub effective_location: Option<NavLocation>,
    /// Whether [`Self::effective_location`] is the fix's matched position.
    pub matched: bool,
    /// The fix moved onto the route's line, with its course along the line for driving and
    /// cycling. Only while navigating.
    pub snapped_location: Option<NavLocation>,
    /// The index of the current step in the route's steps; once complete, the number of
    /// steps.
    pub step_index: u32,
    /// The index in the route's whole line of the point at or before the snapped location,
    /// so that the line up to it has been traveled and the line from it is still ahead.
    /// Once complete, the line's last point.
    pub geometry_index: u32,
    pub deviation: NavDeviation,
    /// How far from the current step's line (or, off the route, the route's) the effective
    /// location was, in meters; 0 on the route.
    pub deviation_meters: f64,
    /// Whether the experimental off-route detection judged [`Self::deviation`]: whether
    /// you're off the route came from the probability that you've left it
    /// ([`crate::off_route`]), rather than from how far from the route's line you are.
    ///
    /// True only for an update for a fix, while experimental off-route detection is on for
    /// the session ([`NavigationSession::set_estimate_decides`]) and the route came with
    /// what the device's tiles say of it, which the probability needs. Off the route by
    /// the probability, there's no need to wait and see whether you come back before
    /// asking for a new route, as there is for a distance thrown off by a poor fix.
    pub decided_by_estimate: bool,
    /// The banner to show; none off the route, where its distances would be wrong.
    pub visual_instruction: Option<NavVisualInstruction>,
    /// The announcement due, the same one on every fix until the next is; Dart speaks each
    /// [`NavSpokenInstruction::utterance_id`] once. None off the route.
    pub spoken_instruction: Option<NavSpokenInstruction>,
    /// Only while navigating.
    pub progress: Option<NavProgress>,
    /// The speed limit on the stretch of the route at the snapped location; unknown
    /// unless navigating.
    pub speed_limit: NavSpeedLimit,
}

/// A trip along one route: Ferrostar's controller, and the state it threads through fixes.
struct Trip {
    navigator: Arc<dyn Navigator>,
    route: Route,
    /// [`step_starts`] of the route.
    step_starts: Vec<usize>,
    state: NavState,
}

impl Trip {
    fn new(
        route: &NavigableRoute,
        mode: NavigationMode,
        location: NavLocation,
        fed: Arc<FedLocations>,
    ) -> Self {
        let route = route.route.clone();
        let navigator = create_navigator(route.clone(), mode.config(fed), false);
        let state = navigator.get_initial_state(location.into());
        Self {
            navigator,
            step_starts: step_starts(&route),
            route,
            state,
        }
    }

    fn update(&self) -> NavUpdate {
        let last_point = self.route.geometry.len().saturating_sub(1) as u32;
        match self.state.trip_state() {
            TripState::Idle { user_location } => NavUpdate {
                status: TripStatus::Idle,
                location: user_location.map(Into::into),
                effective_location: user_location.map(Into::into),
                matched: false,
                snapped_location: None,
                step_index: 0,
                geometry_index: 0,
                deviation: NavDeviation::OnRoute,
                deviation_meters: 0.0,
                decided_by_estimate: false,
                visual_instruction: None,
                spoken_instruction: None,
                progress: None,
                speed_limit: NavSpeedLimit::UNKNOWN,
            },
            TripState::Complete { user_location, .. } => NavUpdate {
                status: TripStatus::Complete,
                location: Some(user_location.into()),
                effective_location: Some(user_location.into()),
                matched: false,
                snapped_location: None,
                step_index: self.route.steps.len() as u32,
                geometry_index: last_point,
                deviation: NavDeviation::OnRoute,
                deviation_meters: 0.0,
                decided_by_estimate: false,
                visual_instruction: None,
                spoken_instruction: None,
                progress: None,
                speed_limit: NavSpeedLimit::UNKNOWN,
            },
            TripState::Navigating {
                current_step_geometry_index,
                user_location,
                snapped_user_location,
                remaining_steps,
                progress,
                deviation,
                visual_instruction,
                spoken_instruction,
                annotation_json,
                ..
            } => {
                let step_index = self.route.steps.len() - remaining_steps.len();
                let geometry_index = (self.step_starts[step_index]
                    + current_step_geometry_index.unwrap_or(0) as usize)
                    .min(last_point as usize);
                let (deviation, deviation_meters) = match deviation {
                    RouteDeviation::NoDeviation => (NavDeviation::OnRoute, 0.0),
                    RouteDeviation::Deviation {
                        kind:
                            DeviationKind::OffStepOnRoute {
                                deviation_from_step_line,
                            },
                    } => (NavDeviation::OffStep, deviation_from_step_line),
                    RouteDeviation::Deviation {
                        kind:
                            DeviationKind::CompletelyOffRoute {
                                deviation_from_route_line,
                            },
                    } => (NavDeviation::OffRoute, deviation_from_route_line),
                };
                NavUpdate {
                    status: TripStatus::Navigating,
                    location: Some(user_location.into()),
                    effective_location: Some(user_location.into()),
                    matched: false,
                    snapped_location: Some(snapped_user_location.into()),
                    step_index: step_index as u32,
                    geometry_index: geometry_index as u32,
                    deviation,
                    deviation_meters,
                    decided_by_estimate: false,
                    visual_instruction: visual_instruction.map(Into::into),
                    spoken_instruction: spoken_instruction.map(Into::into),
                    progress: Some(NavProgress {
                        distance_to_next_maneuver: progress.distance_to_next_maneuver,
                        duration_to_next_maneuver: progress.duration_to_next_maneuver,
                        distance_remaining: progress.distance_remaining,
                        duration_remaining: progress.duration_remaining,
                    }),
                    speed_limit: NavSpeedLimit::from_annotation(annotation_json.as_deref()),
                }
            }
        }
    }
}

/// Navigation along a route, fix by fix. Opaque to Dart.
///
/// Calls that change it take `&mut self`, so flutter_rust_bridge's lock on the session runs
/// them one at a time. They aren't `#[frb(sync)]`: a fix is snapped against the remaining
/// route, which on a long trip is thousands of points, so they run on flutter_rust_bridge's
/// worker pool, off the UI thread. Two calls in flight at once may run in either order, so
/// Dart awaits each before making the next.
///
/// Beside Ferrostar's deviation detection, which by default decides when you're off the
/// route by how far from the route's line you are, the session runs the off-route detector
/// ([`crate::off_route`]) on every fix, when the route it follows came with its context
/// from the device's tiles. Its estimate is recorded in the fix's outcome in the session
/// log, so that recorded drives show how it judged them. With experimental off-route
/// detection off, the default, that's all it does: nothing navigation does or says changes
/// with it. With it on ([`Self::set_estimate_decides`]), the estimate alone says whether
/// each fix it judged is off the route ([`MatchAwareDeviation`]), and the update says so
/// ([`NavUpdate::decided_by_estimate`]).
#[frb(opaque)]
pub struct NavigationSession {
    recording: Option<u32>,
    mode: NavigationMode,
    trip: Trip,
    /// What the trip's deviation detector looks up, shared with every trip of the session.
    fed: Arc<FedLocations>,
    selection: MatchSelection,
    /// The latest fix, as it came.
    raw: NavLocation,
    /// Where navigation put you for it, and whether that's its match.
    effective: NavLocation,
    matched: bool,
    /// The off-route detector for the route being followed, made with the route from its
    /// context; none when the route came without one.
    detector: Option<Detector>,
    /// The detector's estimate for the latest fix given to [`Self::update_location`]; none
    /// before the first fix on the route being followed, without a detector, or for a skipped observation.
    estimate: Option<Estimate>,
    estimate_retained: bool,
    /// Whether experimental off-route detection is on: the estimate, where there is one,
    /// says whether each fix is off the route.
    estimate_decides: bool,
    /// [`NavUpdate::decided_by_estimate`] of the latest update.
    decided_by_estimate: bool,
}

impl NavigationSession {
    /// Starts navigating `route` from `location`, traveling by `mode`.
    ///
    /// The start is the fix as it came; matching starts with the next.
    ///
    /// `context` is what the device's tiles say of `route`
    /// ([`super::router::OfflineRouter::route_context`]), if they could say: with it, the
    /// off-route detector estimates each fix beside navigation, for the session log only
    /// (see [`NavigationSession`]). The route and its context come in the same call, so the
    /// detector never judges a fix against a route that isn't the one navigation follows.
    ///
    /// `estimate_decides` turns experimental off-route detection on from the first fix,
    /// as [`Self::set_estimate_decides`] does.
    #[frb(ignore, name = "start_from_rust")]
    pub fn start(
        route: &NavigableRoute,
        mode: NavigationMode,
        location: NavLocation,
        context: Option<RouteContext>,
        estimate_decides: bool,
    ) -> NavigationSession {
        Self::start_recorded(
            route,
            mode,
            location,
            context,
            estimate_decides,
            session_log::generation(),
        )
    }

    /// Starts navigation with the recording captured by Dart before dispatch.
    #[frb(name = "start")]
    pub fn start_recorded(
        route: &NavigableRoute,
        mode: NavigationMode,
        location: NavLocation,
        context: Option<RouteContext>,
        estimate_decides: bool,
        recording: Option<u32>,
    ) -> NavigationSession {
        let fed = Arc::new(FedLocations::default());
        fed.push(location, false);
        let session = Self {
            recording,
            mode,
            trip: Trip::new(route, mode, location, fed.clone()),
            fed,
            selection: MatchSelection::default(),
            raw: location,
            effective: location,
            matched: false,
            detector: detector(route, context.as_ref(), mode),
            estimate: None,
            estimate_retained: false,
            estimate_decides,
            decided_by_estimate: false,
        };
        if let Some(id) = recording {
            log_route(
                id,
                route,
                Reason::Initial,
                location,
                &session.update(),
                context.as_ref(),
            );
        }
        session
    }

    /// The off-route detector's estimate for the latest fix given to
    /// [`Self::update_location`], as recorded in its outcome; none before the first fix on
    /// the route being followed, without route context, or for skipped observations. Not for Dart:
    /// the estimate is only recorded, for replays and the session log to read.
    #[frb(ignore)]
    pub fn off_route_estimate(&self) -> Option<Estimate> {
        self.estimate
    }

    /// Whether the latest update retained detector state without producing evidence.
    #[frb(ignore)]
    pub fn estimate_retained(&self) -> bool {
        self.estimate_retained
    }

    /// Whether to replay this fix under detector control, even when it was skipped.
    #[frb(ignore)]
    pub fn estimate_decides(&self) -> bool {
        self.estimate_decides && self.detector.is_some()
    }

    /// Turns experimental off-route detection on or off, from the next fix on, for this
    /// route and every new one: on, whether a fix is off the route is the off-route
    /// detector's judgement of the probability that you've left it; off, it's how far from
    /// the route's line the fix is, and the detector's estimate is only recorded. Where the
    /// route came without its context, there's no estimate, and the distance decides
    /// either way.
    pub fn set_estimate_decides(&mut self, decides: bool) {
        self.estimate_decides = decides;
    }

    /// The trip's update, with the latest fix as it came, where navigation put you, and
    /// how it was judged off the route or not.
    fn update(&self) -> NavUpdate {
        NavUpdate {
            location: Some(self.raw),
            effective_location: Some(self.effective),
            matched: self.matched,
            decided_by_estimate: self.decided_by_estimate,
            ..self.trip.update()
        }
    }

    /// Where navigation stands now: after [`Self::start`], where it starts.
    ///
    /// `#[frb(sync)]`: it only reads the state, which is quick.
    #[frb(sync)]
    pub fn current(&self) -> NavUpdate {
        self.update()
    }

    /// How the session is traveling.
    #[frb(sync)]
    pub fn mode(&self) -> NavigationMode {
        self.mode
    }

    /// Moves navigation on to `location`: advances the step when its maneuver is done,
    /// finishes the trip on arrival, and says how far off the route you are.
    ///
    /// `matched` is where the fix was matched to a road, with the fixes before it
    /// ([`super::router::OfflineRouter::match_position`]), if it was. Navigation follows
    /// the match unless it's implausible: farther from the fix than [`match_limit`], or,
    /// once a fix was used as it came, than [`MATCH_RETURN`] of it. Then it follows the fix.
    /// What it followed is the update's [`NavUpdate::effective_location`]; off-route
    /// detection holds a match to a much tighter threshold than a fix
    /// ([`MatchAwareDeviation`]), since a match has none of the fix's noise.
    ///
    /// With a detector for the route, the fix as it came and its match, followed or not, are
    /// also given to the off-route detector, once, and its estimate goes into the fix's
    /// outcome in the session log. With experimental off-route detection off, it changes
    /// nothing in the update; on, the estimate says whether the fix is off the route, before
    /// Ferrostar takes it, so that what Ferrostar does off the route (no banner, no step
    /// done by leaving it) follows the estimate too. When the detector controls navigation
    /// and skips the observation, the previous navigation update is returned unchanged.
    pub fn update_location(
        &mut self,
        location: NavLocation,
        matched: Option<MatchedPosition>,
    ) -> NavUpdate {
        self.estimate = self
            .detector
            .as_mut()
            .and_then(|detector| detector.try_update(&observation(location, matched)));
        self.estimate_retained = self.detector.is_some() && self.estimate.is_none();
        // A skipped observation cannot move the reroute origin or turn a shadow
        // estimate into a decision when the switch has just been enabled.
        if !(self.estimate_decides() && self.estimate_retained) {
            let verdict = self
                .estimate
                .filter(|_| self.estimate_decides)
                .map(|estimate| estimate.level == Level::OffRoute);
            let (effective, is_matched) = self.selection.effective(location, matched);
            self.fed.push(effective, is_matched);
            self.raw = location;
            self.effective = effective;
            self.matched = is_matched;
            self.decided_by_estimate = verdict.is_some();
            self.fed.set_verdict(verdict.map(|off| (off, effective)));
            let trip = &mut self.trip;
            trip.state = trip
                .navigator
                .update_user_location(effective.into(), trip.state.clone());
            // Only this fix's: a new route's start is judged by the distance, as it has no
            // estimate.
            self.fed.set_verdict(None);
        }
        let update = self.update();
        if let Some(id) = self.recording {
            session_log::append_for(
                id,
                session_log::outcome(location, matched, &update, Some(self)),
            );
        }
        update
    }

    /// Skips to the next step, or finishes the trip from the last, whatever the fixes say:
    /// for when they can't be trusted, as in a tunnel. Whether you're off the route stays
    /// as the latest fix left it, and so does how that was judged.
    pub fn advance(&mut self) -> NavUpdate {
        let trip = &mut self.trip;
        trip.state = trip.navigator.advance_to_next_step(trip.state.clone());
        self.update()
    }

    /// Where a new route would start from now: the latest fix's matched position, with the
    /// road's heading as its course and [`REROUTE_MATCHED_ACCURACY`], or the fix as it came
    /// where it wasn't matched.
    #[frb(sync)]
    pub fn reroute_origin(&self) -> NavLocation {
        if self.matched {
            NavLocation {
                horizontal_accuracy: REROUTE_MATCHED_ACCURACY,
                ..self.effective
            }
        } else {
            self.raw
        }
    }

    /// The request for a new route from [`Self::reroute_origin`] through the stops not yet
    /// passed, for when the session is off the route. The origin's course, if it has one,
    /// goes in as the start's heading, so the new route doesn't begin with a U-turn.
    ///
    /// Errs once the trip is over, when there's nowhere left to go.
    #[frb(sync)]
    pub fn reroute_request(
        &self,
        adapter: &DirectionsAdapter,
    ) -> Result<DirectionsRequest, DirectionsError> {
        let TripState::Navigating {
            remaining_waypoints,
            ..
        } = self.trip.state.trip_state()
        else {
            return Err(DirectionsError::failed("the trip is over"));
        };
        adapter.request_through(self.reroute_origin().into(), remaining_waypoints)
    }

    /// Navigates `route` instead, from `location` as it came, traveling the same way: for a
    /// new route after leaving the old one. Matching carries on with the next fix.
    ///
    /// `context` is the new route's, as for [`Self::start`]: the old route's detector goes,
    /// and a new one starts afresh with the new route if it came with its context.
    /// Experimental off-route detection stays on or off as it was.
    pub fn replace_route(
        &mut self,
        route: &NavigableRoute,
        location: NavLocation,
        context: Option<RouteContext>,
    ) -> NavUpdate {
        self.fed.push(location, false);
        self.raw = location;
        self.effective = location;
        self.matched = false;
        self.trip = Trip::new(route, self.mode, location, self.fed.clone());
        self.detector = detector(route, context.as_ref(), self.mode);
        self.estimate = None;
        self.estimate_retained = false;
        self.decided_by_estimate = false;
        let update = self.update();
        if let Some(id) = self.recording {
            log_route(
                id,
                route,
                Reason::Reroute,
                location,
                &update,
                context.as_ref(),
            );
        }
        update
    }
}

/// The off-route detector for `route`, traveled by `mode`, if it came with its `context`.
fn detector(
    route: &NavigableRoute,
    context: Option<&RouteContext>,
    mode: NavigationMode,
) -> Option<Detector> {
    Detector::new(&route.route.geometry, context?, mode)
}

/// What the off-route detector is told of a fix: the fix as it came, and where the matcher
/// put it, whether or not navigation followed the match.
fn observation(location: NavLocation, matched: Option<MatchedPosition>) -> Observation {
    Observation {
        lat: location.lat,
        lng: location.lng,
        horizontal_accuracy: location.horizontal_accuracy,
        course: location.course,
        speed: location.speed,
        timestamp_ms: location.timestamp_ms,
        matched: matched.map(|m| off_route::Matched {
            lat: m.lat,
            lng: m.lng,
            edge: m.edge_id,
        }),
    }
}

/// Records in the session log, if one is being recorded, that navigation now follows
/// `route`, whether the route came with its `context` (so a reader knows why a route's
/// fixes have no off-route estimates), and `update`, what it made of `location`, the fix it
/// starts from.
///
/// The route is serialized only when it will be recorded, and before anything is locked:
/// a long one is megabytes of JSON. Navigation runs on the bridge's worker threads, never
/// the UI thread, so the time that takes holds up nothing on screen.
fn log_route(
    id: u32,
    route: &NavigableRoute,
    reason: Reason,
    location: NavLocation,
    update: &NavUpdate,
    context: Option<&RouteContext>,
) {
    if session_log::generation() != Some(id) {
        return;
    }
    session_log::append_for(
        id,
        proto::record::Payload::Route(proto::Route {
            fix_id: location.fix_id,
            reason: reason as i32,
            navigable: route.to_log_json(),
        }),
    );
    session_log::text(Some(id), text_log::Level::Info, || match context {
        Some(context) => format!("route context: {} edges", context.edge_count()),
        None => "route context: none".to_owned(),
    });
    session_log::append_for(id, session_log::outcome(location, None, update, None));
}

/// Which side of the route a simulation's fixes are set off to.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SimulationBias {
    /// On the line.
    None,
    Left,
    Right,
    /// To one side, chosen at random once for the whole simulation.
    Random,
}

/// Why a simulation couldn't be made.
#[derive(Clone, Debug, PartialEq)]
pub struct SimulationError {
    /// A description for logs.
    pub message: String,
}

/// Fixes along a route, as if driving it, for development and tests. Opaque to Dart.
#[frb(opaque)]
pub struct LocationSimulation {
    state: LocationSimulationState,
    finished: bool,
}

impl LocationSimulation {
    /// Fixes along `route`'s line, at most `resample_distance` meters apart if it's given
    /// (otherwise at the line's points), set off `bias_meters` to the side `bias` says.
    ///
    /// `#[frb(sync)]`, as is each step: a simulation is for development, and resampling even
    /// a long route takes a few milliseconds.
    #[frb(sync)]
    pub fn new(
        route: &NavigableRoute,
        resample_distance: Option<f64>,
        bias: SimulationBias,
        bias_meters: f64,
    ) -> Result<LocationSimulation, SimulationError> {
        let bias = match bias {
            SimulationBias::None => LocationBias::None,
            SimulationBias::Left => LocationBias::Left(bias_meters),
            SimulationBias::Right => LocationBias::Right(bias_meters),
            SimulationBias::Random => LocationBias::Random(bias_meters),
        };
        // Ferrostar resamples the line after its first point, leaving the first segment,
        // however long, as one jump; starting from the first point twice resamples it too.
        let line = &route.route.geometry;
        let from_start: Vec<_> = line.first().into_iter().chain(line).copied().collect();
        let start = location_simulation_from_coordinates(&from_start, resample_distance, bias)
            .map_err(|error| SimulationError {
                message: error.to_string(),
            })?;
        // The first point again, now with its course toward the next.
        Ok(Self {
            state: advance_location_simulation(&start),
            finished: false,
        })
    }

    /// The fix the simulation is at: at first, the start of the route.
    #[frb(sync)]
    pub fn current(&self) -> NavLocation {
        self.state.current_location.into()
    }

    /// The next fix along the route, or the last one again once [`Self::is_finished`].
    #[frb(sync)]
    pub fn advance(&mut self) -> NavLocation {
        let next = advance_location_simulation(&self.state);
        // At the end, Ferrostar gives back the same state.
        self.finished = next == self.state;
        self.state = next;
        self.current()
    }

    /// Whether the simulation has reached the end of the route.
    #[frb(sync)]
    pub fn is_finished(&self) -> bool {
        self.finished
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::directions::DistanceUnits;
    use crate::api::matching::MatchKind;
    use std::path::PathBuf;
    use std::time::SystemTime;

    /// The route in a capture of mainline Valhalla's OSRM-format answer to Ferrostar's
    /// request, which Valinor's router gives byte for byte (`valinor-router`'s
    /// `capture_tests`).
    fn capture(name: &str, costing: &str) -> NavigableRoute {
        capture_in(name, costing, "pt-PT")
    }

    /// [`capture`], read as if asked for in `language`.
    fn capture_in(name: &str, costing: &str, language: &str) -> NavigableRoute {
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../valinor/valinor-tyr/fixtures/captures/andorra")
            .join(name)
            .join("osrm/response.json");
        let response: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let body = serde_json::to_vec(&response["body"]).unwrap();
        adapter_in(costing, language)
            .parse(body)
            .unwrap()
            .swap_remove(0)
            .navigable
    }

    fn adapter(costing: &str) -> DirectionsAdapter {
        adapter_in(costing, "pt-PT")
    }

    fn adapter_in(costing: &str, language: &str) -> DirectionsAdapter {
        DirectionsAdapter::valhalla(
            "http://router/route".into(),
            costing.into(),
            0,
            language.into(),
            DistanceUnits::Miles,
            false,
        )
        .unwrap()
    }

    fn now_ms() -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_millis() as i64
    }

    /// A good fix at `lat`, `lng`, heading `course`.
    fn fix(lat: f64, lng: f64, course: Option<f64>) -> NavLocation {
        NavLocation {
            lat,
            lng,
            horizontal_accuracy: 5.0,
            course,
            course_accuracy: course.map(|_| 10.0),
            speed: Some(10.0),
            speed_accuracy: None,
            fix_id: None,
            timestamp_ms: now_ms(),
        }
    }

    /// Every update of a simulated trip along `route`, fixes 5 m apart on the line.
    fn simulate(route: &NavigableRoute, mode: NavigationMode) -> Vec<NavUpdate> {
        let mut simulation =
            LocationSimulation::new(route, Some(5.0), SimulationBias::None, 0.0).unwrap();
        let mut session = NavigationSession::start(route, mode, simulation.current(), None, false);
        let mut updates = vec![session.current()];
        while !simulation.is_finished() {
            let next = simulation.advance();
            updates.push(session.update_location(next, None));
        }
        updates
    }

    const TRIPS: [(&str, &str, NavigationMode); 5] = [
        ("ferrostar_auto", "auto", NavigationMode::Driving),
        ("ferrostar_auto_via", "auto", NavigationMode::Driving),
        ("ferrostar_roundabout", "auto", NavigationMode::Driving),
        ("ferrostar_bicycle", "bicycle", NavigationMode::Cycling),
        (
            "ferrostar_pedestrian_german_miles",
            "pedestrian",
            NavigationMode::Walking,
        ),
    ];

    /// Meters from `p` to the segment from `a` to `b`, on a plane tangent at `p`, which is
    /// close enough over a segment's length.
    fn meters_to_segment(p: DirectionsPoint, a: DirectionsPoint, b: DirectionsPoint) -> f64 {
        let scale = 111_320.0;
        let cos = p.lat.to_radians().cos();
        let xy = |q: DirectionsPoint| ((q.lng - p.lng) * cos * scale, (q.lat - p.lat) * scale);
        let ((ax, ay), (bx, by)) = (xy(a), xy(b));
        let (dx, dy) = (bx - ax, by - ay);
        let length2 = dx * dx + dy * dy;
        let t = if length2 == 0.0 {
            0.0
        } else {
            (-(ax * dx + ay * dy) / length2).clamp(0.0, 1.0)
        };
        (ax + t * dx).hypot(ay + t * dy)
    }

    #[test]
    fn the_step_lines_are_the_route_line_cut_at_each_maneuver() {
        let mut cases: Vec<_> = TRIPS
            .iter()
            .map(|(name, costing, _)| (*name, *costing))
            .collect();
        // Two legs, so an arrival in the middle.
        cases.push(("auto_three_legs", "auto"));
        for (name, costing) in cases {
            let route = capture(name, costing);
            let line = &route.route.geometry;
            let steps = route.steps();
            assert_eq!(steps[0].geometry_start, 0, "{name}");
            for (i, step) in steps.iter().enumerate() {
                let start = step.geometry_start as usize;
                let points: Vec<_> = step.geometry.iter().map(|p| (p.lat, p.lng)).collect();
                if points.iter().all(|p| *p == points[0]) {
                    // An arrival: the end of its leg, once in the route's line.
                    assert_eq!((line[start].lat, line[start].lng), points[0], "{name} {i}");
                } else {
                    let along: Vec<_> = line[start..start + points.len()]
                        .iter()
                        .map(|p| (p.lat, p.lng))
                        .collect();
                    assert_eq!(along, points, "{name} step {i}");
                }
            }
            let last = steps.last().unwrap();
            assert_eq!(
                last.geometry_start as usize,
                line.len() - 1,
                "{name}: the arrival is at the line's end"
            );
        }
    }

    #[test]
    fn a_simulated_trip_arrives_with_steps_only_going_forward() {
        for (name, costing, mode) in TRIPS {
            let route = capture(name, costing);
            let line = &route.route.geometry;
            let steps = route.route.steps.len() as u32;
            let updates = simulate(&route, mode);

            let complete = updates
                .iter()
                .position(|u| u.status == TripStatus::Complete)
                .unwrap_or_else(|| panic!("{name} never arrives"));
            assert!(
                updates[complete..]
                    .iter()
                    .all(|u| u.status == TripStatus::Complete && u.step_index == steps),
                "{name} stays arrived"
            );
            assert!(
                updates[..complete]
                    .iter()
                    .all(|u| u.status == TripStatus::Navigating)
            );

            let mut visited = vec![false; steps as usize];
            for pair in updates.windows(2) {
                assert!(pair[0].step_index <= pair[1].step_index, "{name}");
                // The line's index can step back: where a step turns sharply back,
                // fixes past the turn are still within the exit distance of the step
                // before, and snap back along it until they leave it.
            }
            for update in &updates[..complete] {
                visited[update.step_index as usize] = true;
                assert_eq!(update.deviation, NavDeviation::OnRoute, "{name}");
                // Valhalla gives the arrival no banner.
                let banners = &route.route.steps[update.step_index as usize].visual_instructions;
                assert_eq!(
                    update.visual_instruction.is_some(),
                    !banners.is_empty(),
                    "{name}"
                );
                // The snapped fix is on the segment the index starts.
                let i = update.geometry_index as usize;
                let snapped = update.snapped_location.unwrap();
                let at = DirectionsPoint {
                    lat: snapped.lat,
                    lng: snapped.lng,
                };
                let next = line[(i + 1).min(line.len() - 1)];
                let off = meters_to_segment(at, line[i].into(), next.into());
                assert!(off < 0.5, "{name}: {off} m from segment {i}");
            }
            assert_eq!(
                updates[complete - 1].geometry_index as usize,
                line.len() - 1,
                "{name} reaches the end of the line"
            );
            // Fixes every 5 m see every step, however short.
            let missed: Vec<_> = (0..steps as usize).filter(|&i| !visited[i]).collect();
            assert!(missed.is_empty(), "{name} skips steps {missed:?}");
        }
    }

    #[test]
    fn every_announcement_is_due_once_in_order() {
        for (name, costing, mode) in TRIPS {
            let route = capture(name, costing);
            let expected: Vec<String> = route
                .steps()
                .into_iter()
                .flat_map(|step| step.spoken_instructions)
                .map(|spoken| spoken.utterance_id)
                .collect();
            assert!(!expected.is_empty(), "{name} has announcements");
            let mut said: Vec<String> = Vec::new();
            for update in simulate(&route, mode) {
                if let Some(spoken) = update.spoken_instruction
                    && said.last() != Some(&spoken.utterance_id)
                {
                    said.push(spoken.utterance_id);
                }
            }
            assert_eq!(said, expected, "{name}");
        }
    }

    #[test]
    fn announcements_have_text_and_ids_unique_to_the_route() {
        let route = capture("ferrostar_pedestrian_german_miles", "pedestrian");
        let spoken: Vec<_> = route
            .steps()
            .into_iter()
            .flat_map(|step| step.spoken_instructions)
            .collect();
        let mut ids: Vec<_> = spoken.iter().map(|s| s.utterance_id.clone()).collect();
        ids.sort();
        ids.dedup();
        assert_eq!(ids.len(), spoken.len());
        assert!(spoken.iter().all(|s| {
            !s.text.is_empty()
                && s.ssml
                    .as_deref()
                    .is_some_and(|ssml| ssml.starts_with("<speak>"))
        }));
    }

    #[test]
    fn a_fix_far_from_the_route_is_off_it() {
        let route = capture("ferrostar_auto", "auto");
        let start = route.route.geometry[0];
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            fix(start.lat, start.lng, None),
            None,
            false,
        );
        assert_eq!(session.current().deviation, NavDeviation::OnRoute);

        // A kilometer south of the start, where the route doesn't go. Ferrostar checks the
        // fix before the one it's given, so it takes a second to tell.
        let away = fix(start.lat - 0.01, start.lng, None);
        session.update_location(away, None);
        let update = session.update_location(away, None);
        assert_eq!(update.status, TripStatus::Navigating);
        assert_eq!(update.deviation, NavDeviation::OffRoute);
        assert!(
            update.deviation_meters > 1000.0,
            "{}",
            update.deviation_meters
        );
        assert_eq!(update.visual_instruction, None);
        assert_eq!(update.spoken_instruction, None);

        // A fix that may be that far off by its own account says nothing either way.
        let mut vague = away;
        vague.horizontal_accuracy = 100.0;
        session.update_location(vague, None);
        assert_eq!(
            session.update_location(vague, None).deviation,
            NavDeviation::OnRoute
        );
    }

    #[test]
    fn a_reroute_goes_from_the_fix_with_its_heading_through_the_stops_left() {
        let route = capture("ferrostar_auto_via", "auto");
        let waypoints = route.route.waypoints.clone();
        let adapter = adapter("auto");
        let locations = |request: DirectionsRequest| -> Vec<serde_json::Value> {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            assert_eq!(body["language"], "pt-PT");
            assert_eq!(body["units"], "miles");
            // Departing now, with alternates' search, as a first route asks.
            assert_eq!(body["date_time"], serde_json::json!({ "type": 0 }));
            assert_eq!(body["prioritize_bidirectional"], true);
            body["locations"].as_array().unwrap().clone()
        };

        let start = route.route.geometry[0];
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            fix(start.lat, start.lng, None),
            None,
            false,
        );
        let here = fix(42.51, 1.52, Some(271.6));
        session.update_location(here, None);
        let before = locations(session.reroute_request(&adapter).unwrap());
        assert_eq!(before.len(), 3);
        assert_eq!(before[0]["lat"], 42.51);
        assert_eq!(before[0]["heading"], 272);
        assert_eq!(before[1]["lat"], waypoints[1].coordinate.lat);
        assert_eq!(before[1]["type"], "via");
        assert_eq!(before[2]["lon"], waypoints[2].coordinate.lng);
        assert_eq!(before[2]["type"], "break");

        // Past the stop, only the destination is left.
        let mut simulation =
            LocationSimulation::new(&route, Some(5.0), SimulationBias::None, 0.0).unwrap();
        let via = waypoints[1].coordinate;
        loop {
            let next = simulation.advance();
            session.update_location(next, None);
            if (next.lat - via.lat).abs() < 1e-6 && (next.lng - via.lng).abs() < 1e-6 {
                break;
            }
        }
        for _ in 0..20 {
            session.update_location(simulation.advance(), None);
        }
        session.update_location(fix(42.55, 1.52, None), None);
        let after = locations(session.reroute_request(&adapter).unwrap());
        assert_eq!(after.len(), 2);
        assert_eq!(after[0].get("heading"), None);
        assert_eq!(after[1]["lat"], waypoints[2].coordinate.lat);

        // Once there, there's nowhere to reroute to.
        while !simulation.is_finished() {
            session.update_location(simulation.advance(), None);
        }
        assert_eq!(session.current().status, TripStatus::Complete);
        assert!(session.reroute_request(&adapter).is_err());
    }

    #[test]
    fn a_new_route_starts_over_traveling_the_same_way() {
        let route = capture("ferrostar_pedestrian_german_miles", "pedestrian");
        let start = route.route.geometry[0];
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Walking,
            fix(start.lat, start.lng, None),
            None,
            false,
        );
        session.advance();
        assert_eq!(session.advance().step_index, 2);
        let update = session.replace_route(&route, fix(start.lat, start.lng, None), None);
        assert_eq!(update.step_index, 0);
        assert_eq!(update.status, TripStatus::Navigating);
        assert_eq!(session.mode(), NavigationMode::Walking);
    }

    #[test]
    fn skipping_every_step_arrives() {
        let route = capture("ferrostar_roundabout", "auto");
        let start = route.route.geometry[0];
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            fix(start.lat, start.lng, None),
            None,
            false,
        );
        let steps = route.route.steps.len() as u32;
        for i in 1..steps {
            assert_eq!(session.advance().step_index, i);
        }
        let done = session.advance();
        assert_eq!(done.status, TripStatus::Complete);
        assert_eq!(done.step_index, steps);
        assert_eq!(done.geometry_index as usize, route.route.geometry.len() - 1);
    }

    #[test]
    fn a_route_is_spoken_in_the_language_its_adapter_resolved() {
        // The captures' adapter asks for pt-PT, which Valhalla has.
        assert_eq!(capture("ferrostar_auto", "auto").language(), "pt-PT");
        // Valhalla has no de-AT, so the request asks for de-DE, and the route says so.
        let path = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join(
            "../../valinor/valinor-tyr/fixtures/captures/andorra/ferrostar_auto/osrm/response.json",
        );
        let response: serde_json::Value =
            serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap();
        let austrian = DirectionsAdapter::valhalla(
            "http://router/route".into(),
            "auto".into(),
            0,
            "de-AT".into(),
            DistanceUnits::Kilometers,
            false,
        )
        .unwrap();
        let routes = austrian
            .parse(serde_json::to_vec(&response["body"]).unwrap())
            .unwrap();
        assert_eq!(routes[0].navigable.language(), "de-DE");
    }

    #[test]
    fn banners_carry_maneuvers_and_roundabout_exits() {
        let route = capture("ferrostar_roundabout", "auto");
        let banners: Vec<_> = route
            .steps()
            .into_iter()
            .flat_map(|step| step.visual_instructions)
            .collect();
        let roundabout = banners
            .iter()
            .find(|b| b.primary.maneuver_type == Some(ManeuverType::Roundabout))
            .expect("a roundabout banner");
        assert!(roundabout.primary.roundabout_exit_degrees.is_some());
        assert!(
            banners
                .iter()
                .any(|b| b.primary.maneuver_type == Some(ManeuverType::Arrive))
        );
    }

    #[test]
    fn a_speed_limit_is_read_from_the_annotation() {
        let limit = |json: Option<&str>| NavSpeedLimit::from_annotation(json);
        let limited = |kph: f64| NavSpeedLimit {
            kind: SpeedLimitKind::Limited,
            kph: Some(kph),
        };
        // A number, in km/h as annotations always are.
        assert_eq!(
            limit(Some(
                r#"{"maxspeed":{"speed":97,"unit":"km/h"},"speed":26.4,"distance":12.1}"#
            )),
            limited(97.0)
        );
        // Without a unit, km/h; in mph, converted, should a router give one.
        assert_eq!(limit(Some(r#"{"maxspeed":{"speed":50}}"#)), limited(50.0));
        assert_eq!(
            limit(Some(r#"{"maxspeed":{"speed":60,"unit":"mph"}}"#)),
            limited(60.0 * 1.609_344)
        );
        // No limit.
        assert_eq!(
            limit(Some(r#"{"maxspeed":{"none":true}}"#)),
            NavSpeedLimit {
                kind: SpeedLimitKind::Unlimited,
                kph: None,
            }
        );
        // Unknown, said or not.
        for json in [
            Some(r#"{"maxspeed":{"unknown":true}}"#),
            Some(r#"{"speed":26.4}"#),
            Some(r#"{"maxspeed":{"speed":0,"unit":"km/h"}}"#),
            Some(r#"{"maxspeed":{"speed":50,"unit":"knots"}}"#),
            Some("{}"),
            Some("not json"),
            None,
        ] {
            assert_eq!(limit(json), NavSpeedLimit::UNKNOWN, "{json:?}");
        }
    }

    #[test]
    fn a_trip_has_the_speed_limit_of_where_it_is() {
        let route = capture("ferrostar_auto", "auto");
        let updates = simulate(&route, NavigationMode::Driving);
        let limits: Vec<_> = updates
            .iter()
            .filter(|update| update.status == TripStatus::Navigating)
            .map(|update| update.speed_limit)
            .collect();
        // The capture's streets are 50 km/h, or have no limit in the map.
        assert!(limits.contains(&NavSpeedLimit {
            kind: SpeedLimitKind::Limited,
            kph: Some(50.0),
        }));
        assert!(limits.contains(&NavSpeedLimit::UNKNOWN));
        let complete = updates.last().unwrap();
        assert_eq!(complete.status, TripStatus::Complete);
        assert_eq!(complete.speed_limit, NavSpeedLimit::UNKNOWN);
    }

    #[test]
    fn steps_say_how_speed_limits_are_signed() {
        for (name, costing, _) in TRIPS {
            for step in capture(name, costing).steps() {
                // Andorra's are on Vienna signs, in km/h.
                assert_eq!(
                    step.speed_limit_sign,
                    Some(SpeedLimitSign::Vienna),
                    "{name}"
                );
                assert_eq!(
                    step.speed_limit_unit,
                    Some(SpeedLimitUnit::KilometersPerHour),
                    "{name}"
                );
            }
        }
    }

    #[test]
    fn a_location_keeps_its_fields_through_ferrostar() {
        let location = NavLocation {
            lat: 47.6,
            lng: -122.3,
            horizontal_accuracy: 4.5,
            course: Some(359.6),
            course_accuracy: Some(12.4),
            speed: Some(13.2),
            speed_accuracy: Some(0.5),
            fix_id: None,
            timestamp_ms: 1_763_000_000_123,
        };
        let back = NavLocation::from(UserLocation::from(location));
        assert_eq!(
            back,
            NavLocation {
                course: Some(0.0),
                course_accuracy: Some(12.0),
                ..location
            }
        );
        let bare = NavLocation {
            course: None,
            speed: None,
            ..location
        };
        let back = NavLocation::from(UserLocation::from(bare));
        assert_eq!(back.course_accuracy, None);
        assert_eq!(back.speed_accuracy, None);
    }

    /// A trip whose fixes stop short of a maneuver and start again past it, beyond the
    /// entry distance of the step's end, moves on to the step it's on, rather than waiting
    /// for one it never came near the end of: as with a gap in the fixes, or a match held at
    /// a roundabout's entrance while the car goes around it and up the next street.
    #[test]
    fn a_trip_moves_on_from_steps_its_fixes_went_past() {
        for (name, costing, mode) in TRIPS {
            let route = capture(name, costing);
            let steps = &route.route.steps;
            let entry = match mode {
                NavigationMode::Driving => DRIVING_ENTRY,
                NavigationMode::Cycling => CYCLING_ENTRY,
                NavigationMode::Walking => WALKING_ENTRY,
            };
            let gap = f64::from(entry) + 10.0;
            let (_, raw, _) = mode.deviation();
            // The steps whose ends the fixes skip: not the last two, which finish on
            // arrival's condition instead, and only where the fixes along the step after
            // get past the unmatched deviation from this one, before which Ferrostar can't
            // say they're on a later step.
            let skips =
                |k: usize| k > 0 && k + 2 < steps.len() && steps[k + 1].distance > raw + gap;
            let mut simulation =
                LocationSimulation::new(&route, Some(5.0), SimulationBias::None, 0.0).unwrap();
            let mut session =
                NavigationSession::start(&route, mode, simulation.current(), None, false);
            let mut last = session.current();
            let mut skipped = std::collections::BTreeSet::new();
            while !simulation.is_finished() {
                let next = simulation.advance();
                let k = last.step_index as usize;
                if skips(k) {
                    let end = steps[k].geometry.last().unwrap();
                    if meters_between(next.lat, next.lng, end.lat, end.lng) < gap {
                        skipped.insert(k);
                        continue;
                    }
                }
                let update = session.update_location(next, None);
                assert!(update.step_index >= last.step_index, "{name}");
                last = update;
            }
            assert!(!skipped.is_empty(), "{name}");
            assert_eq!(
                last.status,
                TripStatus::Complete,
                "{name}: stuck on step {} after skipping the ends of {skipped:?}",
                last.step_index
            );
        }
    }

    #[test]
    fn a_simulation_ends_at_the_destination() {
        let route = capture("ferrostar_roundabout", "auto");
        let mut simulation =
            LocationSimulation::new(&route, Some(10.0), SimulationBias::Left, 3.0).unwrap();
        assert!(!simulation.is_finished());
        let mut count = 0;
        let mut last = simulation.current();
        while !simulation.is_finished() {
            last = simulation.advance();
            count += 1;
        }
        // A fix at each of the line's points, and more so that none are over 10 m apart.
        let points = route.route.geometry.len() as f64;
        let resampled = route.route.distance / 10.0;
        assert!(
            (count as f64) >= resampled && (count as f64) <= points + resampled,
            "{count} fixes for {} m",
            route.route.distance
        );
        let end = *route.route.geometry.last().unwrap();
        assert!((last.lat - end.lat).abs() < 1e-4 && (last.lng - end.lng).abs() < 1e-4);
        assert!(last.course.is_some());
        assert_eq!(simulation.advance(), last);
    }
    #[test]
    fn a_match_may_be_30_m_or_twice_the_fixs_accuracy_from_it() {
        assert_eq!(match_limit(0.0), 30.0);
        assert_eq!(match_limit(5.0), 30.0);
        assert_eq!(match_limit(15.0), 30.0);
        assert_eq!(match_limit(20.0), 40.0);
        assert_eq!(match_limit(100.0), 200.0);
    }

    /// `meters` north of `at`.
    fn north(at: NavLocation, meters: f64) -> (f64, f64) {
        (at.lat + meters / 111_195.0, at.lng)
    }

    fn matched_at((lat, lng): (f64, f64), heading: Option<f64>) -> MatchedPosition {
        MatchedPosition {
            lat,
            lng,
            kind: MatchKind::Matched,
            heading,
            edge_id: None,
            distance_along_edge: None,
        }
    }

    #[test]
    fn once_on_the_fix_a_match_must_come_within_70_percent_of_the_limit() {
        let raw = fix(47.6, -122.3, Some(10.0));
        let mut selection = MatchSelection::default();
        let near = |m| Some(matched_at(north(raw, m), Some(90.0)));

        // 25 m is within 30 m: the match, with the road's heading.
        let (at, matched) = selection.effective(raw, near(25.0));
        assert!(matched);
        assert_eq!((at.lat, at.lng), north(raw, 25.0));
        assert_eq!(at.course, Some(90.0));
        assert_eq!(at.course_accuracy, None);
        assert_eq!(at.horizontal_accuracy, raw.horizontal_accuracy);
        assert_eq!(at.timestamp_ms, raw.timestamp_ms);

        // 35 m isn't: the fix, with its own course.
        assert_eq!(selection.effective(raw, near(35.0)), (raw, false));
        // Nor, now, is 25 m, past 21 m (70% of 30 m).
        assert_eq!(selection.effective(raw, near(25.0)), (raw, false));
        // No match at all is the fix too.
        assert_eq!(selection.effective(raw, None), (raw, false));
        // 20 m is back on the match, and then 25 m is again.
        assert!(selection.effective(raw, near(20.0)).1);
        assert!(selection.effective(raw, near(25.0)).1);

        // A match with no heading keeps the fix's course.
        let (at, _) = selection.effective(raw, Some(matched_at(north(raw, 1.0), None)));
        assert_eq!(at.course, raw.course);
        assert_eq!(at.course_accuracy, raw.course_accuracy);

        // A poor fix allows more: 2 × 25 m.
        let poor = NavLocation {
            horizontal_accuracy: 25.0,
            ..raw
        };
        assert!(selection.effective(poor, near(45.0)).1);
        assert!(!selection.effective(poor, near(55.0)).1);
        assert!(!selection.effective(poor, near(40.0)).1);
        assert!(selection.effective(poor, near(30.0)).1);
    }

    /// A fix `meters` to the left of the middle of the longest segment of `route`'s line, as
    /// accurate as `accuracy` says, and the session on that segment's step.
    fn beside_longest_segment(
        route: &NavigableRoute,
        mode: NavigationMode,
        meters: f64,
        accuracy: f64,
    ) -> (NavigationSession, NavLocation) {
        let length = |p: &ferrostar::models::GeographicCoordinate,
                      q: &ferrostar::models::GeographicCoordinate| {
            meters_between(p.lat, p.lng, q.lat, q.lng)
        };
        let (step, a, b) = route
            .route
            .steps
            .iter()
            .enumerate()
            .flat_map(|(i, step)| step.geometry.windows(2).map(move |w| (i, w[0], w[1])))
            .max_by(|(_, a, b), (_, c, d)| length(a, b).total_cmp(&length(c, d)))
            .unwrap();
        let (lat, lng) = ((a.lat + b.lat) / 2.0, (a.lng + b.lng) / 2.0);
        // On a plane tangent there: east and north, in meters.
        let cos = lat.to_radians().cos();
        let (dx, dy) = (
            (b.lng - a.lng) * cos * 111_195.0,
            (b.lat - a.lat) * 111_195.0,
        );
        let along = dx.hypot(dy);
        // Left of the direction of travel.
        let (ox, oy) = (-dy / along * meters, dx / along * meters);
        let mut at = fix(lat + oy / 111_195.0, lng + ox / (cos * 111_195.0), None);
        at.horizontal_accuracy = accuracy;
        let mut session = NavigationSession::start(route, mode, fix(lat, lng, None), None, false);
        for _ in 0..step {
            session.advance();
        }
        assert_eq!(session.current().step_index as usize, step);
        (session, at)
    }

    /// What the session says of `at`, fed twice (since Ferrostar checks the fix before),
    /// matched where it is or as it came.
    fn deviation_at(
        route: &NavigableRoute,
        mode: NavigationMode,
        meters: f64,
        accuracy: f64,
        matched: bool,
    ) -> NavDeviation {
        let (mut session, at) = beside_longest_segment(route, mode, meters, accuracy);
        let matched = matched.then(|| matched_at((at.lat, at.lng), None));
        session.update_location(at, matched);
        let update = session.update_location(at, matched);
        assert_eq!(update.matched, matched.is_some());
        assert_eq!(update.location, Some(at));
        update.deviation
    }

    #[test]
    fn a_match_on_a_parallel_road_is_off_the_route_where_a_fix_as_far_off_is_not() {
        let route = capture("ferrostar_auto", "auto");
        let mode = NavigationMode::Driving;
        // A road 15 m beside the route.
        assert_eq!(
            deviation_at(&route, mode, 15.0, 5.0, true),
            NavDeviation::OffRoute
        );
        // A fix 15 m off is the noise of a fix.
        assert_eq!(
            deviation_at(&route, mode, 15.0, 5.0, false),
            NavDeviation::OnRoute
        );
    }

    #[test]
    fn matched_and_raw_thresholds_for_each_way_of_traveling() {
        for (name, costing, mode, matched, raw) in [
            (
                "ferrostar_auto",
                "auto",
                NavigationMode::Driving,
                10.0,
                50.0,
            ),
            (
                "ferrostar_bicycle",
                "bicycle",
                NavigationMode::Cycling,
                10.0,
                40.0,
            ),
            (
                "ferrostar_pedestrian_german_miles",
                "pedestrian",
                NavigationMode::Walking,
                20.0,
                30.0,
            ),
        ] {
            let route = capture(name, costing);
            let off = |meters, is_matched| {
                deviation_at(&route, mode, meters, 5.0, is_matched) == NavDeviation::OffRoute
            };
            assert!(!off(matched - 3.0, true), "{name}");
            assert!(off(matched + 3.0, true), "{name}");
            assert!(!off(raw - 3.0, false), "{name}");
            assert!(off(raw + 3.0, false), "{name}");
        }
    }

    #[test]
    fn a_fix_too_poor_to_say_is_never_off_the_route_matched_or_not() {
        for (name, costing, mode, gate) in [
            ("ferrostar_auto", "auto", NavigationMode::Driving, 25.0),
            (
                "ferrostar_bicycle",
                "bicycle",
                NavigationMode::Cycling,
                20.0,
            ),
            (
                "ferrostar_pedestrian_german_miles",
                "pedestrian",
                NavigationMode::Walking,
                15.0,
            ),
        ] {
            let route = capture(name, costing);
            // Well past either threshold, and within the match limit for the accuracy.
            for matched in [true, false] {
                assert_eq!(
                    deviation_at(&route, mode, 60.0, gate + 10.0, matched),
                    NavDeviation::OnRoute,
                    "{name} {matched}"
                );
                assert_eq!(
                    deviation_at(&route, mode, 60.0, gate, matched),
                    NavDeviation::OffRoute,
                    "{name} {matched}"
                );
            }
        }
    }

    #[test]
    fn a_reroute_starts_at_the_match_on_the_roads_heading() {
        let route = capture("ferrostar_auto", "auto");
        let adapter = adapter("auto");
        let start = |request: DirectionsRequest| -> serde_json::Value {
            let body: serde_json::Value = serde_json::from_slice(&request.body).unwrap();
            body["locations"][0].clone()
        };
        let (mut session, mut at) =
            beside_longest_segment(&route, NavigationMode::Driving, 15.0, 5.0);
        at.horizontal_accuracy = 20.0;
        at.course = Some(10.0);
        let road = north(at, 12.0);
        let update = session.update_location(at, Some(matched_at(road, Some(181.4))));
        assert!(update.matched);
        let effective = update.effective_location.unwrap();
        assert_eq!((effective.lat, effective.lng), road);
        assert_eq!(effective.course, Some(181.4));

        let origin = session.reroute_origin();
        assert_eq!((origin.lat, origin.lng), road);
        assert_eq!(origin.horizontal_accuracy, REROUTE_MATCHED_ACCURACY);
        let from = start(session.reroute_request(&adapter).unwrap());
        assert_eq!(
            (from["lat"].as_f64(), from["lon"].as_f64()),
            (Some(road.0), Some(road.1))
        );
        assert_eq!(from["heading"], 181);
        assert_eq!(from["street_side_tolerance"], 5);

        // Unmatched, it's the fix as it came, as accurate as it says.
        session.update_location(at, None);
        assert_eq!(session.reroute_origin(), at);
        let from = start(session.reroute_request(&adapter).unwrap());
        assert_eq!(from["lat"], at.lat);
        assert_eq!(from["heading"], 10);
        assert_eq!(from["street_side_tolerance"], 20);
    }
    /// A trip along a route the fixture tiles' router made, its fixes a second apart on the
    /// line, matched in a dense window of up to 30 fixes: they're followed,
    /// and never off the route.
    ///
    /// The fixes' times matter: Meili drops a transition between two fixes that would take
    /// more than five times as long to drive as the time between them, so fixes stamped
    /// milliseconds apart are matched each on its own, to whatever road is nearest.
    #[test]
    fn a_simulated_trip_on_matched_positions_stays_on_the_route() {
        let tiles = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("../../valinor/valhalla-graphtile/fixtures/andorra-tiles.tar");
        let router =
            crate::api::router::OfflineRouter::open(vec![tiles.to_string_lossy().into()], None)
                .ok()
                .unwrap();
        let adapter = adapter("auto");
        let request = adapter
            .request(
                DirectionsPoint {
                    lat: 42.5078,
                    lng: 1.5211,
                },
                DirectionsPoint {
                    lat: 42.5355,
                    lng: 1.583,
                },
            )
            .unwrap();
        let route = adapter
            .parse(router.route(request.body).body)
            .unwrap()
            .swap_remove(0)
            .navigable;
        let mut simulation =
            LocationSimulation::new(&route, Some(50.0 / 3.6), SimulationBias::None, 0.0).unwrap();
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            simulation.current(),
            None,
            false,
        );
        let mut window = vec![simulation.current()];
        let (mut matched, mut fixes) = (0usize, 0i64);
        let start = window[0].timestamp_ms;
        while !simulation.is_finished() {
            let mut next = simulation.advance();
            fixes += 1;
            next.timestamp_ms = start + 1000 * fixes;
            window.push(next);
            if window.len() > 30 {
                window.remove(0);
            }
            let position = router.match_position(NavigationMode::Driving, false, window.clone());
            let update = session.update_location(next, position);
            matched += usize::from(update.matched);
            assert_ne!(
                update.deviation,
                NavDeviation::OffRoute,
                "fix {fixes} at {:.6},{:.6} matched to {position:?}",
                next.lat,
                next.lng
            );
            assert_ne!(update.status, TripStatus::Idle);
        }
        assert_eq!(session.current().status, TripStatus::Complete);
        assert!(
            matched as i64 * 100 >= fixes * 95,
            "{matched} of {fixes} matched"
        );
    }

    /// The first fixes of a trip along `route`, about 20 m apart, a second apart from a
    /// fixed time, so two runs of a trip are given exactly the same fixes.
    fn first_fixes(route: &NavigableRoute, count: usize) -> Vec<NavLocation> {
        let mut simulation =
            LocationSimulation::new(route, Some(20.0), SimulationBias::None, 0.0).unwrap();
        let mut fixes = vec![simulation.current()];
        while fixes.len() < count {
            fixes.push(simulation.advance());
        }
        for (i, fix) in fixes.iter_mut().enumerate() {
            fix.timestamp_ms = 1_765_395_045_000 + 1_000 * i as i64;
        }
        fixes
    }

    /// The outcome a session log should hold for `update`, the update for the fix taken at
    /// `fix_timestamp_ms`, mapped by hand.
    fn written_outcome(
        fix_timestamp_ms: i64,
        matched: Option<MatchedPosition>,
        update: &NavUpdate,
    ) -> proto::record::Payload {
        use nav_log::proto::fix_outcome::{Deviation, Status};
        let fix = |l: NavLocation| proto::Fix {
            lat: l.lat,
            lng: l.lng,
            horizontal_accuracy: l.horizontal_accuracy,
            course: l.course,
            course_accuracy: l.course_accuracy,
            speed: l.speed,
            speed_accuracy: l.speed_accuracy,
            fix_id: l.fix_id,
            timestamp_ms: l.timestamp_ms,
        };
        proto::record::Payload::Outcome(proto::FixOutcome {
            fix_timestamp_ms,
            fix_id: None,
            starts_route: false,
            matched: matched.map(|m| proto::MatchedPosition {
                lat: m.lat,
                lng: m.lng,
                interpolated: m.kind == MatchKind::Interpolated,
                heading: m.heading,
                edge_id: m.edge_id,
                distance_along_edge: m.distance_along_edge,
            }),
            followed_match: update.matched,
            effective: update.effective_location.map(fix),
            status: match update.status {
                TripStatus::Idle => Status::Idle,
                TripStatus::Navigating => Status::Navigating,
                TripStatus::Complete => Status::Complete,
            } as i32,
            deviation: match update.deviation {
                NavDeviation::OnRoute => Deviation::OnRoute,
                NavDeviation::OffStep => Deviation::OffStep,
                NavDeviation::OffRoute => Deviation::OffRoute,
            } as i32,
            deviation_meters: update.deviation_meters,
            step_index: update.step_index,
            geometry_index: update.geometry_index,
            distance_remaining: update.progress.map(|p| p.distance_remaining),
            duration_remaining: update.progress.map(|p| p.duration_remaining),
            off_route: None,
            estimate_retained: false,
            estimate_decides: update.decided_by_estimate,
        })
    }

    fn logged_route(reason: Reason, route: &NavigableRoute) -> proto::record::Payload {
        proto::record::Payload::Route(proto::Route {
            fix_id: None,
            reason: reason as i32,
            navigable: route.to_log_json(),
        })
    }

    /// The line logged after a route that came without its context.
    fn no_context() -> proto::record::Payload {
        proto::record::Payload::Text(proto::TextLog {
            level: text_log::Level::Info as i32,
            source: text_log::Source::Rust as i32,
            message: "route context: none".into(),
        })
    }

    /// Starts a session log in `dir` for a drive.
    fn start_log(dir: &std::path::Path) -> PathBuf {
        session_log::start(
            dir.to_path_buf(),
            3,
            proto::SessionHeader {
                started_unix_ms: 1_765_395_045_000,
                mode: proto::TravelMode::Driving as i32,
                ..Default::default()
            },
        )
    }

    /// Ends the session log at `path` and reads back what it holds after its header.
    fn end_log(path: &std::path::Path) -> Vec<proto::record::Payload> {
        session_log::end();
        session_log::wait_finished(path).unwrap().unwrap();
        let mut payloads = session_log::testing::read(path);
        assert!(matches!(
            payloads.remove(0),
            proto::record::Payload::Header(_)
        ));
        payloads
    }

    #[test]
    fn a_session_log_holds_each_route_and_what_navigation_made_of_each_fix() {
        let route = capture("ferrostar_auto", "auto");
        let reroute = capture("ferrostar_auto_via", "auto");
        let fixes = first_fixes(&route, 4);
        // A metre north of the fix, which navigation follows.
        let matched = MatchedPosition {
            lat: fixes[1].lat + 0.000_01,
            lng: fixes[1].lng,
            kind: MatchKind::Interpolated,
            heading: Some(123.5),
            edge_id: Some(2_398_591_123_456),
            distance_along_edge: Some(0.25),
        };
        let trip = || {
            let mut session =
                NavigationSession::start(&route, NavigationMode::Driving, fixes[0], None, false);
            vec![
                session.current(),
                session.update_location(fixes[1], Some(matched)),
                session.update_location(fixes[2], None),
                session.replace_route(&reroute, fixes[3], None),
            ]
        };

        let dir = tempfile::tempdir().unwrap();
        let path = start_log(dir.path());
        let updates = trip();
        let logged = end_log(&path);
        assert!(updates[1].matched, "the match was followed");
        assert!(!updates[2].matched);
        assert!(updates.iter().all(|u| u.status == TripStatus::Navigating));
        assert_eq!(
            logged,
            [
                logged_route(Reason::Initial, &route),
                no_context(),
                written_outcome(fixes[0].timestamp_ms, None, &updates[0]),
                written_outcome(fixes[1].timestamp_ms, Some(matched), &updates[1]),
                written_outcome(fixes[2].timestamp_ms, None, &updates[2]),
                logged_route(Reason::Reroute, &reroute),
                no_context(),
                written_outcome(fixes[3].timestamp_ms, None, &updates[3]),
            ]
        );

        // Recording changes nothing navigation does, and nothing is recorded without a log.
        assert!(!session_log::is_active());
        let unlogged = trip();
        assert_eq!(unlogged, updates);
        assert_eq!(session_log::wait_finished(&path).map(|r| r.is_ok()), None);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
    }

    #[test]
    fn delayed_navigation_cannot_write_to_a_new_recording() {
        let route = capture("ferrostar_auto", "auto");
        let fixes = first_fixes(&route, 3);
        let dir = tempfile::tempdir().unwrap();
        let first = start_log(dir.path());
        let id = session_log::generation().unwrap();
        let mut session =
            NavigationSession::start(&route, NavigationMode::Driving, fixes[0], None, false);
        assert_eq!(end_log(&first).len(), 3);

        // Reuse even the filename. Neither an old session nor a start still queued
        // on a worker may contribute routes or outcomes to the replacement.
        let second = start_log(dir.path());
        assert_eq!(first, second);
        assert_ne!(session_log::generation(), Some(id));
        session.update_location(fixes[1], None);
        session.replace_route(&route, fixes[2], None);
        NavigationSession::start_recorded(
            &route,
            NavigationMode::Driving,
            fixes[0],
            None,
            false,
            Some(id),
        );
        // The recording may also have changed during JSON serialization.
        session_log::append_for(id, logged_route(Reason::Initial, &route));
        NavigationSession::start(&route, NavigationMode::Driving, fixes[0], None, false);
        let records = end_log(&second);
        assert_eq!(records.len(), 4);
        assert!(matches!(records[0], proto::record::Payload::Text(_))); // Same-name replacement.
        assert_eq!(records[1], logged_route(Reason::Initial, &route));
        assert!(matches!(records[3], proto::record::Payload::Outcome(_)));
    }

    #[test]
    fn a_match_navigation_did_not_follow_is_still_logged() {
        let route = capture("ferrostar_auto", "auto");
        let fixes = first_fixes(&route, 2);
        // A kilometre north of the fix: implausible, so navigation follows the fix.
        let matched = MatchedPosition {
            lat: fixes[1].lat + 0.009,
            lng: fixes[1].lng,
            kind: MatchKind::Matched,
            heading: None,
            edge_id: None,
            distance_along_edge: None,
        };
        let dir = tempfile::tempdir().unwrap();
        let path = start_log(dir.path());
        let mut session =
            NavigationSession::start(&route, NavigationMode::Driving, fixes[0], None, false);
        let update = session.update_location(fixes[1], Some(matched));
        // Neither of these logs anything.
        assert_eq!(session.advance(), session.current());
        let logged = end_log(&path);
        assert!(!update.matched);
        assert_eq!(logged.len(), 4);
        assert_eq!(
            logged[3],
            written_outcome(fixes[1].timestamp_ms, Some(matched), &update)
        );
        let proto::record::Payload::Outcome(outcome) = &logged[3] else {
            unreachable!()
        };
        assert!(outcome.matched.is_some() && !outcome.followed_match);
    }

    #[test]
    fn a_route_comes_back_from_the_log_as_it_went_in() {
        for (name, costing, mode, language) in [
            ("ferrostar_auto", "auto", NavigationMode::Driving, "pt-PT"),
            (
                "ferrostar_bicycle",
                "bicycle",
                NavigationMode::Cycling,
                "de-AT",
            ),
            (
                "ferrostar_pedestrian_german_miles",
                "pedestrian",
                NavigationMode::Walking,
                "en-GB",
            ),
        ] {
            let route = capture_in(name, costing, language);
            assert!(
                route
                    .signs
                    .iter()
                    .any(|s| s.sign.is_some() && s.unit.is_some()),
                "{name} has signs to carry"
            );
            let restored = NavigableRoute::from_log_json(&route.to_log_json()).unwrap();
            assert_eq!(format!("{restored:?}"), format!("{route:?}"), "{name}");
            assert_eq!(restored.language, route.language, "{name}");
            assert_eq!(restored.signs, route.signs, "{name}");

            let fix = first_fixes(&route, 1)[0];
            assert_eq!(
                NavigationSession::start(&restored, mode, fix, None, false).current(),
                NavigationSession::start(&route, mode, fix, None, false).current(),
                "{name}"
            );
        }
    }

    #[test]
    fn a_route_the_log_could_not_have_written_is_refused() {
        let route = capture("ferrostar_auto", "auto");
        let json: serde_json::Value = serde_json::from_slice(&route.to_log_json()).unwrap();
        assert_eq!(json["version"], 1);
        assert_eq!(json["language"], "pt-PT");
        let refused = |change: &dyn Fn(&mut serde_json::Value)| {
            let mut json = json.clone();
            change(&mut json);
            NavigableRoute::from_log_json(&serde_json::to_vec(&json).unwrap()).unwrap_err()
        };

        let error = refused(&|json| json["version"] = 2.into());
        assert!(error.contains("version 2"), "{error}");
        let error = refused(&|json| {
            json.as_object_mut().unwrap().remove("version");
        });
        assert!(error.contains("version"), "{error}");
        let error = refused(&|json| json["language"] = "xx-YY".into());
        assert!(
            error.contains("language") && error.contains("xx-YY"),
            "{error}"
        );
        // Valhalla's alias for pt-PT is still not a language a route is kept in.
        let error = refused(&|json| json["language"] = "pt".into());
        assert!(error.contains("language"), "{error}");
        let error = refused(&|json| json["signs"] = "none".into());
        assert!(error.contains("not a logged route"), "{error}");

        for bytes in [&b""[..], b"{\"version\":1,", b"[1, 2]", b"null"] {
            let error = NavigableRoute::from_log_json(bytes).unwrap_err();
            assert!(error.contains("not a logged route"), "{error}");
        }
    }

    // The off-route detector, run beside navigation and recorded only.

    /// A context for `route`'s own line, made by hand rather than from tiles: an edge every
    /// four segments, numbered from `first_id`, with no ways off.
    fn context_of(route: &NavigableRoute, first_id: u64) -> RouteContext {
        use crate::off_route::tests::{context_along, edge};
        let last = route.route.geometry.len() as u32 - 1;
        let edges: Vec<_> = (0..last)
            .step_by(4)
            .enumerate()
            .map(|(i, begin)| edge(first_id + i as u64, begin, (begin + 4).min(last), &[]))
            .collect();
        context_along(&route.route.geometry, &edges)
    }

    /// What the detector is told of `fix`, as it came, and of `matched`.
    fn observed(fix: NavLocation, matched: Option<MatchedPosition>) -> Observation {
        Observation {
            lat: fix.lat,
            lng: fix.lng,
            horizontal_accuracy: fix.horizontal_accuracy,
            course: fix.course,
            speed: fix.speed,
            timestamp_ms: fix.timestamp_ms,
            matched: matched.map(|m| off_route::Matched {
                lat: m.lat,
                lng: m.lng,
                edge: m.edge_id,
            }),
        }
    }

    /// `estimate` as an outcome records it.
    fn recorded(estimate: Estimate) -> Option<Box<proto::OffRouteEstimate>> {
        Some(Box::new(estimate.into()))
    }

    fn outcomes(logged: &[proto::record::Payload]) -> Vec<proto::FixOutcome> {
        logged
            .iter()
            .filter_map(|payload| match payload {
                proto::record::Payload::Outcome(outcome) => Some(outcome.clone()),
                _ => None,
            })
            .collect()
    }

    /// The library's own log lines, each with its level.
    fn texts(logged: &[proto::record::Payload]) -> Vec<(i32, String)> {
        logged
            .iter()
            .filter_map(|payload| match payload {
                proto::record::Payload::Text(text) => {
                    assert_eq!(text.source, text_log::Source::Rust as i32);
                    Some((text.level, text.message.clone()))
                }
                _ => None,
            })
            .collect()
    }

    /// A match at `fix`'s place on the route's edge `edge_id`, heading its course.
    fn matched_on(fix: NavLocation, edge_id: u64) -> MatchedPosition {
        MatchedPosition {
            edge_id: Some(edge_id),
            distance_along_edge: Some(0.5),
            ..matched_at((fix.lat, fix.lng), fix.course)
        }
    }

    #[test]
    fn every_fix_navigated_with_a_context_has_its_estimate_logged() {
        let route = capture("ferrostar_auto", "auto");
        let context = context_of(&route, 1);
        let edges = context.edge_count();
        let fixes = first_fixes(&route, 6);
        // Some fixes matched onto the route's first edge, the others not matched at all.
        let matches: Vec<Option<MatchedPosition>> = (0..fixes.len())
            .map(|i| (i % 2 == 1).then(|| matched_on(fixes[i], 1)))
            .collect();

        let dir = tempfile::tempdir().unwrap();
        let path = start_log(dir.path());
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            fixes[0],
            Some(context.clone()),
            false,
        );
        assert_eq!(session.off_route_estimate(), None);
        for i in 1..fixes.len() {
            session.update_location(fixes[i], matches[i]);
            assert!(session.off_route_estimate().is_some());
        }
        let logged = end_log(&path);

        assert_eq!(
            texts(&logged),
            [(
                text_log::Level::Info as i32,
                format!("route context: {edges} edges")
            )]
        );
        // The text comes between the route and the outcome of the fix it starts from.
        assert!(matches!(logged[1], proto::record::Payload::Text(_)));
        let outcomes = outcomes(&logged);
        assert_eq!(outcomes.len(), fixes.len());
        assert_eq!(outcomes[0].off_route, None, "the start isn't estimated");
        let mut detector =
            Detector::new(&route.route.geometry, &context, NavigationMode::Driving).unwrap();
        for i in 1..fixes.len() {
            let expected = detector.update(&observed(fixes[i], matches[i]));
            let logged = outcomes[i].off_route.as_deref().unwrap();
            assert_eq!(logged.model, off_route::MODEL);
            assert_eq!(outcomes[i].off_route, recorded(expected), "fix {i}");
        }
    }

    #[test]
    fn without_a_context_nothing_is_estimated_and_the_log_says_why() {
        let route = capture("ferrostar_auto", "auto");
        let fixes = first_fixes(&route, 4);
        let dir = tempfile::tempdir().unwrap();
        let path = start_log(dir.path());
        let mut session =
            NavigationSession::start(&route, NavigationMode::Driving, fixes[0], None, false);
        for fix in &fixes[1..] {
            session.update_location(*fix, Some(matched_on(*fix, 1)));
            assert_eq!(session.off_route_estimate(), None);
        }
        let logged = end_log(&path);
        assert_eq!(
            texts(&logged),
            [(text_log::Level::Info as i32, "route context: none".into())]
        );
        let outcomes = outcomes(&logged);
        assert_eq!(outcomes.len(), fixes.len());
        assert!(outcomes.iter().all(|o| o.off_route.is_none()));
    }

    #[test]
    fn a_new_route_gets_a_fresh_detector_or_none() {
        let route = capture("ferrostar_auto", "auto");
        let reroute = capture("ferrostar_auto_via", "auto");
        let (context, new_context) = (context_of(&route, 1), context_of(&reroute, 1_000));
        let fixes = first_fixes(&route, 4);
        let mut after: Vec<NavLocation> = first_fixes(&reroute, 4);
        for (i, fix) in after.iter_mut().enumerate() {
            fix.timestamp_ms = fixes[3].timestamp_ms + 1_000 * (i as i64 + 1);
        }

        let dir = tempfile::tempdir().unwrap();
        let path = start_log(dir.path());
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            fixes[0],
            Some(context),
            false,
        );
        for fix in &fixes[1..] {
            session.update_location(*fix, None);
        }
        session.replace_route(&reroute, after[0], Some(new_context.clone()));
        assert_eq!(session.off_route_estimate(), None);
        session.update_location(after[1], None);
        let first = session.off_route_estimate().unwrap();
        // Then a route with no context: the estimates stop.
        session.replace_route(&route, after[2], None);
        session.update_location(after[3], None);
        assert_eq!(session.off_route_estimate(), None);
        let logged = end_log(&path);

        // A new detector's first estimate, not one carried on from the old route's fixes.
        let mut fresh = Detector::new(
            &reroute.route.geometry,
            &new_context,
            NavigationMode::Driving,
        )
        .unwrap();
        let expected = fresh.update(&observed(after[1], None));
        assert_eq!(first, expected);
        let outcomes = outcomes(&logged);
        let times: Vec<i64> = outcomes.iter().map(|o| o.fix_timestamp_ms).collect();
        assert_eq!(
            times,
            [
                fixes[0].timestamp_ms,
                fixes[1].timestamp_ms,
                fixes[2].timestamp_ms,
                fixes[3].timestamp_ms,
                after[0].timestamp_ms,
                after[1].timestamp_ms,
                after[2].timestamp_ms,
                after[3].timestamp_ms,
            ]
        );
        let estimated: Vec<bool> = outcomes.iter().map(|o| o.off_route.is_some()).collect();
        assert_eq!(
            estimated,
            [false, true, true, true, false, true, false, false]
        );
        assert_eq!(outcomes[5].off_route, recorded(expected));
        let messages: Vec<String> = texts(&logged).into_iter().map(|(_, m)| m).collect();
        assert_eq!(
            messages,
            [
                format!(
                    "route context: {} edges",
                    context_of(&route, 1).edge_count()
                ),
                format!("route context: {} edges", new_context.edge_count()),
                "route context: none".to_owned(),
            ]
        );
    }

    #[test]
    fn the_detector_is_given_the_fix_as_it_came_not_the_match_navigation_follows() {
        let route = capture("ferrostar_auto", "auto");
        let context = context_of(&route, 1);
        let fixes = first_fixes(&route, 3);
        // 8 m to the left of the way the fix on the line is heading; matched back onto the
        // line, where it was, which navigation follows.
        let on_line = fixes[2];
        let left = (on_line.course.unwrap() - 90.0).to_radians();
        let raw = NavLocation {
            lat: on_line.lat + 8.0 * left.cos() / 111_195.0,
            lng: on_line.lng + 8.0 * left.sin() / (111_195.0 * on_line.lat.to_radians().cos()),
            ..on_line
        };
        let matched = matched_on(on_line, 1);
        assert!((meters_between(raw.lat, raw.lng, matched.lat, matched.lng) - 8.0).abs() < 0.01);

        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            fixes[0],
            Some(context.clone()),
            false,
        );
        session.update_location(fixes[1], None);
        let update = session.update_location(raw, Some(matched));
        assert!(update.matched, "navigation follows the match");
        let estimate = session.off_route_estimate().unwrap();
        assert!(
            estimate.distance_meters > 6.0 && estimate.distance_meters < 8.5,
            "{}",
            estimate.distance_meters
        );
        assert!(estimate.matched_distance_meters.unwrap() < 0.5);

        let mut detector =
            Detector::new(&route.route.geometry, &context, NavigationMode::Driving).unwrap();
        detector.update(&observed(fixes[1], None));
        assert_eq!(estimate, detector.update(&observed(raw, Some(matched))));
    }

    #[test]
    fn the_detector_changes_nothing_navigation_does() {
        let route = capture("ferrostar_auto", "auto");
        let mut fixes = first_fixes(&route, 30);
        // Leaving the route, about 330 m north of it.
        for fix in &mut fixes[16..] {
            fix.lat += 0.003;
        }
        let drive = |context: Option<RouteContext>| {
            let dir = tempfile::tempdir().unwrap();
            let path = start_log(dir.path());
            let mut session =
                NavigationSession::start(&route, NavigationMode::Driving, fixes[0], context, false);
            let mut updates = vec![session.current()];
            let mut estimates = Vec::new();
            for (i, fix) in fixes.iter().enumerate().skip(1) {
                let matched = (i < 16).then(|| matched_on(*fix, 1));
                updates.push(session.update_location(*fix, matched));
                estimates.push(session.off_route_estimate());
            }
            (updates, outcomes(&end_log(&path)), estimates)
        };
        let (with, with_outcomes, estimates) = drive(Some(context_of(&route, 1)));
        let (without, mut without_outcomes, none) = drive(None);

        assert!(with.iter().any(|u| u.deviation == NavDeviation::OffRoute));
        assert!(estimates.iter().all(Option::is_some));
        assert!(
            estimates
                .iter()
                .any(|e| e.is_some_and(|e| e.level == Level::OffRoute)),
            "the detector sees the drive leave"
        );
        assert!(none.iter().all(Option::is_none));
        assert_eq!(with, without);
        // The outcomes differ only by their estimates.
        assert!(without_outcomes.iter().all(|o| o.off_route.is_none()));
        for (outcome, with) in without_outcomes.iter_mut().zip(&with_outcomes) {
            outcome.off_route = with.off_route.clone();
        }
        assert_eq!(without_outcomes, with_outcomes);
    }

    /// `fix` moved `meters` to the left of the way it's heading.
    fn beside(fix: NavLocation, meters: f64) -> NavLocation {
        let left = (fix.course.unwrap() - 90.0).to_radians();
        NavLocation {
            lat: fix.lat + meters * left.cos() / 111_195.0,
            lng: fix.lng + meters * left.sin() / (111_195.0 * fix.lat.to_radians().cos()),
            ..fix
        }
    }

    // Experimental off-route detection: the estimate says when a fix is off the route.

    /// A drive along the route that keeps 30 m to its left from the seventh fix on: within
    /// driving's 50 m for an unmatched fix, so the distance never puts it off the route,
    /// while the estimate comes to.
    fn beside_the_route(route: &NavigableRoute) -> Vec<NavLocation> {
        let mut fixes = first_fixes(route, 20);
        for fix in &mut fixes[6..] {
            *fix = beside(*fix, 30.0);
        }
        fixes
    }

    /// The updates for `fixes` after the first, which the session starts from, with
    /// `route`'s [`context_of`] if `context` is set and experimental off-route detection
    /// on if `decides` is, nothing matched; and the estimate for each.
    fn drive_with(
        route: &NavigableRoute,
        fixes: &[NavLocation],
        context: bool,
        decides: bool,
    ) -> (Vec<NavUpdate>, Vec<Option<Estimate>>) {
        let context = context.then(|| context_of(route, 1));
        let mut session =
            NavigationSession::start(route, NavigationMode::Driving, fixes[0], context, decides);
        assert!(!session.current().decided_by_estimate);
        fixes[1..]
            .iter()
            .map(|fix| {
                let update = session.update_location(*fix, None);
                (update, session.off_route_estimate())
            })
            .unzip()
    }

    fn levels(estimates: &[Option<Estimate>]) -> Vec<Level> {
        estimates.iter().map(|e| e.unwrap().level).collect()
    }

    #[test]
    fn with_experimental_detection_off_an_estimate_off_the_route_changes_nothing() {
        let route = capture("ferrostar_auto", "auto");
        let fixes = beside_the_route(&route);
        let (with, estimates) = drive_with(&route, &fixes, true, false);
        let (without, _) = drive_with(&route, &fixes, false, false);
        assert!(levels(&estimates).contains(&Level::OffRoute));
        assert!(with.iter().all(|u| u.deviation != NavDeviation::OffRoute));
        assert!(with.iter().all(|u| !u.decided_by_estimate));
        assert_eq!(with, without);
    }

    #[test]
    fn with_experimental_detection_on_the_estimate_puts_a_fix_off_the_route() {
        let route = capture("ferrostar_auto", "auto");
        let fixes = beside_the_route(&route);
        let (by_distance, _) = drive_with(&route, &fixes, true, false);
        let (updates, estimates) = drive_with(&route, &fixes, true, true);
        assert!(
            by_distance
                .iter()
                .all(|u| u.deviation != NavDeviation::OffRoute),
            "30 m from the line is on the route by the distance"
        );
        let levels = levels(&estimates);
        assert!(levels.contains(&Level::OffRoute));
        for (i, (update, level)) in updates.iter().zip(&levels).enumerate() {
            assert!(update.decided_by_estimate, "fix {}", i + 1);
            assert_eq!(
                update.deviation == NavDeviation::OffRoute,
                *level == Level::OffRoute,
                "fix {}: {level:?}",
                i + 1
            );
            if update.deviation == NavDeviation::OffRoute {
                // Ferrostar knows it's off the route: no banner, nothing to say.
                assert_eq!(update.visual_instruction, None);
                assert_eq!(update.spoken_instruction, None);
                assert!(update.deviation_meters > 0.0);
            }
        }
    }

    /// A drive along the route with one fix, midway, thrown 100 m to the side, as by a
    /// reflection off a building: past driving's 50 m, so the distance puts the drive off
    /// the route.
    fn one_fix_thrown_off(route: &NavigableRoute) -> Vec<NavLocation> {
        let mut fixes = first_fixes(route, 23);
        fixes[20] = beside(fixes[20], 100.0);
        fixes
    }

    #[test]
    fn with_experimental_detection_on_a_fix_far_off_is_not_off_the_route_until_the_estimate_says() {
        let route = capture("ferrostar_auto", "auto");
        let fixes = one_fix_thrown_off(&route);
        let (by_distance, _) = drive_with(&route, &fixes, true, false);
        assert!(
            by_distance
                .iter()
                .any(|u| u.deviation == NavDeviation::OffRoute)
        );

        let (updates, estimates) = drive_with(&route, &fixes, true, true);
        let levels = levels(&estimates);
        assert!(
            levels.iter().all(|level| *level != Level::OffRoute),
            "one fix doesn't take the estimate off the route: {levels:?}"
        );
        for update in &updates {
            assert!(update.decided_by_estimate);
            assert_ne!(update.deviation, NavDeviation::OffRoute);
        }
    }

    #[test]
    fn without_a_context_experimental_detection_changes_nothing() {
        let route = capture("ferrostar_auto", "auto");
        for fixes in [beside_the_route(&route), one_fix_thrown_off(&route)] {
            let (on, estimates) = drive_with(&route, &fixes, false, true);
            let (off, _) = drive_with(&route, &fixes, false, false);
            assert!(estimates.iter().all(Option::is_none));
            assert!(on.iter().all(|u| !u.decided_by_estimate));
            assert_eq!(on, off);
        }
    }

    #[test]
    fn skipped_observations_cannot_initiate_or_move_an_experimental_reroute() {
        let route = capture("ferrostar_auto", "auto");
        let f = beside_the_route(&route);
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            f[0],
            Some(context_of(&route, 1)),
            false,
        );
        let mut rest = f[1..].iter();
        for fix in rest.by_ref() {
            session.update_location(*fix, None);
            if session.off_route_estimate().unwrap().level == Level::OffRoute {
                break;
            }
        }
        let before = session.current();
        let origin = session.reroute_origin();
        assert_ne!(before.deviation, NavDeviation::OffRoute);
        session.set_estimate_decides(true);
        assert_eq!(session.update_location(f[1], None), before);
        assert!(session.estimate_retained());
        assert_eq!(session.reroute_origin(), origin);

        let confirmed = session.update_location(*rest.next().unwrap(), None);
        assert_eq!(confirmed.deviation, NavDeviation::OffRoute);
        let origin = session.reroute_origin();
        assert_eq!(session.update_location(f[1], None), confirmed);
        assert_eq!(session.reroute_origin(), origin);
    }

    #[test]
    fn experimental_deviation_measures_the_current_effective_fix() {
        let route = capture("ferrostar_auto", "auto");
        let mut f = beside_the_route(&route);
        f[11] = beside(f[11], 60.0);
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            f[0],
            Some(context_of(&route, 1)),
            true,
        );
        for fix in &f[1..11] {
            session.update_location(*fix, None);
        }
        let snapped = beside(f[11], -5.0);
        let update =
            session.update_location(f[11], Some(matched_at((snapped.lat, snapped.lng), None)));
        assert!(update.matched);
        assert_eq!(update.deviation, NavDeviation::OffRoute);
        let line = step_line(&route.route.steps[update.step_index as usize]);
        let expected = deviation_from_line(&Point::new(snapped.lng, snapped.lat), &line).unwrap();
        assert!((update.deviation_meters - expected).abs() < 1e-6);
    }

    #[test]
    fn experimental_detection_turns_on_and_off_from_the_next_fix_and_outlasts_a_new_route() {
        let route = capture("ferrostar_auto", "auto");
        let fixes = beside_the_route(&route);
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            fixes[0],
            Some(context_of(&route, 1)),
            false,
        );
        let mut rest = fixes[1..].iter();
        // Until the estimate is off the route, with experimental detection off.
        loop {
            let update = session.update_location(*rest.next().unwrap(), None);
            assert!(!update.decided_by_estimate);
            assert_ne!(update.deviation, NavDeviation::OffRoute);
            if session.off_route_estimate().unwrap().level == Level::OffRoute {
                break;
            }
        }
        // Turned on, nothing changes until the next fix.
        session.set_estimate_decides(true);
        assert!(!session.current().decided_by_estimate);
        assert_ne!(session.current().deviation, NavDeviation::OffRoute);
        let update = session.update_location(*rest.next().unwrap(), None);
        assert_eq!(session.off_route_estimate().unwrap().level, Level::OffRoute);
        assert!(update.decided_by_estimate);
        assert_eq!(update.deviation, NavDeviation::OffRoute);
        // And off again.
        session.set_estimate_decides(false);
        let update = session.update_location(*rest.next().unwrap(), None);
        assert_eq!(session.off_route_estimate().unwrap().level, Level::OffRoute);
        assert!(!update.decided_by_estimate);
        assert_ne!(update.deviation, NavDeviation::OffRoute);

        // On, then a new route: its start isn't judged by an estimate, its fixes are.
        session.set_estimate_decides(true);
        let reroute = capture("ferrostar_auto_via", "auto");
        let mut after = first_fixes(&reroute, 3);
        for (i, fix) in after.iter_mut().enumerate() {
            fix.timestamp_ms = fixes[19].timestamp_ms + 1_000 * (i as i64 + 1);
        }
        let started = session.replace_route(&reroute, after[0], Some(context_of(&reroute, 1_000)));
        assert!(!started.decided_by_estimate);
        assert!(session.update_location(after[1], None).decided_by_estimate);
        // Advancing by hand keeps what the last fix said, and how.
        assert!(session.advance().decided_by_estimate);
        // A new route without its context has no estimates to judge by.
        session.replace_route(&reroute, after[2], None);
        let mut next = after[2];
        next.timestamp_ms += 1_000;
        assert!(!session.update_location(next, None).decided_by_estimate);
    }

    /// Every update of a simulated trip along `route`, fixes 5 m apart on the line and a
    /// second apart, with the route's [`context_of`] and experimental off-route detection
    /// on if `decides` is.
    fn simulate_with_context(
        route: &NavigableRoute,
        mode: NavigationMode,
        decides: bool,
    ) -> Vec<NavUpdate> {
        let mut simulation =
            LocationSimulation::new(route, Some(5.0), SimulationBias::None, 0.0).unwrap();
        // From a fixed time, so two runs are given exactly the same fixes.
        let start = NavLocation {
            timestamp_ms: 1_765_395_045_000,
            ..simulation.current()
        };
        let mut session =
            NavigationSession::start(route, mode, start, Some(context_of(route, 1)), decides);
        let mut updates = vec![session.current()];
        let mut at = start.timestamp_ms;
        while !simulation.is_finished() {
            at += 1_000;
            let next = NavLocation {
                timestamp_ms: at,
                ..simulation.advance()
            };
            updates.push(session.update_location(next, None));
        }
        updates
    }

    /// Along the route, the estimate never says a fix is off it, so the trip's steps,
    /// banners, announcements and arrival are exactly what they are by the distance.
    #[test]
    fn with_experimental_detection_on_a_trip_along_the_route_goes_as_it_does_off() {
        for (name, costing, mode) in TRIPS {
            let route = capture(name, costing);
            let on = simulate_with_context(&route, mode, true);
            let off = simulate_with_context(&route, mode, false);
            assert_eq!(on.last().unwrap().status, TripStatus::Complete, "{name}");
            let navigating = on
                .iter()
                .filter(|u| u.status == TripStatus::Navigating)
                .count();
            assert!(
                on[1..navigating].iter().all(|u| u.decided_by_estimate),
                "{name}"
            );
            let same: Vec<NavUpdate> = on
                .into_iter()
                .map(|u| NavUpdate {
                    decided_by_estimate: false,
                    ..u
                })
                .collect();
            assert_eq!(same, off, "{name}");
        }
    }

    /// As [`a_trip_moves_on_from_steps_its_fixes_went_past`], with experimental off-route
    /// detection on: the location found on a later step still moves the trip on, since
    /// the estimate only takes the place of the distance's off the route, never of its
    /// off the step.
    #[test]
    fn with_experimental_detection_on_a_trip_moves_on_from_steps_its_fixes_went_past() {
        for (name, costing, mode) in TRIPS {
            let route = capture(name, costing);
            let steps = &route.route.steps;
            let entry = match mode {
                NavigationMode::Driving => DRIVING_ENTRY,
                NavigationMode::Cycling => CYCLING_ENTRY,
                NavigationMode::Walking => WALKING_ENTRY,
            };
            let gap = f64::from(entry) + 10.0;
            let (_, raw, _) = mode.deviation();
            let skips =
                |k: usize| k > 0 && k + 2 < steps.len() && steps[k + 1].distance > raw + gap;
            let mut simulation =
                LocationSimulation::new(&route, Some(5.0), SimulationBias::None, 0.0).unwrap();
            let start = NavLocation {
                timestamp_ms: 1_765_395_045_000,
                ..simulation.current()
            };
            let mut session =
                NavigationSession::start(&route, mode, start, Some(context_of(&route, 1)), true);
            let mut last = session.current();
            let mut skipped = std::collections::BTreeSet::new();
            let mut at = start.timestamp_ms;
            while !simulation.is_finished() {
                at += 1_000;
                let next = NavLocation {
                    timestamp_ms: at,
                    ..simulation.advance()
                };
                let k = last.step_index as usize;
                if skips(k) {
                    let end = steps[k].geometry.last().unwrap();
                    if meters_between(next.lat, next.lng, end.lat, end.lng) < gap {
                        skipped.insert(k);
                        continue;
                    }
                }
                let update = session.update_location(next, None);
                assert!(update.step_index >= last.step_index, "{name}");
                assert_ne!(update.deviation, NavDeviation::OffRoute, "{name}");
                last = update;
            }
            assert!(!skipped.is_empty(), "{name}");
            assert_eq!(
                last.status,
                TripStatus::Complete,
                "{name}: stuck on step {} after skipping the ends of {skipped:?}",
                last.step_index
            );
        }
    }

    #[test]
    fn a_session_log_says_which_fixes_experimental_detection_judged() {
        let route = capture("ferrostar_auto", "auto");
        let fixes = beside_the_route(&route);
        let dir = tempfile::tempdir().unwrap();
        let path = start_log(dir.path());
        let mut session = NavigationSession::start(
            &route,
            NavigationMode::Driving,
            fixes[0],
            Some(context_of(&route, 1)),
            true,
        );
        let mut updates = Vec::new();
        for fix in &fixes[1..10] {
            updates.push(session.update_location(*fix, None));
        }
        session.set_estimate_decides(false);
        for fix in &fixes[10..] {
            updates.push(session.update_location(*fix, None));
        }
        let outcomes = outcomes(&end_log(&path));
        assert_eq!(outcomes.len(), fixes.len());
        assert!(!outcomes[0].estimate_decides, "the start has no estimate");
        let decided: Vec<bool> = outcomes[1..].iter().map(|o| o.estimate_decides).collect();
        assert_eq!(decided, [vec![true; 9], vec![false; 10]].concat());
        assert!(
            updates
                .iter()
                .any(|u| u.decided_by_estimate && u.deviation == NavDeviation::OffRoute)
        );
        for (outcome, update) in outcomes[1..].iter().zip(&updates) {
            assert_eq!(
                outcome.deviation,
                nav_log::proto::fix_outcome::Deviation::from(update.deviation) as i32
            );
        }
    }
}
