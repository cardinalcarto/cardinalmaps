//! A running estimate of whether the traveler has left the route they're navigating.
//!
//! For each fix, [`Detector::update`] gives P(OFF): the probability that the traveler is no
//! longer following the route. The estimate moves in two steps. First a prior: what was
//! believed after the last fix, carried forward by how the trip could have changed since.
//! The traveler may leave the route anywhere, a little, per meter traveled, and much more at
//! the nodes where the tiles show a way off it that this way of traveling may take, the more
//! so the more inviting that way is next to the route's own; and a traveler off the route
//! may come back to it. Past a way off, the chance of having taken it stands until the way
//! has had room to separate from the route, since until then no fix can tell them apart.
//! Then the fix's evidence, four kinds of it, each a log-likelihood ratio (positive for OFF)
//! that is kept and given back by name so a trip's log can say why the estimate moved:
//!
//! - lateral: where the fix is across the route, against where a traveler on it would be
//!   (somewhere on the road, in a lane held from fix to fix) and where one off it would be
//!   (wherever the last fix put them, give or take the trip's pace);
//! - heading: which way the traveler is going, against the route's direction and the ways
//!   off it nearby;
//! - identity: whether the map matcher put the fix on one of the route's own edges;
//! - matched: whether the matcher's position for the fix is far from the route.
//!
//! GPS error persists from fix to fix. The lateral term follows it: on the route, the fix's
//! offset is a lane position plus a bias that both change slowly, tracked from fix to fix, so
//! a steady offset stops counting once it is known. The heading term, when it speaks for ON,
//! counts as a fraction of an independent fix's when fixes come faster than that error
//! changes.
//!
//! Every constant is in [`Params`], and every one is provisional: set by reasoning and one
//! simulated Seattle drive, to be calibrated from recorded drives.
//!
//! The detector reads only what it is handed: the route's line and context when it is made,
//! then each fix as an [`Observation`], with its own timestamp. It reads no tiles and no
//! clock, so a recorded trip replays to the same estimates.

use crate::api::navigation::{NavigationMode, meters_between};
use crate::api::route_context::RouteContext;
use ferrostar::models::GeographicCoordinate;
use std::collections::{HashSet, VecDeque};
use std::ops::Range;

/// The number of this model and its constants, raised whenever either changes, so that a
/// reader of an old log knows which model made its estimates: two estimates of the same fix
/// are comparable only when their models are the same.
pub const MODEL: u32 = 3;

/// Every constant of the model. Provisional: set by reasoning and one simulated Seattle
/// drive, to be calibrated from recorded drives.
#[derive(Clone, Debug, PartialEq)]
pub struct Params {
    /// P(OFF) before the first fix.
    pub p_initial: f64,
    /// The probability at which the traveler is suspected of having left the route.
    pub suspect_threshold: f64,
    /// The probability at which the traveler is taken to have left the route.
    pub commit_threshold: f64,
    /// The most the log-odds of OFF may be either way, so that no run of fixes makes the
    /// estimate too sure to move.
    pub log_odds_limit: f64,
    /// The most one fix's summed evidence may count for ON, in log-odds.
    pub evidence_cap_on: f64,
    /// The most one fix's summed evidence may count for OFF, in log-odds.
    pub evidence_cap_off: f64,
    /// The best accuracy a fix is taken to have, in meters, whatever it claims.
    pub accuracy_min: f64,
    /// The worst accuracy a fix is taken to have, in meters, whatever it claims.
    pub accuracy_max: f64,
    /// The accuracy a fix is taken to have when it doesn't say, in meters.
    pub accuracy_unknown: f64,
    /// The longest time between fixes counted, in seconds: a gap longer than this counts as
    /// this long.
    pub dt_max: f64,
    /// How far back along the route from the last fix's place the next may be found, in
    /// meters.
    pub window_back: f64,
    /// The least distance ahead along the route from the last fix's place the next is
    /// looked for, in meters.
    pub window_forward_min: f64,
    /// Added to the distance ahead the traveler could have gone since the last fix, in
    /// meters.
    pub window_forward_slack: f64,
    /// How far along the route from its start the first fix is looked for, in meters.
    pub window_forward_first: f64,
    /// The distance from the route, in meters, beyond which the whole of the route ahead is
    /// searched for a nearer place, in case the traveler jumped ahead.
    pub relocate_distance: f64,
    /// How much nearer a place found by that search must be, as a fraction of the distance
    /// to the place in the window, to be used instead.
    pub relocate_ratio: f64,
    /// The least distance ahead of the traveler's place at which a node counts as reached,
    /// in meters.
    pub margin_min: f64,
    /// The most distance ahead of the traveler's place at which a node counts as reached,
    /// in meters.
    pub margin_max: f64,
    /// How far behind the traveler's place a node with a way off still counts as near, in
    /// meters.
    pub near_back: f64,
    /// The chance of leaving the route per meter traveled where the tiles show no way off.
    pub base_hazard_per_meter: f64,
    /// The least angle, in degrees, a way off is taken to part from the route at, so that
    /// one drawn along the route still separates eventually.
    pub separation_min_deg: f64,
    /// The chance of leaving at a node whose ways off are as inviting as the route.
    pub miss_probability: f64,
    /// The turn, in degrees, that makes a way out of a node e times less inviting.
    pub branch_angle_scale_deg: f64,
    /// The chance per second that a traveler off the route comes back to it.
    pub rejoin_per_second: f64,
    /// The width of a lane, in meters.
    pub lane_width: f64,
    /// The lanes an edge is taken to have, each way it may be traveled, when the tiles
    /// don't say (or say none).
    pub lane_count_unknown: f64,
    /// Added to the road's half-width, in meters, for travel beside the lanes: a bike lane or
    /// shoulder, a sidewalk.
    pub side_allowance: f64,
    /// The spread of a fix's slowly changing bias across the route, as a fraction of its
    /// accuracy.
    pub bias_per_accuracy: f64,
    /// How far beyond the road's half-width that bias may carry the tracked position, as a
    /// fraction of the accuracy.
    pub bias_bound_per_accuracy: f64,
    /// A fix's own error across the route, from fix to fix, as a fraction of its accuracy.
    pub lateral_noise_per_accuracy: f64,
    /// That error beyond the accuracy's share, in meters.
    pub lateral_noise_floor: f64,
    /// How long the lane position and bias persist, in seconds.
    pub lane_seconds: f64,
    /// The share of fixes, on the route or off it, that are wild.
    pub outlier_share: f64,
    /// The mean distance from the route of a wild fix, in meters.
    pub outlier_scale: f64,
    /// The mean distance of an off-route traveler from the route, in meters, with no recent
    /// fix to say where they were.
    pub off_distance_scale: f64,
    /// How fast an off-route traveler's distance from the route wanders, beyond the fixes'
    /// error, in meters per second, when it keeps to it.
    pub off_wander_rate: f64,
    /// The share of off-route travel that keeps its distance from the route; the rest
    /// moves toward or away from it at up to the traveler's pace.
    pub off_parallel: f64,
    /// The gap between fixes, in seconds, beyond which the last fix says nothing of where an
    /// off-route traveler is now.
    pub lateral_reset_seconds: f64,
    /// How long a fix's error persists, in seconds: a fix this soon after the last is only
    /// a fraction of an independent one.
    pub correlation_seconds: f64,
    /// The least speed at which a course or displacement gives a reliable heading, in m/s.
    pub heading_min_speed: f64,
    /// The spread of the direction of travel about the road's at speed, in degrees.
    pub heading_sigma_base: f64,
    /// The spread added at the least trusted speed, shrinking as the speed rises, in degrees.
    pub heading_sigma_speed: f64,
    /// The spread added when the direction comes from displacement, in degrees.
    pub heading_sigma_displacement_extra: f64,
    /// How far along the route either side of the traveler's place the route's direction is
    /// read, at the best accuracy, in meters; the accuracy is added to it.
    pub bearing_window_base: f64,
    /// The most that distance may be, in meters.
    pub bearing_window_max: f64,
    /// The share of off-route travel near a way off that goes down one.
    pub branch_share: f64,
    /// The share of off-route travel that runs along the route's direction anyway.
    pub heading_parallel: f64,
    /// The most the heading term may count for OFF, in log-odds.
    pub heading_cap_off: f64,
    /// How many earlier fixes are kept to take a direction of travel from.
    pub history_len: usize,
    /// The least distance, in meters, an earlier fix must be from this one for the direction
    /// between them to count; twice the fix's accuracy if that is more.
    pub displacement_min: f64,
    /// The oldest an earlier fix may be, in seconds, for the direction from it to count.
    pub displacement_max_age_seconds: f64,
    /// How far from the route the matcher's position may be, in meters, before it counts
    /// as on another road: today's detector's threshold for a matched position.
    pub matched_far_meters: f64,
    /// What a matcher's position farther than that counts for OFF, in log-odds.
    pub matched_far_llr: f64,
    /// The chance that a fix on the route is matched off the route's edges, after one that
    /// was matched onto them, away from ways off.
    pub identity_miss_on_after_hit: f64,
    /// The same, near a way off.
    pub identity_miss_on_after_hit_near_branch: f64,
    /// The chance that a fix on the route is matched off the route's edges, after one that
    /// was too.
    pub identity_miss_on_after_miss: f64,
    /// The chance that a fix off the route is matched off the route's edges, after one that
    /// was matched onto them.
    pub identity_miss_off_after_hit: f64,
    /// The chance that a fix off the route is matched off the route's edges, after one that
    /// was too.
    pub identity_miss_off_after_miss: f64,
}

impl Params {
    /// The constants for traveling `mode`: the same for all but the room beside the road's
    /// lanes, the least speed whose course is trusted, how far a matched position may be
    /// from the route, and how often the matcher misses the route's edges (measured on a
    /// simulated Seattle drive, ride and walk).
    pub fn for_mode(mode: NavigationMode) -> Self {
        let (side_allowance, heading_min_speed, matched_far_meters, identity) = match mode {
            NavigationMode::Driving => (0.0, 2.0, 10.0, [0.002, 0.08, 0.80, 0.50, 0.95]),
            NavigationMode::Cycling => (2.0, 2.0, 10.0, [0.01, 0.10, 0.90, 0.40, 0.95]),
            NavigationMode::Walking => (4.0, 0.7, 20.0, [0.03, 0.10, 0.90, 0.30, 0.90]),
        };
        Self {
            p_initial: 0.01,
            suspect_threshold: 0.5,
            commit_threshold: 0.95,
            log_odds_limit: 9.0,
            evidence_cap_on: 3.0,
            evidence_cap_off: 5.0,
            accuracy_min: 3.0,
            accuracy_max: 100.0,
            accuracy_unknown: 10.0,
            dt_max: 10.0,
            window_back: 30.0,
            window_forward_min: 60.0,
            window_forward_slack: 30.0,
            window_forward_first: 300.0,
            relocate_distance: 75.0,
            relocate_ratio: 0.5,
            margin_min: 10.0,
            margin_max: 50.0,
            near_back: 100.0,
            base_hazard_per_meter: 1e-5,
            separation_min_deg: 5.0,
            miss_probability: 0.05,
            branch_angle_scale_deg: 45.0,
            rejoin_per_second: 0.02,
            lane_width: 3.7,
            lane_count_unknown: 1.0,
            side_allowance,
            bias_per_accuracy: 0.5,
            bias_bound_per_accuracy: 0.5,
            lateral_noise_per_accuracy: 0.3,
            lateral_noise_floor: 1.0,
            lane_seconds: 30.0,
            outlier_share: 0.05,
            outlier_scale: 100.0,
            off_distance_scale: 75.0,
            off_wander_rate: 0.5,
            off_parallel: 0.5,
            lateral_reset_seconds: 30.0,
            correlation_seconds: 5.0,
            heading_min_speed,
            heading_sigma_base: 10.0,
            heading_sigma_speed: 30.0,
            heading_sigma_displacement_extra: 10.0,
            bearing_window_base: 15.0,
            bearing_window_max: 60.0,
            branch_share: 0.7,
            heading_parallel: 0.5,
            heading_cap_off: 4.0,
            history_len: 16,
            displacement_min: 10.0,
            displacement_max_age_seconds: 15.0,
            matched_far_meters,
            matched_far_llr: 1.0,
            identity_miss_on_after_hit: identity[0],
            identity_miss_on_after_hit_near_branch: identity[1],
            identity_miss_on_after_miss: identity[2],
            identity_miss_off_after_hit: identity[3],
            identity_miss_off_after_miss: identity[4],
        }
    }
}

/// What the detector is told of one fix.
#[derive(Clone, Copy, Debug)]
pub struct Observation {
    /// Degrees north of the equator. A fix that isn't somewhere on the globe (either
    /// coordinate not finite, or out of range) is ignored.
    pub lat: f64,
    /// Degrees east of Greenwich.
    pub lng: f64,
    /// Meters; not finite or not positive means unknown.
    pub horizontal_accuracy: f64,
    /// Degrees clockwise from north, if the fix has one.
    pub course: Option<f64>,
    /// Meters per second, if the fix has one.
    pub speed: Option<f64>,
    /// When the fix was taken, in milliseconds since the Unix epoch.
    pub timestamp_ms: i64,
    /// Where the matcher put this fix, if it matched it.
    pub matched: Option<Matched>,
}

/// Where the map matcher put a fix.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Matched {
    /// The matcher's position for the fix, on a road, in degrees.
    pub lat: f64,
    pub lng: f64,
    /// The edge it is on, if the matcher said which.
    pub edge: Option<u64>,
}

/// How sure the detector is that the traveler has left the route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Level {
    /// Below [`Params::suspect_threshold`].
    OnRoute,
    /// At or above [`Params::suspect_threshold`], below [`Params::commit_threshold`].
    Suspect,
    /// At or above [`Params::commit_threshold`].
    OffRoute,
}

/// Where the direction of travel the heading term used came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadingSource {
    /// The fix's own course, at a speed it can be trusted at.
    Course,
    /// The direction from an earlier fix far enough away to this one.
    Displacement,
}

/// The evidence one fix gave, each a log-likelihood ratio (positive = for OFF); `None`
/// where the term had nothing to go on.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Terms {
    /// From where the fix is across the route: against the tracked lane position for ON,
    /// against the last fix's distance from the route for OFF.
    pub lateral: f64,
    /// From the direction of travel; none without one, or without a route direction there.
    /// Discounted when it speaks for ON.
    pub heading: Option<f64>,
    /// From whether the matched edge is one of the route's; none without a matched edge.
    pub identity: Option<f64>,
    /// From how far the matcher's position is from the route; none without a match.
    pub matched: Option<f64>,
}

/// What the detector makes of one fix: P(OFF), how it got there, and what it saw.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Estimate {
    /// P(OFF) after this fix.
    pub probability: f64,
    pub level: Level,
    /// P(OFF) before this fix's evidence, after the transition step.
    pub prior: f64,
    /// The probability of leaving the route that the transition step added for this fix.
    pub hazard: f64,
    /// The least the prior may be, for the ways off passed that can't yet be told from the
    /// route ("undecided nodes"); 0 when there are none.
    pub floor: f64,
    pub terms: Terms,
    /// The sum of the terms after the per-fix clamp: `logit(probability)` is
    /// `logit(prior) + evidence`, clamped to the log-odds limits.
    pub evidence: f64,
    /// Meters from the fix to the route (within the progress window).
    pub distance_meters: f64,
    /// The same, signed: positive to the right of the route's direction there.
    pub lateral_meters: f64,
    /// Where the fix's offset is taken to come from on the route (lane position and bias),
    /// in meters right of the line, after this fix.
    pub lane_offset_meters: f64,
    /// Half the width of the road here as this trip may use it, in meters: the lanes the
    /// traveler may be in either side of the line, and the room beside them.
    pub half_width_meters: f64,
    /// Meters along the route of the nearest point.
    pub along_meters: f64,
    /// Whether a node with a traversable way off the route is near (see "near nodes").
    pub near_branch: bool,
    /// Whether the matched edge is one of the route's; none without a matched edge.
    pub edge_on_route: Option<bool>,
    pub heading_source: Option<HeadingSource>,
    /// Meters from the matcher's position to the route (over the part of it the fix was
    /// looked for on); none without a match.
    pub matched_distance_meters: Option<f64>,
}

/// Meters per degree of latitude, and of longitude at the equator.
const METERS_PER_DEGREE: f64 = 6_371_008.8 * std::f64::consts::PI / 180.0;

/// `ln(sqrt(2π))`, for a normal density's logarithm.
const LN_SQRT_2PI: f64 = 0.918_938_533_204_672_8;

/// The smallest absolute difference between two headings, in degrees, from 0 to 180.
fn angdiff(a: f64, b: f64) -> f64 {
    let d = (a - b).rem_euclid(360.0);
    d.min(360.0 - d)
}

/// `x` held between `lo` and `hi`; unlike [`f64::clamp`], it never panics, whatever the
/// bounds, and a NaN comes out as `lo`.
fn clamp(x: f64, lo: f64, hi: f64) -> f64 {
    x.max(lo).min(hi)
}

/// The logarithm of the density of a zero-mean normal with spread `sigma` at `x`, worked
/// out rather than taken of the density, which underflows far out.
fn ln_normal(x: f64, sigma: f64) -> f64 {
    let z = x / sigma;
    -0.5 * z * z - sigma.ln() - LN_SQRT_2PI
}

/// The density of a zero-mean normal with spread `sigma` at `x`.
fn normal(x: f64, sigma: f64) -> f64 {
    ln_normal(x, sigma).exp()
}

/// `ln(exp(a) + exp(b))`, without overflow or underflow on the way.
fn ln_add_exp(a: f64, b: f64) -> f64 {
    if a == f64::NEG_INFINITY {
        return b;
    }
    if b == f64::NEG_INFINITY {
        return a;
    }
    let high = a.max(b);
    high + (-(a - b).abs()).exp().ln_1p()
}

/// `ln(p / (1 − p))`.
fn logit(p: f64) -> f64 {
    p.ln() - (-p).ln_1p()
}

/// A flat map around one point, good to well under 0.1% over the few hundred meters that
/// matter around a fix.
#[derive(Clone, Copy, Debug)]
struct Frame {
    lat: f64,
    lng: f64,
    /// Meters per degree of longitude at `lat`.
    east_per_degree: f64,
}

/// Signed eastward degrees on the shorter arc, including across ±180°.
fn longitude_delta(from: f64, to: f64) -> f64 {
    let delta = to - from;
    if delta > 180.0 {
        delta - 360.0
    } else if delta < -180.0 {
        delta + 360.0
    } else {
        delta
    }
}

impl Frame {
    fn at(lat: f64, lng: f64) -> Self {
        Self {
            lat,
            lng,
            east_per_degree: METERS_PER_DEGREE * lat.to_radians().cos(),
        }
    }

    /// Meters east and north of the frame's point.
    fn xy(&self, lat: f64, lng: f64) -> (f64, f64) {
        (
            longitude_delta(self.lng, lng) * self.east_per_degree,
            (lat - self.lat) * METERS_PER_DEGREE,
        )
    }

    /// Meters from the frame's point.
    fn distance(&self, lat: f64, lng: f64) -> f64 {
        let (x, y) = self.xy(lat, lng);
        x.hypot(y)
    }
}

/// The heading, degrees clockwise from north, of a step `east` meters east and `north`
/// meters north.
fn bearing(east: f64, north: f64) -> f64 {
    east.atan2(north).to_degrees().rem_euclid(360.0)
}

/// Whether a point is somewhere on the globe.
fn on_globe(lat: f64, lng: f64) -> bool {
    lat.is_finite() && lng.is_finite() && lat.abs() <= 90.0 && lng.abs() <= 180.0
}

/// The route's line, with how far along it each point is and which way each segment goes.
#[derive(Clone, Debug)]
struct Line {
    points: Vec<GeographicCoordinate>,
    /// Meters along the line from its first point to each point.
    cum: Vec<f64>,
    /// The heading of each segment (from a point to the next); none for one of no length.
    bearings: Vec<Option<f64>>,
}

/// The nearest point of part of the line to a fix.
#[derive(Clone, Copy, Debug)]
struct Nearest {
    /// Meters from the fix.
    distance: f64,
    /// Meters along the line.
    along: f64,
    /// The fix's side of the segment it is nearest: positive right of the segment's
    /// direction, negative left, 0 on its line or for a segment of no length.
    side: f64,
}

impl Line {
    /// None for fewer than two points, or any point that isn't on the globe.
    fn new(points: &[GeographicCoordinate]) -> Option<Self> {
        if points.len() < 2 || points.iter().any(|p| !on_globe(p.lat, p.lng)) {
            return None;
        }
        let mut cum = Vec::with_capacity(points.len());
        let mut bearings = Vec::with_capacity(points.len() - 1);
        cum.push(0.0);
        let mut total = 0.0;
        for pair in points.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            let length = meters_between(a.lat, a.lng, b.lat, b.lng);
            total += length;
            cum.push(total);
            bearings.push(if length > 0.0 {
                let (east, north) = Frame::at(a.lat, a.lng).xy(b.lat, b.lng);
                Some(bearing(east, north))
            } else {
                None
            });
        }
        Some(Self {
            points: points.to_vec(),
            cum,
            bearings,
        })
    }

    fn length(&self) -> f64 {
        self.cum.last().copied().unwrap_or(0.0)
    }

    /// The segments (by the index of their first point) that have any part with
    /// along-distance in `[lo, hi]`, in order.
    fn segments(&self, lo: f64, hi: f64) -> impl Iterator<Item = usize> + '_ {
        let first = self.cum.partition_point(|&c| c < lo).saturating_sub(1);
        (first..self.cum.len() - 1).take_while(move |&i| self.cum[i] <= hi)
    }

    /// The nearest point to `frame`'s point of the part of the line with along-distance in
    /// `[lo, hi]` (held to the line), the earliest of equals.
    fn nearest(&self, frame: &Frame, lo: f64, hi: f64) -> Nearest {
        self.nearest_by(frame, lo, hi, |_, _| (false, 0.0, 0.0))
    }

    /// Only break ties between projections with the same distance to within
    /// a micrometer. A match must never pull a fix onto a more distant road.
    fn nearest_by(
        &self,
        frame: &Frame,
        lo: f64,
        hi: f64,
        rank: impl Fn(usize, f64) -> (bool, f64, f64),
    ) -> Nearest {
        let hi = clamp(hi, 0.0, self.length());
        let lo = clamp(lo, 0.0, hi);
        let mut best: Option<Nearest> = None;
        let mut best_segment = 0;
        for i in self.segments(lo, hi) {
            let (start, end) = (self.cum[i], self.cum[i + 1]);
            let length = end - start;
            let (a, b) = (self.points[i], self.points[i + 1]);
            let (ax, ay) = frame.xy(a.lat, a.lng);
            let candidate = if length > 0.0 {
                // Keep the endpoints on the same side of the frame's far
                // meridian so a distant segment cannot cross the origin.
                let dx = longitude_delta(a.lng, b.lng) * frame.east_per_degree;
                let dy = (b.lat - a.lat) * METERS_PER_DEGREE;
                let squared = dx * dx + dy * dy;
                let t = if squared > 0.0 {
                    -(ax * dx + ay * dy) / squared
                } else {
                    0.0
                };
                let t_lo = ((lo - start) / length).max(0.0);
                let t_hi = ((hi - start) / length).min(1.0);
                if t_lo > t_hi {
                    continue;
                }
                let t = clamp(t, t_lo, t_hi);
                Nearest {
                    distance: (ax + t * dx).hypot(ay + t * dy),
                    along: start + t * length,
                    // The fix is at the frame's origin, (−ax, −ay) from the segment's start.
                    // East and north make a right-handed pair, so the cross product of the
                    // direction with that is negative on the right: this is its negation.
                    side: dx * ay - dy * ax,
                }
            } else if (lo..=hi).contains(&start) {
                Nearest {
                    distance: ax.hypot(ay),
                    along: start,
                    side: 0.0,
                }
            } else {
                continue;
            };
            if best.is_none_or(|best| {
                let difference = candidate.distance - best.distance;
                if difference.abs() <= 1e-6 {
                    rank(i, candidate.along) < rank(best_segment, best.along)
                } else {
                    difference < 0.0
                }
            }) {
                best_segment = i;
                best = Some(candidate);
            }
        }
        // There's always a segment in the range, which is within the line; but should
        // rounding leave none, the line's first point stands in.
        best.unwrap_or_else(|| Nearest {
            distance: frame.distance(self.points[0].lat, self.points[0].lng),
            along: 0.0,
            side: 0.0,
        })
    }
}

/// A node of the route where the tiles show at least one way off it this way of traveling
/// may take.
#[derive(Clone, Debug)]
struct Node {
    /// Meters along the route.
    along: f64,
    /// The chance of leaving the route here.
    p_leave: f64,
    /// The angle, in degrees, between the route leaving the node and the way off nearest
    /// it, at least [`Params::separation_min_deg`].
    separation_deg: f64,
    /// Where its ways off are in [`Detector::branch_headings`].
    branches: Range<usize>,
}

/// The stretch of the route's line one of its edges covers, and how wide the road is there.
#[derive(Clone, Copy, Debug)]
struct Stretch {
    edge: Option<u64>,
    /// Meters along the route of the edge's start and end.
    begin: f64,
    end: f64,
    /// The lanes the tiles count for it, each way it may be traveled; none if they don't say.
    lane_count: Option<u32>,
    /// Whether the trip may travel it both ways, so the line is the middle of the road.
    two_way: bool,
}

/// The chance of leaving the route at a node reached heading `incoming`, where the route
/// leaves heading `outgoing` and the ways off it leave heading `branches`: the share the
/// ways off have of how inviting all the ways out are, each less so the more it turns, of
/// [`Params::miss_probability`].
fn leave_probability(params: &Params, incoming: f64, outgoing: f64, branches: &[f64]) -> f64 {
    if branches.is_empty() {
        return 0.0;
    }
    let weight = |heading: f64| (-angdiff(heading, incoming) / params.branch_angle_scale_deg).exp();
    let route = weight(outgoing);
    let off: f64 = branches.iter().map(|&heading| weight(heading)).sum();
    let p = params.miss_probability * off / (route + off);
    if p.is_finite() { p } else { 0.0 }
}

/// The hazard of a transition over `meters` of travel that reaches nodes with the given
/// chances of leaving.
fn hazard(params: &Params, meters: f64, p_leaves: impl IntoIterator<Item = f64>) -> f64 {
    let stay = meters * (-params.base_hazard_per_meter).ln_1p()
        + p_leaves.into_iter().map(|p| (-p).ln_1p()).sum::<f64>();
    -stay.exp_m1()
}

/// What a fix `dt` seconds after the last counts for, as a fraction of an independent one.
fn kappa(params: &Params, dt: f64) -> f64 {
    (dt / params.correlation_seconds).min(1.0)
}

/// A heading term's value as counted: in full for OFF, discounted by `kappa` for ON, since
/// agreement with the route repeats from fix to fix as the fix's error does.
fn discounted(value: f64, kappa: f64) -> f64 {
    if value < 0.0 { kappa * value } else { value }
}

/// How far past a node, in meters, a traveler down its nearest way off, parting at
/// `separation_deg`, would be two on-route spreads from the route; held between `margin`
/// and [`Params::near_back`].
fn undecided_zone(params: &Params, sigma_on: f64, margin: f64, separation_deg: f64) -> f64 {
    clamp(
        2.0 * sigma_on / separation_deg.to_radians().sin(),
        margin,
        params.near_back,
    )
}

/// Half the road's width, in meters, on an edge with `lane_count` lanes each way it may be
/// traveled, two-way or not: the line is the middle of the road, so a two-way road's lanes
/// one way lie wholly to one side of it and a one-way road's half to each. The room beside
/// the lanes is added.
fn half_width(params: &Params, lane_count: Option<u32>, two_way: bool) -> f64 {
    let lanes = match lane_count {
        Some(lanes) if lanes > 0 => f64::from(lanes),
        _ => params.lane_count_unknown,
    };
    let share = if two_way { 1.0 } else { 0.5 };
    params.lane_width * lanes * share + params.side_allowance
}

/// The spreads across the route of one fix of accuracy `acc` on a road of half-width `h`.
#[derive(Clone, Copy, Debug)]
struct Spreads {
    /// The variance of the lane position and bias together, in square meters.
    lane_variance: f64,
    /// The most the tracked lane position may be from the line, in meters.
    bound: f64,
    /// The fix's own error, from fix to fix, in meters.
    noise: f64,
}

impl Spreads {
    fn new(params: &Params, h: f64, acc: f64) -> Self {
        let bias = params.bias_per_accuracy * acc;
        Self {
            lane_variance: h * h / 3.0 + bias * bias,
            bound: h + params.bias_bound_per_accuracy * acc,
            noise: params.lateral_noise_per_accuracy * acc + params.lateral_noise_floor,
        }
    }

    /// The spread, in meters, of an on-route fix about the line.
    fn sigma_on(&self) -> f64 {
        (self.lane_variance + self.noise * self.noise).sqrt()
    }
}

/// The tracked lane position (lane and bias together), in meters right of the line, and
/// its variance.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Lane {
    offset: f64,
    variance: f64,
}

/// The logarithm of a wild fix's density `d` meters from the route, either side.
fn ln_outlier(params: &Params, d: f64) -> f64 {
    -d / params.outlier_scale - (2.0 * params.outlier_scale).ln()
}

/// `ln((1 − ε) × exp(ln_core) + ε × exp(ln_outlier))`: a density with a share ε of wild fixes.
fn ln_with_outliers(params: &Params, ln_core: f64, ln_outlier: f64) -> f64 {
    let share = params.outlier_share;
    ln_add_exp((-share).ln_1p() + ln_core, share.ln() + ln_outlier)
}

/// The on-route side of the lateral term for a fix `y` meters right of the route, `d` from
/// it: the logarithm of its density, and the lane position after it. `lane` is the position
/// after the last fix, `dt` seconds before, or none for the first.
fn lateral_on(
    params: &Params,
    spreads: &Spreads,
    lane: Option<Lane>,
    dt: f64,
    y: f64,
    d: f64,
) -> (f64, Lane) {
    let (offset, variance) = match lane {
        None => (0.0, spreads.lane_variance),
        Some(lane) => {
            let a = (-dt / params.lane_seconds).exp();
            (
                a * lane.offset,
                a * a * lane.variance + spreads.lane_variance * (1.0 - a * a),
            )
        }
    };
    let s = variance + spreads.noise * spreads.noise;
    let innovation = y - offset;
    let ln_fits = (-params.outlier_share).ln_1p() + ln_normal(innovation, s.sqrt());
    let ln_on = ln_add_exp(ln_fits, params.outlier_share.ln() + ln_outlier(params, d));
    // The chance the fix is not wild, given it; 0 when neither explains it at all.
    let fits = if ln_on == f64::NEG_INFINITY {
        0.0
    } else {
        (ln_fits - ln_on).exp()
    };
    let gain = fits * variance / s;
    let lane = Lane {
        offset: clamp(offset + gain * innovation, -spreads.bound, spreads.bound),
        variance: (1.0 - gain) * variance,
    };
    (ln_on, lane)
}

/// The off-route side of the lateral term for a fix `d` meters from the route: its density's
/// logarithm. `last` is the last fix's distance from the route and how long before it was,
/// at `speed` (0 if unknown), or none when there is no last fix to go by; `noise` is the
/// fix's own error across the route.
fn lateral_off(params: &Params, d: f64, last: Option<(f64, f64)>, speed: f64, noise: f64) -> f64 {
    let ln_core = match last {
        None => -d / params.off_distance_scale - (2.0 * params.off_distance_scale).ln(),
        Some((last_d, dt)) => {
            let change = d - last_d;
            let sigma = (2.0 * noise * noise + (params.off_wander_rate * dt).powi(2)).sqrt();
            let reach = speed * dt + 2.0 * sigma;
            let ln_parallel = params.off_parallel.ln() + ln_normal(change, sigma);
            let ln_moving = if change.abs() <= reach {
                (-params.off_parallel).ln_1p() - (2.0 * reach).ln()
            } else {
                f64::NEG_INFINITY
            };
            ln_add_exp(ln_parallel, ln_moving)
        }
    };
    ln_with_outliers(params, ln_core, ln_outlier(params, d))
}

/// The heading term, before any discount, for travel heading `travel`, `delta_on` degrees from the nearest of the
/// route's directions, with spread `sigma`, near ways off heading `near` (none if none).
fn heading_llr(params: &Params, travel: f64, delta_on: f64, sigma: f64, near: &[f64]) -> f64 {
    let uniform = 1.0 / 360.0;
    let b = if near.is_empty() {
        uniform
    } else {
        let mean = near
            .iter()
            .map(|&heading| normal(angdiff(travel, heading), sigma))
            .sum::<f64>()
            / near.len() as f64;
        params.branch_share * mean + (1.0 - params.branch_share) * uniform
    };
    // ln((1 − parallel) × b / p_on), in logs so an underflowing p_on gives the cap.
    let ln_rest = (-params.heading_parallel).ln_1p() + b.ln() - ln_normal(delta_on, sigma);
    ln_add_exp(params.heading_parallel.ln(), ln_rest).min(params.heading_cap_off)
}

/// The identity term for a fix matched onto one of the route's edges (`hit`) or not, after
/// a fix that was (`previous_hit`) or not, near a way off or not.
fn identity_llr(params: &Params, hit: bool, previous_hit: bool, near_branch: bool) -> f64 {
    let (miss_on, miss_off) = if previous_hit {
        let on = if near_branch {
            params.identity_miss_on_after_hit_near_branch
        } else {
            params.identity_miss_on_after_hit
        };
        (on, params.identity_miss_off_after_hit)
    } else {
        (
            params.identity_miss_on_after_miss,
            params.identity_miss_off_after_miss,
        )
    };
    if hit {
        (-miss_off).ln_1p() - (-miss_on).ln_1p()
    } else {
        miss_off.ln() - miss_on.ln()
    }
}

/// An earlier fix the detector accepted.
#[derive(Clone, Copy, Debug)]
struct Accepted {
    lat: f64,
    lng: f64,
    timestamp_ms: i64,
}

/// What the detector remembers of the last fix it accepted.
#[derive(Clone, Copy, Debug)]
struct Previous {
    fix: Accepted,
    /// Its distance from the route, in meters.
    distance: f64,
}

/// The running estimate for one route. Made when navigation starts on a route, fed every fix
/// in order.
pub struct Detector {
    params: Params,
    line: Line,
    /// The nodes with ways off the route, in order along it.
    nodes: Vec<Node>,
    /// The headings of the nodes' ways off, each node's together, in the nodes' order.
    branch_headings: Vec<f64>,
    /// The IDs of the route's edges.
    route_edges: HashSet<u64>,
    /// The stretch of the line each of the route's edges covers, in order; one for the whole
    /// line, of unknown lanes and not two-way, if the context has no edges.
    stretches: Vec<Stretch>,
    /// The stretch the last fix's place is on.
    stretch: usize,
    /// The first node not yet reached.
    next_node: usize,
    /// For each node, whether a fix has been far enough past it for its nearest way off to
    /// have parted from the route; once so, for good.
    decided: Vec<bool>,
    /// Every node before this one is decided.
    decided_below: usize,
    /// The tracked lane position after the last fix; none before the first.
    lane: Option<Lane>,
    /// Meters along the route of the last fix's place.
    along: f64,
    /// A jump outside the search window awaits a second, newer fix nearby.
    pending_jump: Option<(i64, f64)>,
    previous: Option<Previous>,
    /// Whether the last fix with a matched edge was on one of the route's; true before any.
    previous_hit: bool,
    /// P(OFF) after the last fix.
    probability: f64,
    /// The last [`Params::history_len`] accepted fixes, oldest first.
    history: VecDeque<Accepted>,
    /// The last estimate, given back for a fix that isn't anywhere.
    last: Option<Estimate>,
}

impl Detector {
    /// None if the line has fewer than two points, or any point not on the globe.
    pub fn new(
        line: &[GeographicCoordinate],
        context: &RouteContext,
        mode: NavigationMode,
    ) -> Option<Self> {
        Self::with_params(line, context, Params::for_mode(mode))
    }

    /// The same, with constants of the caller's own.
    pub fn with_params(
        line: &[GeographicCoordinate],
        context: &RouteContext,
        params: Params,
    ) -> Option<Self> {
        let line = Line::new(line)?;
        let edges = context.edges();
        let last_point = line.points.len() - 1;
        let mut found: Vec<(f64, f64, f64, Vec<f64>)> = edges
            .windows(2)
            .filter_map(|pair| {
                let (edge, next) = (&pair[0], &pair[1]);
                let headings: Vec<f64> = edge
                    .branches
                    .iter()
                    .filter(|branch| branch.traversable && branch.heading.is_finite())
                    .map(|branch| branch.heading)
                    .collect();
                if headings.is_empty() {
                    return None;
                }
                let index = usize::try_from(edge.end_shape_index)
                    .unwrap_or(usize::MAX)
                    .min(last_point);
                let p_leave =
                    leave_probability(&params, edge.end_heading, next.begin_heading, &headings);
                let separation_deg = headings
                    .iter()
                    .map(|&heading| angdiff(heading, next.begin_heading))
                    .fold(f64::INFINITY, f64::min)
                    .max(params.separation_min_deg);
                Some((line.cum[index], p_leave, separation_deg, headings))
            })
            .collect();
        // In route order already for any context `parse_context` accepts; sorted anyway, so
        // that one made otherwise can't stall the forward-only pointer.
        found.sort_by(|a, b| a.0.total_cmp(&b.0));
        let along_at =
            |index: u32| line.cum[usize::try_from(index).unwrap_or(usize::MAX).min(last_point)];
        let mut stretches: Vec<Stretch> = edges
            .iter()
            .map(|edge| Stretch {
                edge: Some(edge.id),
                begin: along_at(edge.begin_shape_index),
                end: along_at(edge.end_shape_index),
                lane_count: edge.lane_count,
                two_way: edge.two_way,
            })
            .collect();
        if stretches.is_empty() {
            stretches.push(Stretch {
                edge: None,
                begin: 0.0,
                end: line.length(),
                lane_count: None,
                two_way: false,
            });
        }
        let mut nodes = Vec::with_capacity(found.len());
        let mut branch_headings = Vec::new();
        for (along, p_leave, separation_deg, headings) in found {
            let start = branch_headings.len();
            branch_headings.extend(headings);
            nodes.push(Node {
                along,
                p_leave,
                separation_deg,
                branches: start..branch_headings.len(),
            });
        }
        Some(Self {
            history: VecDeque::with_capacity(params.history_len),
            probability: params.p_initial,
            params,
            line,
            decided: vec![false; nodes.len()],
            nodes,
            branch_headings,
            route_edges: edges.iter().map(|edge| edge.id).collect(),
            stretches,
            stretch: 0,
            next_node: 0,
            decided_below: 0,
            lane: None,
            along: 0.0,
            pending_jump: None,
            previous: None,
            previous_hit: true,
            last: None,
        })
    }

    /// The estimate before any fix: the initial belief, with no evidence.
    fn initial(&self) -> Estimate {
        let p = self.params.p_initial;
        Estimate {
            probability: p,
            level: self.level(p),
            prior: p,
            hazard: 0.0,
            floor: 0.0,
            terms: Terms {
                lateral: 0.0,
                heading: None,
                identity: None,
                matched: None,
            },
            evidence: 0.0,
            distance_meters: 0.0,
            lateral_meters: 0.0,
            lane_offset_meters: 0.0,
            half_width_meters: 0.0,
            along_meters: 0.0,
            near_branch: false,
            edge_on_route: None,
            heading_source: None,
            matched_distance_meters: None,
        }
    }

    /// Moves the stretch pointer to the stretch whose part of the line holds `along`: the
    /// later of two where they meet, and the first or last if it is beyond them all.
    fn move_to_stretch(&mut self, along: f64) {
        let last = self.stretches.len() - 1;
        while self.stretch < last && along >= self.stretches[self.stretch].end {
            self.stretch += 1;
        }
        while self.stretch > 0 && along < self.stretches[self.stretch].begin {
            self.stretch -= 1;
        }
    }

    fn level(&self, probability: f64) -> Level {
        if probability >= self.params.commit_threshold {
            Level::OffRoute
        } else if probability >= self.params.suspect_threshold {
            Level::Suspect
        } else {
            Level::OnRoute
        }
    }

    /// The estimate after `observation`, the next fix of the trip.
    ///
    /// Invalid coordinates and observations no newer than the last one
    /// leave the estimate unchanged. A possible relocation waits for confirmation.
    pub fn update(&mut self, observation: &Observation) -> Estimate {
        self.try_update(observation)
            .unwrap_or_else(|| self.current_estimate())
    }

    pub(crate) fn current_estimate(&self) -> Estimate {
        self.last.unwrap_or_else(|| self.initial())
    }

    /// Returns only fresh evidence, leaving retained state out of per-fix logs.
    pub(crate) fn try_update(&mut self, observation: &Observation) -> Option<Estimate> {
        let o = observation;
        let last_time = self
            .pending_jump
            .map(|(time, _)| time)
            .or_else(|| self.previous.map(|p| p.fix.timestamp_ms));
        if !on_globe(o.lat, o.lng) || last_time.is_some_and(|time| o.timestamp_ms <= time) {
            return None;
        }
        let params = &self.params;

        // 0. Inputs.
        let acc = if o.horizontal_accuracy.is_finite() && o.horizontal_accuracy > 0.0 {
            clamp(
                o.horizontal_accuracy,
                params.accuracy_min,
                params.accuracy_max,
            )
        } else {
            params.accuracy_unknown
        };
        let frame = Frame::at(o.lat, o.lng);
        let first = self.previous.is_none();
        let (dt, gap, moved) = match self.previous {
            Some(previous) => {
                let gap = o.timestamp_ms.saturating_sub(previous.fix.timestamp_ms) as f64 / 1000.0;
                (
                    clamp(gap, 0.0, params.dt_max),
                    gap,
                    Some(frame.distance(previous.fix.lat, previous.fix.lng)),
                )
            }
            None => (1.0, 0.0, None),
        };
        let reported_speed = o.speed.filter(|s| s.is_finite() && *s >= 0.0);
        let speed = reported_speed.or_else(|| moved.filter(|_| gap > 0.0).map(|m| m / gap));
        let travel = if reported_speed.is_some_and(|s| s < params.heading_min_speed) {
            None
        } else if let Some(course) = o
            .course
            .filter(|c| c.is_finite())
            .filter(|_| speed.is_none_or(|s| s >= params.heading_min_speed))
        {
            Some((course.rem_euclid(360.0), HeadingSource::Course))
        } else {
            let least = params.displacement_min.max(2.0 * acc);
            self.history.iter().rev().find_map(|earlier| {
                let age = o.timestamp_ms.saturating_sub(earlier.timestamp_ms) as f64 / 1000.0;
                let (x, y) = frame.xy(earlier.lat, earlier.lng);
                (age > 0.0
                    && age <= params.displacement_max_age_seconds
                    && x.hypot(y) >= least.max(age * params.heading_min_speed))
                .then(|| (bearing(-x, -y), HeadingSource::Displacement))
            })
        };

        // 1. Projection. Inferred speed helps when fixes are sparse, but
        // a GPS jump alone must not expand the search beyond the initial window.
        let expected_movement = speed.unwrap_or(0.0) * dt;
        let forward = if first {
            params.window_forward_first
        } else {
            let window = params
                .window_forward_min
                .max(2.0 * expected_movement + params.window_forward_slack + acc);
            if reported_speed.is_some() {
                window
            } else {
                window.min(params.window_forward_first)
            }
        };
        let lo = self.along - params.window_back;
        let mut hi = self.along + forward;
        let expected = self.along + expected_movement.min(forward);
        let matched_edge = o.matched.and_then(|m| m.edge);
        let rank = |i: usize, along: f64| {
            // At a retraced segment, favor the matching directed edge, then
            // the direction of travel and finally the expected progress.
            let stretch = self
                .stretches
                .partition_point(|s| s.end <= self.line.cum[i]);
            let edge = self.stretches.get(stretch).and_then(|s| s.edge);
            let mismatch = matched_edge.is_some() && edge != matched_edge;
            let turn = travel
                .zip(self.line.bearings[i])
                .map_or(180.0, |((heading, _), road)| angdiff(heading, road));
            (mismatch, turn, (along - expected).abs())
        };
        let mut nearest = self.line.nearest_by(&frame, lo, hi, rank);
        let pending = self.pending_jump.take();
        if nearest.distance > params.relocate_distance {
            let ahead = self.line.nearest_by(&frame, lo, f64::INFINITY, rank);
            if ahead.distance < params.relocate_ratio * nearest.distance {
                // Keep the old progress and node decisions intact until a
                // second observation confirms the new stretch of road.
                let Some((_, proposed)) = pending else {
                    self.pending_jump = Some((o.timestamp_ms, ahead.along));
                    return None;
                };
                // Conflicting suggestions still yield local evidence. A run
                // of wild fixes cannot keep the detector waiting forever.
                if (proposed - params.window_back..=proposed + forward).contains(&ahead.along) {
                    nearest = ahead;
                    hi = f64::INFINITY;
                }
            }
        }
        let (d, along) = (nearest.distance, nearest.along);
        // Right of the route's direction is positive; on its line, right.
        let y = if nearest.side < 0.0 { -d } else { d };
        self.move_to_stretch(along);
        let params = &self.params;
        let stretch = self.stretches[self.stretch];
        let h = half_width(params, stretch.lane_count, stretch.two_way);
        let spreads = Spreads::new(params, h, acc);

        // 2. Transition.
        let margin = clamp(acc, params.margin_min, params.margin_max);
        let meters = if first {
            0.0
        } else {
            (along - self.along).max(0.0)
        };
        let reached_from = self.next_node;
        while self
            .nodes
            .get(self.next_node)
            .is_some_and(|node| node.along <= along + margin)
        {
            self.next_node += 1;
        }
        let hazard = hazard(
            params,
            meters,
            self.nodes[reached_from..self.next_node]
                .iter()
                .map(|node| node.p_leave),
        );
        let rejoin = (params.rejoin_per_second * dt).min(1.0);
        let p = self.probability;
        let prior = p * (1.0 - rejoin) + (1.0 - p) * hazard;

        // Undecided nodes: reached, and never yet far enough past for their nearest way off
        // to have parted from the route by two spreads. No zone is longer than `near_back`,
        // so every node that far behind is decided; and once decided, a node stays so.
        let sigma_on = spreads.sigma_on();
        self.decided_below = self.decided_below.max(
            self.nodes
                .partition_point(|node| node.along <= along - params.near_back)
                .min(self.next_node),
        );
        let mut stay = 0.0;
        for (node, decided) in self.nodes[self.decided_below..self.next_node]
            .iter()
            .zip(&mut self.decided[self.decided_below..self.next_node])
        {
            if *decided {
                continue;
            }
            if along - node.along >= undecided_zone(params, sigma_on, margin, node.separation_deg) {
                *decided = true;
            } else {
                stay += (-node.p_leave).ln_1p();
            }
        }
        let floor = -f64::exp_m1(stay);
        let prior = prior.max(floor);

        // 3. Near nodes.
        let near_start = self
            .nodes
            .partition_point(|node| node.along < along - params.near_back);
        let near_end = self
            .nodes
            .partition_point(|node| node.along <= along + margin)
            .max(near_start);
        let near_branch = near_end > near_start;
        let near: &[f64] = if near_branch {
            &self.branch_headings
                [self.nodes[near_start].branches.start..self.nodes[near_end - 1].branches.end]
        } else {
            &[]
        };

        // 4. Lateral.
        let (ln_on, lane) = lateral_on(params, &spreads, self.lane, dt, y, d);
        let last = self
            .previous
            .filter(|_| gap <= params.lateral_reset_seconds)
            .map(|previous| (previous.distance, dt));
        let ln_off = lateral_off(params, d, last, speed.unwrap_or(0.0), spreads.noise);
        let lateral = ln_off - ln_on;
        let kappa = kappa(params, dt);

        // 6. Heading.
        let heading_source = travel.map(|(_, source)| source);
        let heading = travel.and_then(|(travel, source)| {
            let at_speed = speed.unwrap_or(params.heading_min_speed);
            let mut sigma = params.heading_sigma_base
                + params.heading_sigma_speed
                    * (params.heading_min_speed / at_speed.max(params.heading_min_speed));
            if source == HeadingSource::Displacement {
                sigma += params.heading_sigma_displacement_extra;
            }
            let w = params
                .bearing_window_max
                .min(params.bearing_window_base + acc);
            let delta_on = self
                .line
                .segments(along - w, along + w)
                .filter_map(|i| self.line.bearings[i])
                .map(|route| angdiff(travel, route))
                .reduce(f64::min)?;
            Some(discounted(
                heading_llr(params, travel, delta_on, sigma, near),
                kappa,
            ))
        });

        // 7. Identity.
        let hit = o
            .matched
            .and_then(|matched| matched.edge)
            .map(|edge| self.route_edges.contains(&edge));
        let identity = hit.map(|hit| identity_llr(params, hit, self.previous_hit, near_branch));

        // 7b. The matcher's position, against the same part of the route as the fix.
        let matched_distance = o
            .matched
            .filter(|matched| on_globe(matched.lat, matched.lng))
            .map(|matched| {
                self.line
                    .nearest(&Frame::at(matched.lat, matched.lng), lo, hi)
                    .distance
            });
        let matched = matched_distance.map(|distance| {
            if distance > params.matched_far_meters {
                params.matched_far_llr
            } else {
                0.0
            }
        });

        // 8. Posterior.
        let sum =
            lateral + heading.unwrap_or(0.0) + identity.unwrap_or(0.0) + matched.unwrap_or(0.0);
        let evidence = clamp(sum, -params.evidence_cap_on, params.evidence_cap_off);
        let log_odds = clamp(
            logit(prior) + evidence,
            -params.log_odds_limit,
            params.log_odds_limit,
        );
        let probability = 1.0 / (1.0 + (-log_odds).exp());

        let estimate = Estimate {
            probability,
            level: self.level(probability),
            prior,
            hazard,
            floor,
            terms: Terms {
                lateral,
                heading,
                identity,
                matched,
            },
            evidence,
            distance_meters: d,
            lateral_meters: y,
            lane_offset_meters: lane.offset,
            half_width_meters: h,
            along_meters: along,
            near_branch,
            edge_on_route: hit,
            heading_source,
            matched_distance_meters: matched_distance,
        };
        let fix = Accepted {
            lat: o.lat,
            lng: o.lng,
            timestamp_ms: o.timestamp_ms,
        };
        self.along = along;
        self.lane = Some(lane);
        self.previous = Some(Previous { fix, distance: d });
        if let Some(hit) = hit {
            self.previous_hit = hit;
        }
        self.probability = probability;
        // A displacement supplies one heading. Start the next baseline
        // here so a solitary noisy fix cannot vote on every later update.
        if heading_source == Some(HeadingSource::Displacement)
            || reported_speed.is_some_and(|s| s < params.heading_min_speed)
        {
            self.history.clear();
        }
        if self.params.history_len > 0 {
            if self.history.len() >= self.params.history_len {
                self.history.pop_front();
            }
            self.history.push_back(fix);
        }
        self.last = Some(estimate);
        Some(estimate)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::api::route_context::{RouteBranch, RouteEdge};
    use std::fmt::Write as _;

    /// Where the synthetic worlds are: Seattle's latitude, so a degree of longitude is as
    /// short as it is there.
    const ORIGIN: (f64, f64) = (47.6, -122.3);

    const START_MS: i64 = 1_763_000_000_000;

    /// An edge ID no route here has: the matcher's answer for a road off the route.
    const OFF_EDGE: u64 = 99;

    /// The point `east` and `north` meters from the origin.
    fn at((east, north): (f64, f64)) -> GeographicCoordinate {
        GeographicCoordinate {
            lat: ORIGIN.0 + north / METERS_PER_DEGREE,
            lng: ORIGIN.1 + east / (METERS_PER_DEGREE * ORIGIN.0.to_radians().cos()),
        }
    }

    fn line(points: &[(f64, f64)]) -> Vec<GeographicCoordinate> {
        points.iter().copied().map(at).collect()
    }

    fn heading_of(a: (f64, f64), b: (f64, f64)) -> f64 {
        bearing(b.0 - a.0, b.1 - a.1)
    }

    /// One edge of a synthetic route: its ID, the points it runs between, the ways off at
    /// its end (heading, traversable), its lane count and whether it is two-way.
    pub(crate) struct EdgeSpec {
        id: u64,
        begin: u32,
        end: u32,
        branches: Vec<(f64, bool)>,
        lane_count: Option<u32>,
        two_way: bool,
    }

    /// An edge of a two-way road with one lane each way.
    pub(crate) fn edge(id: u64, begin: u32, end: u32, branches: &[(f64, bool)]) -> EdgeSpec {
        EdgeSpec {
            id,
            begin,
            end,
            branches: branches.to_vec(),
            lane_count: Some(1),
            two_way: true,
        }
    }

    impl EdgeSpec {
        /// The same edge with this lane count and two-way-ness.
        fn lanes(self, lane_count: Option<u32>, two_way: bool) -> Self {
            Self {
                lane_count,
                two_way,
                ..self
            }
        }
    }

    /// The context of a route along `points` made of `edges`, which must cover them; each
    /// edge's headings are its first and last segments'.
    fn context(points: &[(f64, f64)], edges: &[EdgeSpec]) -> RouteContext {
        RouteContext::new(
            edges
                .iter()
                .map(|e| {
                    let (b, n) = (e.begin as usize, e.end as usize);
                    let (begin_heading, end_heading) = if n > b {
                        (
                            heading_of(points[b], points[b + 1]),
                            heading_of(points[n - 1], points[n]),
                        )
                    } else {
                        (0.0, 0.0)
                    };
                    RouteEdge {
                        id: e.id,
                        begin_shape_index: e.begin,
                        end_shape_index: e.end,
                        length_meters: (b..n)
                            .map(|i| {
                                let (p, q) = (points[i], points[i + 1]);
                                (q.0 - p.0).hypot(q.1 - p.1)
                            })
                            .sum(),
                        begin_heading,
                        end_heading,
                        road_class: "residential".into(),
                        road_use: "road".into(),
                        lane_count: e.lane_count,
                        two_way: e.two_way,
                        branches: e
                            .branches
                            .iter()
                            .map(|&(heading, traversable)| RouteBranch {
                                heading,
                                traversable,
                                road_class: "residential".into(),
                                road_use: "road".into(),
                            })
                            .collect(),
                    }
                })
                .collect(),
        )
    }

    /// The context of a route along `line`, a real one's included, made of `edges`, which
    /// must cover it, as [`context`] makes one: for tests elsewhere that navigate a route
    /// with a context of their own making.
    pub(crate) fn context_along(line: &[GeographicCoordinate], edges: &[EdgeSpec]) -> RouteContext {
        let frame = Frame::at(line[0].lat, line[0].lng);
        let points: Vec<(f64, f64)> = line.iter().map(|p| frame.xy(p.lat, p.lng)).collect();
        context(&points, edges)
    }

    /// A synthetic route and how it's traveled.
    struct World {
        points: Vec<(f64, f64)>,
        context: RouteContext,
        mode: NavigationMode,
    }

    impl World {
        fn new(points: &[(f64, f64)], edges: &[EdgeSpec]) -> Self {
            Self {
                points: points.to_vec(),
                context: context(points, edges),
                mode: NavigationMode::Driving,
            }
        }

        fn detector(&self) -> Detector {
            Detector::new(&line(&self.points), &self.context, self.mode).unwrap()
        }

        fn params(&self) -> Params {
            Params::for_mode(self.mode)
        }
    }

    /// 2.4 km due north, one edge (ID 1), no ways off.
    fn straight() -> World {
        World::new(&[(0.0, 0.0), (0.0, 2400.0)], &[edge(1, 0, 1, &[])])
    }

    /// 400 m north (edge 1), then right, 400 m east (edge 2); at the corner, a way off
    /// straight on, north.
    fn corner() -> World {
        World::new(
            &[(0.0, 0.0), (0.0, 400.0), (400.0, 400.0)],
            &[edge(1, 0, 1, &[(0.0, true)]), edge(2, 1, 2, &[])],
        )
    }

    /// Due north, with a fork 300 m in: a way off 20° to the right (edge 1, then edge 2).
    fn fork() -> World {
        World::new(
            &[(0.0, 0.0), (0.0, 300.0), (0.0, 2500.0)],
            &[edge(1, 0, 1, &[(20.0, true)]), edge(2, 1, 2, &[])],
        )
    }

    /// A small deterministic generator, for the fixes' noise.
    struct Noise(u64);

    impl Noise {
        /// Uniform in [-1, 1).
        fn next(&mut self) -> f64 {
            self.0 = self
                .0
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            (self.0 >> 11) as f64 / (1u64 << 52) as f64 - 1.0
        }
    }

    /// A polyline the traveler follows, in local meters.
    struct Path {
        points: Vec<(f64, f64)>,
        cum: Vec<f64>,
    }

    impl Path {
        fn new(points: &[(f64, f64)]) -> Self {
            let mut cum = vec![0.0];
            for pair in points.windows(2) {
                let (a, b) = (pair[0], pair[1]);
                cum.push(cum.last().unwrap() + (b.0 - a.0).hypot(b.1 - a.1));
            }
            Self {
                points: points.to_vec(),
                cum,
            }
        }

        fn length(&self) -> f64 {
            *self.cum.last().unwrap()
        }

        /// The place `s` meters along (held to the path), and the direction of travel that
        /// brought the traveler there (the first segment's at the start).
        fn at(&self, s: f64) -> ((f64, f64), f64) {
            let s = s.clamp(0.0, self.length());
            let segments = self.points.len() - 1;
            let mut i = (0..segments)
                .find(|&i| self.cum[i + 1] >= s && self.cum[i + 1] > self.cum[i])
                .unwrap_or(segments.saturating_sub(1));
            if s == 0.0 {
                i = (0..segments)
                    .find(|&i| self.cum[i + 1] > self.cum[i])
                    .unwrap_or(0);
            }
            let (a, b) = (self.points[i], self.points[i + 1]);
            let length = self.cum[i + 1] - self.cum[i];
            let t = if length > 0.0 {
                (s - self.cum[i]) / length
            } else {
                0.0
            };
            (
                (a.0 + t * (b.0 - a.0), a.1 + t * (b.1 - a.1)),
                heading_of(a, b),
            )
        }
    }

    /// How a synthetic trip goes.
    struct Trip<'a> {
        path: &'a [(f64, f64)],
        /// Meters per second, by meters along the path.
        speed: &'a dyn Fn(f64) -> f64,
        count: usize,
        accuracy: f64,
        /// Meters to the right of the direction of travel.
        offset: f64,
        /// Up to 3 m each way, east and north, from this seed.
        noise: Option<u64>,
        /// Whether fixes carry a course (the direction of travel).
        course: bool,
    }

    impl Trip<'_> {
        fn along<'a>(
            path: &'a [(f64, f64)],
            speed: &'a dyn Fn(f64) -> f64,
            count: usize,
        ) -> Trip<'a> {
            Trip {
                path,
                speed,
                count,
                accuracy: 5.0,
                offset: 0.0,
                noise: None,
                course: true,
            }
        }
    }

    /// A synthetic fix, and where along the path and where on the ground it truly was.
    #[derive(Clone, Copy, Debug)]
    struct Fix {
        observation: Observation,
        along: f64,
        position: (f64, f64),
    }

    /// What the matcher is told of a synthetic fix, to choose where it puts it.
    #[derive(Clone, Copy, Debug)]
    struct Seen {
        /// The fix's number.
        i: usize,
        /// Meters along the path.
        along: f64,
        /// Where the traveler truly is, and where the fix puts them, in local meters.
        truth: (f64, f64),
        seen: (f64, f64),
    }

    /// The matcher's answer `edge` at `position`, in local meters.
    fn matched_at(position: (f64, f64), edge: u64) -> Option<Matched> {
        let point = at(position);
        Some(Matched {
            lat: point.lat,
            lng: point.lng,
            edge: Some(edge),
        })
    }

    /// The point of the polyline `points` nearest `p`, in local meters.
    fn project(points: &[(f64, f64)], p: (f64, f64)) -> (f64, f64) {
        points
            .windows(2)
            .map(|pair| {
                let (a, b) = (pair[0], pair[1]);
                let (dx, dy) = (b.0 - a.0, b.1 - a.1);
                let squared = dx * dx + dy * dy;
                let t = if squared > 0.0 {
                    (((p.0 - a.0) * dx + (p.1 - a.1) * dy) / squared).clamp(0.0, 1.0)
                } else {
                    0.0
                };
                (a.0 + t * dx, a.1 + t * dy)
            })
            .min_by(|a, b| {
                let distance = |q: &(f64, f64)| (q.0 - p.0).hypot(q.1 - p.1);
                distance(a).total_cmp(&distance(b))
            })
            .unwrap()
    }

    /// The matcher's answer `edge`, at the fix's place on the polyline `points` (the route,
    /// for a route edge).
    fn matched_onto(points: &[(f64, f64)], seen: &Seen, edge: u64) -> Option<Matched> {
        matched_at(project(points, seen.seen), edge)
    }

    /// Fixes a second apart along `trip`'s path, each matched as `matched` says.
    fn fixes(trip: &Trip, matched: &dyn Fn(&Seen) -> Option<Matched>) -> Vec<Fix> {
        let path = Path::new(trip.path);
        let mut noise = trip.noise.map(Noise);
        let mut s = 0.0;
        (0..trip.count)
            .map(|i| {
                let speed = (trip.speed)(s);
                let ((east, north), course) = path.at(s);
                let (sin, cos) = course.to_radians().sin_cos();
                let mut ground = (east + trip.offset * cos, north - trip.offset * sin);
                if let Some(noise) = noise.as_mut() {
                    ground.0 += 3.0 * noise.next();
                    ground.1 += 3.0 * noise.next();
                }
                let point = at(ground);
                let seen = Seen {
                    i,
                    along: s,
                    truth: (east, north),
                    seen: ground,
                };
                let fix = Fix {
                    observation: Observation {
                        lat: point.lat,
                        lng: point.lng,
                        horizontal_accuracy: trip.accuracy,
                        course: trip.course.then_some(course),
                        speed: Some(speed),
                        timestamp_ms: START_MS + 1000 * i as i64,
                        matched: matched(&seen),
                    },
                    along: s,
                    position: (east, north),
                };
                s += speed;
                fix
            })
            .collect()
    }

    /// Moves a fix `east` and `north` meters.
    fn displace(fix: &mut Fix, east: f64, north: f64) {
        let o = &mut fix.observation;
        o.lat += north / METERS_PER_DEGREE;
        o.lng += east / (METERS_PER_DEGREE * o.lat.to_radians().cos());
    }

    fn term(value: Option<f64>) -> String {
        value.map_or_else(|| "    -".into(), |v| format!("{v:>6.2}"))
    }

    /// The per-fix table printed when a scenario fails, or asked for.
    fn table(fixes: &[Fix], estimates: &[Estimate], rows: Range<usize>) -> String {
        let mut out = String::from(
            "  fix    path    proj      y   lane     h    prior  floor   lat  head  ident match   evid     prob  level\n",
        );
        for (i, e) in estimates.iter().enumerate().take(rows.end).skip(rows.start) {
            let _ = writeln!(
                out,
                "{i:>5} {:>7.1} {:>7.1} {:>6.1} {:>6.1} {:>5.1} {:>8.5} {:>6.4} {:>5.2} {} {} {}  {:>5.2} {:>8.5}  {:?}",
                fixes.get(i).map_or(f64::NAN, |f| f.along),
                e.along_meters,
                e.lateral_meters,
                e.lane_offset_meters,
                e.half_width_meters,
                e.prior,
                e.floor,
                e.terms.lateral,
                term(e.terms.heading),
                term(e.terms.identity),
                term(e.terms.matched),
                e.evidence,
                e.probability,
                e.level,
            );
        }
        out
    }

    /// Checks one estimate's bookkeeping: everything finite, the evidence the clamped sum
    /// of the terms, and the posterior's log-odds the prior's plus the evidence, clamped.
    fn check_bookkeeping(params: &Params, e: &Estimate) -> Result<(), String> {
        let numbers = [
            e.probability,
            e.prior,
            e.hazard,
            e.floor,
            e.evidence,
            e.distance_meters,
            e.lateral_meters,
            e.lane_offset_meters,
            e.half_width_meters,
            e.along_meters,
            e.terms.lateral,
            e.terms.heading.unwrap_or(0.0),
            e.terms.identity.unwrap_or(0.0),
            e.terms.matched.unwrap_or(0.0),
            e.matched_distance_meters.unwrap_or(0.0),
        ];
        if numbers.iter().any(|n| !n.is_finite()) {
            return Err(format!("not finite: {e:?}"));
        }
        if e.prior < e.floor {
            return Err(format!("prior {} below the floor {}", e.prior, e.floor));
        }
        if e.terms.matched.is_some() != e.matched_distance_meters.is_some() {
            return Err("a matched term without a matched distance, or the other way".into());
        }
        if e.lateral_meters.abs() != e.distance_meters {
            return Err(format!(
                "lateral {} isn't the distance {} either side",
                e.lateral_meters, e.distance_meters
            ));
        }
        let bound = e.half_width_meters + params.bias_bound_per_accuracy * params.accuracy_max;
        if e.lane_offset_meters.abs() > bound {
            return Err(format!(
                "lane offset {} beyond any bound {bound}",
                e.lane_offset_meters
            ));
        }
        let sum = e.terms.lateral
            + e.terms.heading.unwrap_or(0.0)
            + e.terms.identity.unwrap_or(0.0)
            + e.terms.matched.unwrap_or(0.0);
        let evidence = sum.clamp(-params.evidence_cap_on, params.evidence_cap_off);
        if (e.evidence - evidence).abs() > 1e-9 {
            return Err(format!("evidence {} isn't {evidence}", e.evidence));
        }
        let expected =
            (logit(e.prior) + e.evidence).clamp(-params.log_odds_limit, params.log_odds_limit);
        if (logit(e.probability) - expected).abs() > 1e-9 {
            return Err(format!(
                "log-odds {} isn't {expected}",
                logit(e.probability)
            ));
        }
        let level = if e.probability >= params.commit_threshold {
            Level::OffRoute
        } else if e.probability >= params.suspect_threshold {
            Level::Suspect
        } else {
            Level::OnRoute
        };
        if e.level != level {
            return Err(format!("level {:?} isn't {level:?}", e.level));
        }
        Ok(())
    }

    /// Feeds `fixes` to a new detector for `world`, twice, checking that both runs agree
    /// and that every estimate's bookkeeping holds.
    fn run(world: &World, fixes: &[Fix]) -> Vec<Estimate> {
        let once = || {
            let mut detector = world.detector();
            fixes
                .iter()
                .map(|fix| detector.update(&fix.observation))
                .collect::<Vec<_>>()
        };
        let estimates = once();
        assert_eq!(estimates, once(), "two runs over the same fixes differ");
        let params = world.params();
        for (i, e) in estimates.iter().enumerate() {
            if let Err(error) = check_bookkeeping(&params, e) {
                panic!(
                    "fix {i}: {error}\n{}",
                    table(fixes, &estimates, i.saturating_sub(5)..i + 5)
                );
            }
        }
        estimates
    }

    fn peak(estimates: &[Estimate]) -> f64 {
        estimates.iter().map(|e| e.probability).fold(0.0, f64::max)
    }

    /// The first fix from `from` on at `level` or above.
    fn first_at(estimates: &[Estimate], from: usize, level: Level) -> Option<usize> {
        let rank = |level: Level| match level {
            Level::OnRoute => 0,
            Level::Suspect => 1,
            Level::OffRoute => 2,
        };
        (from..estimates.len()).find(|&i| rank(estimates[i].level) >= rank(level))
    }

    // A. The terms, one at a time.

    /// The road's half-width: a two-way road's lanes one way lie to one side of the line, a
    /// one-way road's half to each; an unknown or zero count is one lane; riders and walkers
    /// have room beside the lanes.
    #[test]
    fn the_half_width_is_the_lanes_one_way_beside_the_line() {
        let driving = Params::for_mode(NavigationMode::Driving);
        let close = |a: f64, b: f64| (a - b).abs() < 1e-12;
        assert!(close(half_width(&driving, Some(1), true), 3.7));
        assert!(close(half_width(&driving, Some(2), true), 7.4));
        assert!(close(half_width(&driving, Some(4), false), 7.4));
        assert!(close(half_width(&driving, Some(1), false), 1.85));
        assert!(close(half_width(&driving, None, true), 3.7));
        assert!(close(half_width(&driving, Some(0), true), 3.7));
        assert!(close(half_width(&driving, None, false), 1.85));
        let cycling = Params::for_mode(NavigationMode::Cycling);
        assert!(close(half_width(&cycling, Some(1), true), 5.7));
        let walking = Params::for_mode(NavigationMode::Walking);
        assert!(close(half_width(&walking, Some(1), true), 7.7));
        // At 5 m accuracy on a two-way road, one lane each way: σ_ℓ² = 3.7²/3 + 2.5²,
        // bound = 3.7 + 2.5, σ_e = 2.5, and σ_on = √(σ_ℓ² + σ_e²) = 4.13 m.
        let spreads = Spreads::new(&driving, 3.7, 5.0);
        assert!(close(spreads.lane_variance, 3.7 * 3.7 / 3.0 + 6.25));
        assert!(close(spreads.bound, 6.2));
        assert!(close(spreads.noise, 2.5));
        assert!((spreads.sigma_on() - 4.131).abs() < 1e-3);
    }

    /// Fixes a second apart going north along `straight()` at `speed`, the `i`th `offsets[i]`
    /// meters east (right of the route), with a course, at 5 m accuracy, unmatched.
    fn sideways(offsets: &[f64], speed: f64) -> Vec<Fix> {
        offsets
            .iter()
            .enumerate()
            .map(|(i, &east)| {
                let north = 100.0 + speed * i as f64;
                let point = at((east, north));
                Fix {
                    observation: Observation {
                        lat: point.lat,
                        lng: point.lng,
                        horizontal_accuracy: 5.0,
                        course: Some(0.0),
                        speed: Some(speed),
                        timestamp_ms: START_MS + 1000 * i as i64,
                        matched: None,
                    },
                    along: north,
                    position: (east, north),
                }
            })
            .collect()
    }

    fn lateral_terms(estimates: &[Estimate]) -> Vec<f64> {
        estimates.iter().map(|e| e.terms.lateral).collect()
    }

    /// The side of the route a fix is on: right of its direction is positive, and a fix on
    /// the line counts as right.
    #[test]
    fn the_lateral_offset_is_signed_right_of_the_route() {
        let world = straight();
        let estimates = run(&world, &sideways(&[0.0, 6.0, -6.0], 15.0));
        assert_eq!(estimates[0].lateral_meters, estimates[0].distance_meters);
        assert!(estimates[0].lateral_meters >= 0.0);
        assert!((estimates[1].lateral_meters - 6.0).abs() < 0.01);
        assert!((estimates[2].lateral_meters + 6.0).abs() < 0.01);
        // Going the other way round: a route due south, a fix to the west is on its right.
        let points = [(0.0, 2400.0), (0.0, 0.0)];
        let south = World::new(&points, &[edge(1, 0, 1, &[])]);
        let mut detector = south.detector();
        // Starting 2.3 km along this route needs a confirming fix.
        let fix = sideways(&[-6.0], 15.0)[0].observation;
        detector.update(&fix);
        let e = detector.update(&Observation {
            timestamp_ms: fix.timestamp_ms + 1000,
            ..fix
        });
        assert!((e.lateral_meters - 6.0).abs() < 0.01, "{e:?}");
    }

    /// The lateral term, fix by fix, on a two-way street with one lane each way (h = 3.7 m)
    /// at 5 m accuracy (bound 6.2 m).
    #[test]
    fn the_lateral_term_reads_a_steady_offset_as_a_lane_and_a_move_as_leaving() {
        let world = straight();
        let params = world.params();
        let h = 3.7;
        let bound = h + params.bias_bound_per_accuracy * 5.0;

        // The first fix, on the line: for ON.
        let first = run(&world, &sideways(&[0.0], 15.0))[0];
        println!("first fix at y = 0: lateral {:.4}", first.terms.lateral);
        assert!(first.terms.lateral < 0.0);
        assert_eq!(first.half_width_meters, h);

        // 100 m out for 200 fixes: the lane position never leaves the bound.
        let far = run(&world, &sideways(&[100.0; 200], 15.0));
        let widest = far
            .iter()
            .map(|e| e.lane_offset_meters.abs())
            .fold(0.0, f64::max);
        println!(
            "y = 100 for 200 fixes: largest |lane offset| {widest:.4} (bound {bound}); lateral \
             first {:.3}, second {:.3}, last {:.3}",
            far[0].terms.lateral, far[1].terms.lateral, far[199].terms.lateral
        );
        assert!(widest <= bound + 1e-12);

        // 0.8 h out for 120 fixes: a lane; after the first ten, no evidence for OFF on
        // average, and the lane position comes to the offset.
        let y = 0.8 * h;
        let lane = run(&world, &sideways(&[y; 120], 15.0));
        let terms = lateral_terms(&lane);
        let mean = terms[10..].iter().sum::<f64>() / (terms.len() - 10) as f64;
        let last = lane[119];
        println!(
            "y = 0.8 h = {y:.2} for 120 fixes: lateral at fixes 0..12 {:?}; mean from fix 10 \
             {mean:.4}; lane offset at 10 {:.3}, at 119 {:.3}",
            terms[..12]
                .iter()
                .map(|t| format!("{t:.3}"))
                .collect::<Vec<_>>(),
            lane[10].lane_offset_meters,
            last.lane_offset_meters,
        );
        assert!(mean <= 0.0);
        assert!((last.lane_offset_meters - y).abs() < 0.5, "{last:?}");

        // 8 m beyond the bound: for OFF from the fourth fix on.
        let y = bound + 8.0;
        let beyond = run(&world, &sideways(&vec![y; 60], 15.0));
        let terms = lateral_terms(&beyond);
        println!(
            "y = bound + 8 = {y:.1}: lateral at fixes 0..8 {:?}, at 30 {:.4}, at 59 {:.4}",
            terms[..8]
                .iter()
                .map(|t| format!("{t:.3}"))
                .collect::<Vec<_>>(),
            terms[30],
            terms[59],
        );
        for (i, &term) in terms.iter().enumerate().skip(3) {
            assert!(term > 0.0, "fix {i}: {term}");
        }

        // One fix 40 m out at 15 m/s, among fixes on the line: hardly anything either way.
        let mut offsets = [0.0; 30];
        offsets[20] = 40.0;
        let outlier = run(&world, &sideways(&offsets, 15.0));
        let terms = lateral_terms(&outlier);
        println!(
            "a 40 m outlier at fix 20: lateral at 18..24 {:?}; lane offset at 20 {:.3}, 21 {:.3}",
            terms[18..24]
                .iter()
                .map(|t| format!("{t:.3}"))
                .collect::<Vec<_>>(),
            outlier[20].lane_offset_meters,
            outlier[21].lane_offset_meters,
        );
        assert!(terms[20].abs() <= 0.7, "{}", terms[20]);

        // A 12 m step in a second at 12 m/s, to stay there: for OFF.
        let mut offsets = [0.0; 30];
        for offset in &mut offsets[20..] {
            *offset = 12.0;
        }
        let step = run(&world, &sideways(&offsets, 12.0));
        let terms = lateral_terms(&step);
        println!(
            "a 12 m step at fix 20: lateral at 18..26 {:?}",
            terms[18..26]
                .iter()
                .map(|t| format!("{t:.3}"))
                .collect::<Vec<_>>(),
        );
        assert!(terms[20] > 0.0, "{}", terms[20]);
    }

    /// The lateral term's two sides, against the formulas written out.
    #[test]
    fn the_lateral_terms_sides_are_the_formulas() {
        let params = Params::for_mode(NavigationMode::Driving);
        let spreads = Spreads::new(&params, 3.7, 5.0);
        let e = params.outlier_share;
        let g = |d: f64| (-d / params.outlier_scale).exp() / (2.0 * params.outlier_scale);
        let n = |x: f64, sigma: f64| normal(x, sigma);
        // The first fix: ℓ⁻ = 0, P⁻ = σ_ℓ².
        let (y, d) = (2.0, 2.0);
        let (ln_on, lane) = lateral_on(&params, &spreads, None, 1.0, y, d);
        let s = spreads.lane_variance + spreads.noise * spreads.noise;
        let p_on = (1.0 - e) * n(y, s.sqrt()) + e * g(d);
        assert!((ln_on - p_on.ln()).abs() < 1e-12);
        let r = (1.0 - e) * n(y, s.sqrt()) / p_on;
        let k = r * spreads.lane_variance / s;
        assert!((lane.offset - k * y).abs() < 1e-12);
        assert!((lane.variance - (1.0 - k) * spreads.lane_variance).abs() < 1e-12);
        // A later fix, 2 s on: ℓ⁻ = aℓ, P⁻ = a²P + σ_ℓ²(1 − a²).
        let a = (-2.0 / params.lane_seconds).exp();
        let (y2, d2) = (-1.0, 1.0);
        let (ln_on2, lane2) = lateral_on(&params, &spreads, Some(lane), 2.0, y2, d2);
        let prior = a * lane.offset;
        let p = a * a * lane.variance + spreads.lane_variance * (1.0 - a * a);
        let s2 = p + spreads.noise * spreads.noise;
        let p_on2 = (1.0 - e) * n(y2 - prior, s2.sqrt()) + e * g(d2);
        assert!((ln_on2 - p_on2.ln()).abs() < 1e-12);
        let r2 = (1.0 - e) * n(y2 - prior, s2.sqrt()) / p_on2;
        let k2 = r2 * p / s2;
        assert!((lane2.offset - (prior + k2 * (y2 - prior))).abs() < 1e-12);
        assert!((lane2.variance - (1.0 - k2) * p).abs() < 1e-12);
        // Held to the bound.
        let (_, held) = lateral_on(&params, &spreads, None, 1.0, 30.0, 30.0);
        assert!(held.offset <= spreads.bound);
        // OFF with no last fix: a two-sided exponential.
        let scale = params.off_distance_scale;
        let core = (-d / scale).exp() / (2.0 * scale);
        let off = lateral_off(&params, d, None, 15.0, spreads.noise);
        assert!((off - ((1.0 - e) * core + e * g(d)).ln()).abs() < 1e-12);
        // OFF after a fix 1 s before, 1.5 m nearer, at 15 m/s.
        let sigma_w = (2.0 * 2.5f64.powi(2) + 0.25).sqrt();
        let w = 15.0 + 2.0 * sigma_w;
        let core = 0.5 * n(1.5, sigma_w) + 0.5 / (2.0 * w);
        let off = lateral_off(&params, 3.5, Some((2.0, 1.0)), 15.0, 2.5);
        assert!((off - ((1.0 - e) * core + e * g(3.5)).ln()).abs() < 1e-12);
        // A change past the traveler's reach: only the parallel part.
        let core = 0.5 * n(60.0, sigma_w);
        let off = lateral_off(&params, 62.0, Some((2.0, 1.0)), 15.0, 2.5);
        assert!((off - ((1.0 - e) * core + e * g(62.0)).ln()).abs() < 1e-9);
        // Far out, where the densities underflow, still finite.
        let (ln_on, _) = lateral_on(&params, &spreads, None, 1.0, 1e6, 1e6);
        let off = lateral_off(&params, 1e6, Some((0.0, 1.0)), 0.0, 2.5);
        assert!(ln_on.is_finite() && off.is_finite());
    }

    /// The current edge is the one whose stretch of the line holds the fix's place, the
    /// later where two meet, and back again when the place moves back.
    #[test]
    fn the_half_width_is_the_current_edges() {
        let points = [(0.0, 0.0), (0.0, 300.0), (0.0, 600.0)];
        let world = World::new(
            &points,
            &[edge(1, 0, 1, &[]), edge(2, 1, 2, &[]).lanes(Some(4), false)],
        );
        let mut detector = world.detector();
        let mut at_north = |north: f64, i: i64| {
            let point = at((0.0, north));
            detector.update(&Observation {
                lat: point.lat,
                lng: point.lng,
                horizontal_accuracy: 5.0,
                course: Some(0.0),
                speed: Some(10.0),
                timestamp_ms: START_MS + 1000 * i,
                matched: None,
            })
        };
        assert_eq!(at_north(290.0, 0).half_width_meters, 3.7);
        let boundary = at_north(300.0, 1);
        assert_eq!(boundary.along_meters, detector_along_of(&points, 1));
        assert_eq!(boundary.half_width_meters, 7.4);
        assert_eq!(at_north(310.0, 2).half_width_meters, 7.4);
        assert_eq!(at_north(290.0, 3).half_width_meters, 3.7);
        // No edges at all: one lane, not two-way.
        let bare = World::new(&points, &[]);
        let mut detector = bare.detector();
        let point = at((0.0, 10.0));
        let e = detector.update(&Observation {
            lat: point.lat,
            lng: point.lng,
            horizontal_accuracy: 5.0,
            course: None,
            speed: None,
            timestamp_ms: START_MS,
            matched: None,
        });
        assert_eq!(e.half_width_meters, 1.85);
    }

    /// Meters along the detector's line of `points` to its `index`th point.
    fn detector_along_of(points: &[(f64, f64)], index: usize) -> f64 {
        Line::new(&line(points)).unwrap().cum[index]
    }

    #[test]
    fn the_heading_term_grows_with_the_turn_from_the_route() {
        let params = Params::for_mode(NavigationMode::Driving);
        let sigma = 14.0;
        assert!(heading_llr(&params, 0.0, 0.0, sigma, &[]) < 0.0);
        assert_eq!(
            heading_llr(&params, 180.0, 180.0, sigma, &[]),
            params.heading_cap_off
        );
        assert_eq!(
            heading_llr(&params, 90.0, 90.0, 3.0, &[]),
            params.heading_cap_off
        );
        let mut last = f64::NEG_INFINITY;
        for step in 0..=1800 {
            let delta = step as f64 * 0.1;
            let value = heading_llr(&params, delta, delta, sigma, &[]);
            assert!(value >= last, "δ {delta}");
            assert!(value >= params.heading_parallel.ln() - 1e-12);
            last = value;
        }
        // Going down a way off counts for OFF more than going nowhere in particular does;
        // going along the route near one counts for ON less.
        let lone = heading_llr(&params, 30.0, 30.0, sigma, &[]);
        assert!(heading_llr(&params, 30.0, 30.0, sigma, &[30.0]) > lone);
        assert!(heading_llr(&params, 0.0, 0.0, sigma, &[90.0]) < 0.0);
    }

    /// Heading values for ON are discounted; values for OFF count in full.
    #[test]
    fn agreement_with_the_route_is_discounted_and_disagreement_is_not() {
        assert_eq!(discounted(-0.6, 0.2), -0.6 * 0.2);
        assert_eq!(discounted(0.7, 0.2), 0.7);
        assert_eq!(discounted(4.0, 0.0), 4.0);
        assert_eq!(discounted(-3.0, 1.0), -3.0);
        let params = Params::for_mode(NavigationMode::Driving);
        let kappa = kappa(&params, 1.0);
        assert_eq!(kappa, 0.2);

        // Along the route at 15 m/s, a fix a second: the heading term is a fifth of the
        // undiscounted value for travel straight along it (σ_h = 10 + 30 × 2/15 = 14).
        let world = straight();
        let trip = fixes(&Trip::along(&world.points, &|_| 15.0, 20), &|seen| {
            matched_onto(&world.points, seen, 1)
        });
        let estimates = run(&world, &trip);
        let along = heading_llr(&params, 0.0, 0.0, 14.0, &[]);
        assert!(along < 0.0);
        for e in &estimates[1..] {
            let heading = e.terms.heading.unwrap();
            assert!((heading - kappa * along).abs() < 1e-9, "{heading} {along}");
        }

        // Turning off mid-block (H): the heading term for OFF is untouched.
        let path = [(0.0, 0.0), (0.0, 900.0), (1000.0, 900.0)];
        let trip = fixes(
            &Trip::along(&path, &|s| if s < 900.0 { 15.0 } else { 10.0 }, 64),
            &|_| None,
        );
        let estimates = run(&world, &trip);
        let e = &estimates[62];
        assert_eq!(e.terms.heading, Some(params.heading_cap_off));
    }

    /// A way off at 10° from a straight-on route stands as a floor under the prior until
    /// the traveler is two spreads' worth past it; one at 90° stands for only the margin.
    /// The spread is σ_on = √(σ_ℓ² + σ_e²) for the edge the fix is on: a two-way road with a
    /// lane each way, at 5 m accuracy, 4.13 m.
    #[test]
    fn a_shallow_way_off_holds_the_prior_up_until_it_has_parted() {
        let params = Params::for_mode(NavigationMode::Driving);
        let sigma = Spreads::new(&params, 3.7, 5.0).sigma_on();
        let zone = undecided_zone(&params, sigma, 10.0, 10.0);
        let expected = 2.0 * sigma / 10.0f64.to_radians().sin();
        assert!((zone - expected).abs() < 1e-12);
        assert!((zone - 47.58).abs() < 0.01, "{zone}");

        let points = [(0.0, 0.0), (0.0, 1000.0), (0.0, 2000.0)];
        let world = World::new(
            &points,
            &[edge(1, 0, 1, &[(10.0, true)]), edge(2, 1, 2, &[])],
        );
        let p_leave = leave_probability(&params, 0.0, 0.0, &[10.0]);
        assert_eq!(world.detector().nodes[0].separation_deg, 10.0);
        // At 14 m/s, so that no fix lands right on the margin.
        let trip = fixes(&Trip::along(&points, &|_| 14.0, 100), &|seen| {
            matched_onto(&points, seen, if seen.along <= 1000.0 { 1 } else { 2 })
        });
        let estimates = run(&world, &trip);
        let show = || table(&trip, &estimates, 66..80);
        let (mut inside, mut after) = (0, 0);
        for (i, e) in estimates.iter().enumerate() {
            let past = e.along_meters - 1000.0;
            if e.along_meters + 10.0 < 1000.0 {
                assert_eq!(e.floor, 0.0, "fix {i}\n{}", show());
            } else if past < zone {
                inside += 1;
                assert!((e.floor - p_leave).abs() < 1e-15, "fix {i}\n{}", show());
                assert!(e.prior >= p_leave, "fix {i}\n{}", show());
            } else {
                after += 1;
                assert_eq!(e.floor, 0.0, "fix {i}\n{}", show());
            }
        }
        // From 10 m before the node to 47.6 m past it, at 14 m a fix: 994 m to 1036 m.
        assert_eq!(inside, 4, "{}", show());
        assert!(after > 0);
        println!("floor: zone {zone:.2} m, p_leave {p_leave:.5}\n{}", show());

        // At 90°, the zone is the margin where two spreads are less than it, as at 5 m
        // accuracy (8.26 m) and 3 m (6.46 m); at 10 m, two spreads (12.8 m) are more.
        assert_eq!(undecided_zone(&params, sigma, 10.0, 90.0), 10.0);
        let at_three = Spreads::new(&params, 3.7, 3.0).sigma_on();
        assert!((2.0 * at_three - 6.46).abs() < 0.01, "{at_three}");
        assert_eq!(undecided_zone(&params, at_three, 10.0, 90.0), 10.0);
        let at_ten = Spreads::new(&params, 3.7, 10.0).sigma_on();
        assert!((undecided_zone(&params, at_ten, 10.0, 90.0) - 2.0 * at_ten).abs() < 1e-12);
        println!(
            "2 σ_on at 3, 5, 10 m: {:.2} {:.2} {:.2}",
            2.0 * at_three,
            2.0 * sigma,
            2.0 * at_ten
        );
        // The least separation holds a way off drawn along the route to 5°.
        let world = World::new(
            &points,
            &[edge(1, 0, 1, &[(0.0, true)]), edge(2, 1, 2, &[])],
        );
        assert_eq!(world.detector().nodes[0].separation_deg, 5.0);
    }

    /// The matcher's position counts for OFF once it is more than 10 m (driving) from the
    /// route, and says nothing without a match.
    #[test]
    fn a_matched_position_far_from_the_route_counts_for_off() {
        let world = straight();
        let params = world.params();
        let trip = fixes(&Trip::along(&world.points, &|_| 15.0, 4), &|seen| {
            matched_onto(&world.points, seen, 1)
        });
        let with = |east: f64| {
            let mut detector = world.detector();
            for fix in &trip[..3] {
                detector.update(&fix.observation);
            }
            let mut observation = trip[3].observation;
            observation.matched = match east {
                e if e.is_nan() => Some(Matched {
                    lat: f64::NAN,
                    lng: observation.lng,
                    edge: Some(1),
                }),
                e if e.is_infinite() => None,
                e => matched_at((e, trip[3].position.1), 1),
            };
            detector.update(&observation)
        };
        let near = with(9.0);
        assert_eq!(near.terms.matched, Some(0.0));
        assert!((near.matched_distance_meters.unwrap() - 9.0).abs() < 0.01);
        let far = with(11.0);
        assert_eq!(far.terms.matched, Some(params.matched_far_llr));
        assert!((far.matched_distance_meters.unwrap() - 11.0).abs() < 0.01);
        for none in [with(f64::INFINITY), with(f64::NAN)] {
            assert_eq!(none.terms.matched, None);
            assert_eq!(none.matched_distance_meters, None);
        }
        // The identity term reads the match's edge as it did: here, on the route.
        assert_eq!(far.edge_on_route, Some(true));
        assert_eq!(with(f64::NAN).edge_on_route, Some(true));
        assert_eq!(with(f64::INFINITY).edge_on_route, None);
        assert_eq!(
            Params::for_mode(NavigationMode::Walking).matched_far_meters,
            20.0
        );
        assert_eq!(
            Params::for_mode(NavigationMode::Cycling).matched_far_meters,
            10.0
        );
    }

    #[test]
    fn the_identity_term_for_driving_is_the_tables() {
        let params = Params::for_mode(NavigationMode::Driving);
        let cases = [
            // (hit, previous hit, near a way off, expected)
            (true, true, false, (0.5f64 / 0.998).ln()),
            (false, true, false, (0.5f64 / 0.002).ln()),
            (true, true, true, (0.5f64 / 0.92).ln()),
            (false, true, true, (0.5f64 / 0.08).ln()),
            (true, false, false, (0.05f64 / 0.20).ln()),
            (false, false, false, (0.95f64 / 0.80).ln()),
            (true, false, true, (0.05f64 / 0.20).ln()),
            (false, false, true, (0.95f64 / 0.80).ln()),
        ];
        for (hit, previous, near, expected) in cases {
            let value = identity_llr(&params, hit, previous, near);
            assert!(
                (value - expected).abs() < 1e-12,
                "{hit} {previous} {near}: {value} != {expected}"
            );
        }
    }

    #[test]
    fn the_chance_of_leaving_at_a_node_follows_how_inviting_its_ways_off_are() {
        let params = Params::for_mode(NavigationMode::Driving);
        let e2 = (-2.0f64).exp();
        // Straight on, one way off at 90°.
        let p = leave_probability(&params, 0.0, 0.0, &[90.0]);
        assert!((p - 0.05 * e2 / (1.0 + e2)).abs() < 1e-15, "{p}");
        // The route turns 90°, a way off straight ahead.
        let p = leave_probability(&params, 0.0, 90.0, &[0.0]);
        assert!((p - 0.05 / (1.0 + e2)).abs() < 1e-15, "{p}");
        // Only ways off that can't be taken: no node at all.
        let world = World::new(
            &[(0.0, 0.0), (0.0, 100.0), (0.0, 200.0)],
            &[
                edge(1, 0, 1, &[(90.0, false), (270.0, false)]),
                edge(2, 1, 2, &[]),
            ],
        );
        let detector = world.detector();
        assert!(detector.nodes.is_empty());
        assert_eq!(leave_probability(&params, 0.0, 0.0, &[]), 0.0);
        // Headings wrap: 350° and 10° are 20° apart.
        assert_eq!(
            leave_probability(&params, 350.0, 350.0, &[10.0]),
            leave_probability(&params, 0.0, 0.0, &[20.0])
        );
    }

    #[test]
    fn a_nodes_hazard_is_applied_once_and_the_base_hazard_per_meter() {
        let world = corner();
        let params = world.params();
        let p_leave = leave_probability(&params, 0.0, 90.0, &[0.0]);
        // Along the route and around the corner, then back 20 m and on again.
        let path = [(0.0, 0.0), (0.0, 400.0), (400.0, 400.0)];
        let mut fixes = fixes(&Trip::along(&path, &|_| 10.0, 46), &|seen| {
            matched_onto(&path, seen, if seen.along <= 400.0 { 1 } else { 2 })
        });
        let back: Vec<Fix> = fixes[42..44].iter().rev().copied().collect();
        fixes.extend(back);
        fixes.extend(fixes[42..46].to_vec());
        for (i, fix) in fixes.iter_mut().enumerate() {
            fix.observation.timestamp_ms = START_MS + 1000 * i as i64;
        }
        let estimates = run(&world, &fixes);
        let base = |meters: f64| 1.0 - (1.0 - params.base_hazard_per_meter).powf(meters);
        let mut at_node = Vec::new();
        for i in 0..estimates.len() {
            let meters = if i == 0 {
                0.0
            } else {
                (estimates[i].along_meters - estimates[i - 1].along_meters).max(0.0)
            };
            let hazard = estimates[i].hazard;
            if (hazard - base(meters)).abs() > 1e-12 {
                let expected =
                    1.0 - (1.0 - params.base_hazard_per_meter).powf(meters) * (1.0 - p_leave);
                assert!(
                    (hazard - expected).abs() < 1e-12,
                    "fix {i}: {hazard} {expected}"
                );
                at_node.push(i);
            }
        }
        assert_eq!(
            at_node.len(),
            1,
            "{at_node:?}\n{}",
            table(&fixes, &estimates, 0..fixes.len())
        );
        // Reached once the traveler is within the margin, 10 m, of it.
        assert!(estimates[at_node[0]].along_meters >= 390.0 - 1e-6);
        assert!(estimates[at_node[0] - 1].along_meters < 390.0);

        // 100 m with no way off.
        let world = straight();
        let mut detector = world.detector();
        let mut observation = fixes[0].observation;
        observation.speed = Some(10.0);
        let first = detector.update(&observation).along_meters;
        let ahead = at((0.0, 100.0));
        let estimate = detector.update(&Observation {
            lat: ahead.lat,
            lng: ahead.lng,
            timestamp_ms: observation.timestamp_ms + 10_000,
            ..observation
        });
        assert!((estimate.along_meters - first - 100.0).abs() < 0.01);
        let expected = 1.0 - (1.0 - 1e-5f64).powf(estimate.along_meters - first);
        // (1 − 1e-5) rounds in its 16th digit, so `powf` is good to about 1e-14 here.
        assert!((estimate.hazard - expected).abs() < 1e-13);
        let exactly = 1.0 - (1.0 - 1e-5f64).powi(100);
        assert!((hazard(&params, 100.0, []) - exactly).abs() < 1e-13);
    }

    // B is checked for every fix of every scenario, in `run`.

    /// C: a straight drive on the route.
    #[test]
    fn a_drive_on_the_route_stays_on_it() {
        let world = straight();
        let fixes = fixes(&Trip::along(&world.points, &|_| 15.0, 120), &|seen| {
            matched_onto(&world.points, seen, 1)
        });
        let estimates = run(&world, &fixes);
        let show = || table(&fixes, &estimates, 0..fixes.len());
        for (i, e) in estimates.iter().enumerate() {
            assert_eq!(e.level, Level::OnRoute, "fix {i}\n{}", show());
            assert!(i < 10 || e.probability < 0.01, "fix {i}\n{}", show());
        }
        println!(
            "C: peak {:.6}, peak after fix 10 {:.6}",
            peak(&estimates),
            peak(&estimates[10..])
        );
    }

    /// D: the same, the fixes 6 m to the side and noisy.
    #[test]
    fn a_noisy_drive_beside_the_line_stays_on_it() {
        let world = straight();
        let trip = Trip {
            offset: 6.0,
            noise: Some(11),
            ..Trip::along(&world.points, &|_| 15.0, 120)
        };
        let fixes = fixes(&trip, &|seen| matched_onto(&world.points, seen, 1));
        let estimates = run(&world, &fixes);
        for (i, e) in estimates.iter().enumerate() {
            assert_eq!(
                e.level,
                Level::OnRoute,
                "fix {i}\n{}",
                table(&fixes, &estimates, 0..fixes.len())
            );
        }
        println!("D: peak {:.6}", peak(&estimates));
    }

    /// E: going straight on where the route turns.
    #[test]
    fn a_missed_turn_is_off_the_route_within_a_few_fixes() {
        let world = corner();
        let path = [(0.0, 0.0), (0.0, 1200.0)];
        for identity in [true, false] {
            // The route's first edge up to the corner; past it, the road straight on, where
            // the traveler is.
            let matched = |seen: &Seen| {
                if !identity {
                    None
                } else if seen.along <= 400.0 {
                    matched_onto(&world.points, seen, 1)
                } else {
                    matched_at(seen.truth, OFF_EDGE)
                }
            };
            let fixes = fixes(&Trip::along(&path, &|_| 12.0, 60), &matched);
            let estimates = run(&world, &fixes);
            let show = || table(&fixes, &estimates, 25..45);
            // The first fix past the corner.
            let past = fixes.iter().position(|f| f.along > 400.0).unwrap();
            for i in 0..past {
                if fixes[i].along + 10.0 < 400.0 {
                    assert!(estimates[i].probability < 0.05, "fix {i}\n{}", show());
                }
            }
            let suspect = first_at(&estimates, 0, Level::Suspect).unwrap();
            let off = first_at(&estimates, 0, Level::OffRoute).unwrap();
            println!(
                "E (identity {identity}): first past the corner {past}; Suspect at the {} fix \
                 after it, OffRoute at the {}; peak before the margin {:.5}\n{}",
                suspect + 1 - past,
                off + 1 - past,
                peak(&estimates[..fixes.iter().position(|f| f.along + 10.0 >= 400.0).unwrap()]),
                show()
            );
            if identity {
                assert!(suspect <= past + 1, "{}", show());
                assert!(off <= past + 3, "{}", show());
            } else {
                assert!(off <= past + 5, "{}", show());
            }
            // And it stays off.
            assert!(
                estimates[off..].iter().all(|e| e.level == Level::OffRoute),
                "{}",
                show()
            );
        }
    }

    /// The path around the corner, cutting it on an arc of radius `r`.
    fn around_the_corner(r: f64) -> Vec<(f64, f64)> {
        let mut path = vec![(0.0, 0.0), (0.0, 400.0 - r)];
        for step in 1..18 {
            let theta = (step as f64 * 5.0).to_radians();
            path.push((r - r * theta.cos(), 400.0 - r + r * theta.sin()));
        }
        path.push((r, 400.0));
        path.push((400.0, 400.0));
        path
    }

    /// F: following the route around the corner, with the matcher fooled for two fixes.
    #[test]
    fn a_turn_taken_with_two_wrong_matches_stays_on_the_route() {
        let world = corner();
        let r = 8.0;
        let path = around_the_corner(r);
        // The arc's middle, nearest the corner: (√2 − 1) r = 3.3 m from it.
        let middle = 400.0 - r + std::f64::consts::FRAC_PI_4 * r;
        let speed = |s: f64| {
            if (340.0..460.0).contains(&s) {
                6.0
            } else {
                12.0
            }
        };
        let mut first_after = None;
        let probe = fixes(&Trip::along(&path, &speed, 75), &|_| None);
        for (i, fix) in probe.iter().enumerate() {
            if fix.along > middle && first_after.is_none() {
                first_after = Some(i);
            }
        }
        let first_after = first_after.unwrap();
        // The route's edges, but for two fixes just past the corner matched onto the road
        // straight on, at the fix's place on it.
        let straight_on = [(0.0, 400.0), (0.0, 1200.0)];
        let fixes = fixes(&Trip::along(&path, &speed, 75), &|seen| {
            if seen.along <= middle {
                matched_onto(&world.points, seen, 1)
            } else if seen.i < first_after + 2 {
                matched_onto(&straight_on, seen, OFF_EDGE)
            } else {
                matched_onto(&world.points, seen, 2)
            }
        });
        let estimates = run(&world, &fixes);
        let show = || {
            table(
                &fixes,
                &estimates,
                first_after.saturating_sub(6)..first_after + 8,
            )
        };
        let top = peak(&estimates);
        let worst = first_at(&estimates, 0, Level::Suspect);
        println!(
            "F: first fix past the corner {first_after}; peak {top:.5} at fix {:?}; Suspect: {worst:?}\n{}",
            estimates.iter().position(|e| e.probability == top),
            show()
        );
        assert!(
            estimates.iter().all(|e| e.level != Level::OffRoute),
            "{}",
            show()
        );
        assert!(top < 0.5, "{}", show());
    }

    /// G: one fix thrown 40 m to the side.
    #[test]
    fn one_outlier_doesnt_put_the_drive_off_the_route() {
        let world = straight();
        let mut fixes = fixes(&Trip::along(&world.points, &|_| 15.0, 120), &|seen| {
            matched_onto(&world.points, seen, 1)
        });
        displace(&mut fixes[60], 40.0, 0.0);
        let estimates = run(&world, &fixes);
        let show = || table(&fixes, &estimates, 56..66);
        for (i, e) in estimates.iter().enumerate().skip(60) {
            assert!(e.probability < 0.05, "fix {i}\n{}", show());
        }
        println!(
            "G: at the outlier {:.6}, peak from it on {:.6}\n{}",
            estimates[60].probability,
            peak(&estimates[60..]),
            show()
        );
    }

    /// H: turning off mid-block, where the tiles show no way off.
    #[test]
    fn leaving_mid_block_is_off_the_route_within_five_fixes() {
        let world = straight();
        let path = [(0.0, 0.0), (0.0, 900.0), (1000.0, 900.0)];
        let fixes = fixes(
            &Trip::along(&path, &|s| if s < 900.0 { 15.0 } else { 10.0 }, 90),
            &|seen| {
                if seen.i <= 60 {
                    matched_onto(&world.points, seen, 1)
                } else {
                    None
                }
            },
        );
        assert!((fixes[60].along - 900.0).abs() < 1e-9);
        let estimates = run(&world, &fixes);
        let show = || table(&fixes, &estimates, 56..70);
        let off = first_at(&estimates, 0, Level::OffRoute).unwrap();
        println!(
            "H: OffRoute at the {} fix after the turn\n{}",
            off - 60,
            show()
        );
        assert!(off <= 65, "{}", show());
    }

    /// The path for I and L: up to the fork, down the way off until 40 m to the side, 40
    /// fixes alongside, then (L) back onto the route and along it.
    fn parallel_path(rejoin: bool) -> Vec<(f64, f64)> {
        let up = 40.0 / 20.0f64.to_radians().tan();
        let mut path = vec![
            (0.0, 0.0),
            (0.0, 300.0),
            (40.0, 300.0 + up),
            (40.0, 900.0 + up),
        ];
        if rejoin {
            path.push((0.0, 900.0 + 2.0 * up));
            path.push((0.0, 1300.0 + 2.0 * up));
        }
        path
    }

    /// I: down a fork onto a road alongside the route.
    #[test]
    fn a_parallel_road_stays_off_the_route() {
        let world = fork();
        let path = parallel_path(false);
        let length = Path::new(&path).length();
        let count = (length / 15.0) as usize;
        for identity in [true, false] {
            let fixes = fixes(&Trip::along(&path, &|_| 15.0, count), &|seen| {
                if !identity {
                    None
                } else if seen.along <= 300.0 {
                    matched_onto(&world.points, seen, 1)
                } else {
                    matched_at(seen.truth, OFF_EDGE)
                }
            });
            let estimates = run(&world, &fixes);
            let show = || table(&fixes, &estimates, 15..count);
            let off = first_at(&estimates, 0, Level::OffRoute);
            let stays =
                off.is_some_and(|off| estimates[off..].iter().all(|e| e.level == Level::OffRoute));
            println!(
                "I (identity {identity}): fork at fix 20; OffRoute first at fix {off:?}; stays: {stays}; \
                 least probability after: {:.5}\n{}",
                off.map_or(f64::NAN, |off| estimates[off..]
                    .iter()
                    .map(|e| e.probability)
                    .fold(1.0, f64::min)),
                show()
            );
            assert!(stays, "{}", show());
        }
    }

    /// J: a U-turn back along the route.
    #[test]
    fn a_u_turn_is_off_the_route_within_five_fixes() {
        let world = straight();
        let path = [(0.0, 0.0), (0.0, 900.0), (0.0, 0.0)];
        let fixes = fixes(
            &Trip::along(&path, &|s| if s < 900.0 { 15.0 } else { 12.0 }, 80),
            // Past the turn, the opposing edge: the same road, where the traveler is.
            &|seen| {
                if seen.i <= 60 {
                    matched_onto(&world.points, seen, 1)
                } else {
                    matched_at(seen.truth, OFF_EDGE)
                }
            },
        );
        let estimates = run(&world, &fixes);
        let show = || table(&fixes, &estimates, 56..70);
        let off = first_at(&estimates, 0, Level::OffRoute).unwrap();
        println!(
            "J: OffRoute at the {} fix after the turn\n{}",
            off - 60,
            show()
        );
        assert!(off <= 65, "{}", show());
    }

    /// K: stopped on the route.
    #[test]
    fn stopped_on_the_route_stays_on_it() {
        let world = straight();
        let path = [(0.0, 150.0), (0.0, 150.0)];
        let trip = Trip {
            noise: Some(5),
            course: false,
            ..Trip::along(&path, &|_| 0.0, 120)
        };
        let fixes = fixes(&trip, &|seen| matched_onto(&world.points, seen, 1));
        let estimates = run(&world, &fixes);
        let show = || table(&fixes, &estimates, 0..fixes.len());
        for (i, e) in estimates.iter().enumerate() {
            assert_eq!(e.level, Level::OnRoute, "fix {i}\n{}", show());
            assert!(logit(e.probability) >= -9.0 - 1e-9, "fix {i}\n{}", show());
        }
        println!(
            "K: peak {:.6}; heading terms {}",
            peak(&estimates),
            estimates
                .iter()
                .filter(|e| e.terms.heading.is_some())
                .count(),
        );
    }

    /// L: back onto the route from the road alongside.
    #[test]
    fn rejoining_the_route_brings_the_probability_down() {
        let world = fork();
        let path = parallel_path(true);
        let length = Path::new(&path).length();
        let count = (length / 15.0) as usize;
        // Where the traveler turns back toward the route.
        let back_from = Path::new(&path).cum[3];
        let fixes = fixes(&Trip::along(&path, &|_| 15.0, count), &|seen| {
            if seen.along <= 300.0 {
                matched_onto(&world.points, seen, 1)
            } else if seen.along > back_from && seen.truth.0 <= 5.0 {
                matched_onto(&world.points, seen, 2)
            } else {
                matched_at(seen.truth, OFF_EDGE)
            }
        });
        let estimates = run(&world, &fixes);
        let back = fixes
            .iter()
            .position(|f| f.along > back_from && f.position.0 <= 5.0)
            .unwrap();
        let show = || table(&fixes, &estimates, back.saturating_sub(12)..back + 12);
        let below = (back..estimates.len()).find(|&i| estimates[i].probability < 0.5);
        println!(
            "L: back within 5 m at fix {back}; below 0.5 at fix {below:?} ({:?} fixes later)\n{}",
            below.map(|below| below - back),
            show()
        );
        assert!(below.is_some_and(|below| below <= back + 8), "{}", show());
    }

    /// M: input the detector should take in its stride.
    #[test]
    fn odd_input_gives_finite_estimates() {
        let world = straight();
        let params = world.params();
        let fixes = fixes(&Trip::along(&world.points, &|_| 15.0, 20), &|seen| {
            matched_onto(&world.points, seen, 1)
        });
        let mut detector = world.detector();
        let check = |e: &Estimate| {
            if let Err(error) = check_bookkeeping(&params, e) {
                panic!("{error}");
            }
        };
        // A NaN position before any fix: the initial belief.
        let nan = Observation {
            lat: f64::NAN,
            ..fixes[0].observation
        };
        let e = detector.update(&nan);
        assert_eq!(e.probability, params.p_initial);
        assert_eq!(e.prior, params.p_initial);
        assert_eq!(e.evidence, 0.0);
        assert_eq!(
            e.terms,
            Terms {
                lateral: 0.0,
                heading: None,
                identity: None,
                matched: None,
            }
        );
        assert_eq!(e.floor, 0.0);
        assert_eq!(e.matched_distance_meters, None);
        let mut odd = Vec::new();
        let base = fixes[3].observation;
        // Equal timestamps, then one going backwards.
        odd.push(fixes[0].observation);
        odd.push(fixes[1].observation);
        odd.push(Observation {
            timestamp_ms: fixes[1].observation.timestamp_ms,
            ..fixes[2].observation
        });
        odd.push(Observation {
            timestamp_ms: START_MS - 5000,
            ..base
        });
        // Accuracy 0, NaN, negative, infinite.
        for accuracy in [0.0, f64::NAN, -4.0, f64::INFINITY, 1e300] {
            odd.push(Observation {
                horizontal_accuracy: accuracy,
                ..fixes[4].observation
            });
        }
        // A NaN course and speed, a negative speed, an infinite one.
        odd.push(Observation {
            course: Some(f64::NAN),
            speed: Some(f64::NAN),
            ..fixes[5].observation
        });
        odd.push(Observation {
            speed: Some(-3.0),
            course: Some(-725.0),
            ..fixes[6].observation
        });
        odd.push(Observation {
            speed: Some(f64::INFINITY),
            ..fixes[7].observation
        });
        // 50 km away, then back.
        let far = at((0.0, 50_000.0));
        odd.push(Observation {
            lat: far.lat,
            lng: far.lng,
            ..fixes[8].observation
        });
        odd.push(fixes[9].observation);
        // Timestamps at the ends of their range.
        odd.push(Observation {
            timestamp_ms: i64::MAX,
            ..fixes[10].observation
        });
        odd.push(Observation {
            timestamp_ms: i64::MIN,
            ..fixes[11].observation
        });
        // A match off the globe, and one 50 km away.
        odd.push(Observation {
            matched: Some(Matched {
                lat: f64::INFINITY,
                lng: f64::NAN,
                edge: Some(OFF_EDGE),
            }),
            ..fixes[13].observation
        });
        odd.push(Observation {
            matched: Some(Matched {
                lat: far.lat,
                lng: far.lng,
                edge: None,
            }),
            ..fixes[14].observation
        });
        // Off the globe.
        odd.push(Observation {
            lat: 91.0,
            ..fixes[12].observation
        });
        odd.push(Observation {
            lng: f64::INFINITY,
            ..fixes[12].observation
        });
        for observation in &odd {
            let e = detector.update(observation);
            check(&e);
        }

        // A NaN latitude changes nothing: the last estimate back, and the next fix as if it
        // never came.
        let mut with = world.detector();
        let mut without = world.detector();
        for fix in &fixes[..10] {
            with.update(&fix.observation);
            without.update(&fix.observation);
        }
        let last = without.update(&fixes[10].observation);
        with.update(&fixes[10].observation);
        assert_eq!(
            with.update(&Observation {
                lat: f64::NAN,
                ..fixes[11].observation
            }),
            last
        );
        assert_eq!(
            with.update(&Observation {
                lng: f64::NAN,
                ..fixes[11].observation
            }),
            last
        );
        assert_eq!(
            with.update(&fixes[11].observation),
            without.update(&fixes[11].observation)
        );

        // Lines with duplicate points, of two points, and of one point over and over.
        for points in [
            vec![
                (0.0, 0.0),
                (0.0, 100.0),
                (0.0, 100.0),
                (0.0, 100.0),
                (0.0, 300.0),
                (0.0, 300.0),
            ],
            vec![(0.0, 0.0), (0.0, 300.0)],
            vec![(0.0, 0.0), (0.0, 0.0)],
            vec![(0.0, 0.0), (0.0, 0.0), (0.0, 0.0)],
        ] {
            let last = (points.len() - 1) as u32;
            let world = World::new(
                &points,
                &[edge(1, 0, 1, &[(90.0, true)]), edge(2, 1, last, &[])],
            );
            let mut detector = world.detector();
            for fix in &fixes {
                check(&detector.update(&fix.observation));
            }
        }
        // A context whose shape indexes run past the line.
        let world = World {
            points: vec![(0.0, 0.0), (0.0, 300.0)],
            context: context(
                &[(0.0, 0.0), (0.0, 300.0), (0.0, 400.0)],
                &[edge(1, 0, 2, &[(90.0, true)]), edge(2, 2, 2, &[])],
            ),
            mode: NavigationMode::Driving,
        };
        let mut detector = world.detector();
        for fix in &fixes {
            check(&detector.update(&fix.observation));
        }

        // Too short a line, or one off the globe: no detector.
        let context = straight().context;
        assert!(Detector::new(&line(&[(0.0, 0.0)]), &context, NavigationMode::Driving).is_none());
        assert!(Detector::new(&[], &context, NavigationMode::Driving).is_none());
        let mut bad = line(&[(0.0, 0.0), (0.0, 100.0)]);
        bad[1].lat = f64::NAN;
        assert!(Detector::new(&bad, &context, NavigationMode::Driving).is_none());
    }

    /// O: a motorway exit leaving at 10°, then running alongside 35 m to the right.
    #[test]
    fn a_shallow_exit_is_off_the_route_within_15_seconds() {
        let points = [(0.0, 0.0), (0.0, 1000.0), (0.0, 2000.0)];
        let world = World::new(
            &points,
            &[edge(1, 0, 1, &[(10.0, true)]), edge(2, 1, 2, &[])],
        );
        let speed = 28.0;
        // The node is passed this many seconds into the trip.
        let node_time = 1000.0 / speed;
        let up = 35.0 / 10.0f64.to_radians().tan();
        let path = [
            (0.0, 0.0),
            (0.0, 1000.0),
            (35.0, 1000.0 + up),
            (35.0, 2000.0),
        ];
        let count = (Path::new(&path).length() / speed) as usize;
        // Route edges until the traveler is 8 m from the route, then the ramp, where they are.
        let fixes = fixes(&Trip::along(&path, &|_| speed, count), &|seen| {
            if seen.along <= 1000.0 {
                matched_onto(&points, seen, 1)
            } else if seen.truth.0 < 8.0 {
                matched_onto(&points, seen, 2)
            } else {
                matched_at(seen.truth, OFF_EDGE)
            }
        });
        let estimates = run(&world, &fixes);
        let node = fixes.iter().position(|f| f.along > 1000.0).unwrap();
        let when = |i: usize| (i as f64 - node_time, fixes[i].along - 1000.0);
        let suspect = first_at(&estimates, node, Level::Suspect).unwrap();
        let off = first_at(&estimates, node, Level::OffRoute).unwrap();
        let show = || table(&fixes, &estimates, node.saturating_sub(2)..off + 3);
        println!(
            "O: node passed at {node_time:.2} s (first fix past it {node}); Suspect at fix \
             {suspect}, {:.1} s and {:.0} m past it; OffRoute at fix {off}, {:.1} s and {:.0} m; \
             peak before the node {:.5}\n{}",
            when(suspect).0,
            when(suspect).1,
            when(off).0,
            when(off).1,
            peak(&estimates[..node]),
            show()
        );
        assert!(when(off).0 <= 15.0, "{}", show());
        assert!(
            estimates[off..].iter().all(|e| e.level == Level::OffRoute),
            "{}",
            table(&fixes, &estimates, off..fixes.len())
        );

        // Staying on the route past the exit, matched onto the ramp for 4 fixes after the
        // node, at the ramp's point as far along it as the fix is past the node.
        let (sin, cos) = 10.0f64.to_radians().sin_cos();
        let fixes = fixes_on_route(&points, speed, count, &|seen| {
            let past = seen.along - 1000.0;
            if past <= 0.0 {
                matched_onto(&points, seen, 1)
            } else if seen.i < node + 4 {
                matched_at((sin * past, 1000.0 + cos * past), OFF_EDGE)
            } else {
                matched_onto(&points, seen, 2)
            }
        });
        let estimates = run(&world, &fixes);
        let show = || table(&fixes, &estimates, node.saturating_sub(2)..node + 8);
        let top = peak(&estimates);
        println!(
            "O (staying on the route): peak {top:.5} at fix {:?}; Suspect: {:?}\n{}",
            estimates.iter().position(|e| e.probability == top),
            first_at(&estimates, 0, Level::Suspect),
            show()
        );
        assert!(
            estimates.iter().all(|e| e.level != Level::OffRoute),
            "{}",
            show()
        );
    }

    /// A node once decided stays so: a 10° way off at 1000 m, passed at 5 m accuracy to
    /// well beyond its zone (47.6 m); then the fixes worsen to 50 m, which makes the zone
    /// 100 m, and step back 20 m. A traveler stopped short of the zone keeps the floor.
    #[test]
    fn a_decided_node_stays_decided() {
        let points = [(0.0, 0.0), (0.0, 1000.0), (0.0, 2000.0)];
        let world = World::new(
            &points,
            &[edge(1, 0, 1, &[(10.0, true)]), edge(2, 1, 2, &[])],
        );
        let params = world.params();
        let p_leave = leave_probability(&params, 0.0, 0.0, &[10.0]);
        let fix = |north: f64, accuracy: f64, i: i64| {
            let point = at((0.0, north));
            Observation {
                lat: point.lat,
                lng: point.lng,
                horizontal_accuracy: accuracy,
                course: Some(0.0),
                speed: Some(10.0),
                timestamp_ms: START_MS + 1000 * i,
                matched: None,
            }
        };
        let mut detector = world.detector();
        let mut i = 0;
        let mut feed = |detector: &mut Detector, north: f64, accuracy: f64| {
            i += 1;
            detector.update(&fix(north, accuracy, i))
        };
        let mut north = 900.0;
        while north < 1060.0 {
            let e = feed(&mut detector, north, 5.0);
            let past = e.along_meters - 1000.0;
            if (-10.0..47.0).contains(&past) {
                assert!((e.floor - p_leave).abs() < 1e-15, "{e:?}");
            }
            north += 10.0;
        }
        // At 1060 m: decided.
        assert_eq!(feed(&mut detector, 1060.0, 5.0).floor, 0.0);
        // Worse fixes, still moving on: the zone would be 100 m, but the node is decided.
        let worse = feed(&mut detector, 1070.0, 50.0);
        assert_eq!(worse.floor, 0.0, "{worse:?}");
        // Back 20 m, inside even the 5 m zone: still decided.
        let back = feed(&mut detector, 1040.0, 5.0);
        assert!(back.along_meters < 1047.0);
        assert_eq!(back.floor, 0.0, "{back:?}");
        println!(
            "C (decided): at 1070 m with 50 m accuracy, floor {}; back at {:.1} m, floor {}",
            worse.floor, back.along_meters, back.floor
        );

        // Stopped 20 m past the node: undecided for as long as the traveler stays.
        let mut detector = world.detector();
        let mut last = None;
        for (i, north) in (0..60).map(|i| (i, (900.0 + 10.0 * i as f64).min(1020.0))) {
            last = Some(detector.update(&fix(north, 5.0, i)));
        }
        let last = last.unwrap();
        assert!((last.floor - p_leave).abs() < 1e-15, "{last:?}");
    }

    /// The fixes of a trip along `path` at `speed`, matched as `matched` says, with no
    /// noise.
    fn trip_fixes(
        path: &[(f64, f64)],
        speed: f64,
        count: usize,
        matched: &dyn Fn(&Seen) -> Option<Matched>,
    ) -> Vec<Fix> {
        fixes(&Trip::along(path, &|_| speed, count), matched)
    }

    /// How a scenario that leaves the route went, from fix `from`: the fixes to `Suspect`
    /// and `OffRoute` after it (none if never), and the table from it to `OffRoute` (or 30
    /// fixes).
    fn leaving(
        name: &str,
        fixes: &[Fix],
        estimates: &[Estimate],
        from: usize,
    ) -> (Option<usize>, Option<usize>) {
        let suspect = first_at(estimates, from, Level::Suspect).map(|i| i - from);
        let off = first_at(estimates, from, Level::OffRoute).map(|i| i - from);
        let end = (from + off.map_or(30, |off| off + 1)).min(estimates.len());
        println!(
            "{name}: Suspect {suspect:?} fixes from fix {from}, OffRoute {off:?}; peak before \
             {:.5}\n{}",
            peak(&estimates[..from]),
            table(fixes, estimates, from.saturating_sub(2)..end)
        );
        (suspect, off)
    }

    /// P: a frontage road beside a street. A straight two-way street with a lane each way,
    /// no node within 500 m; at 12 m/s, the traveler moves over 5 s to 15 m right, then runs
    /// along there for 60 fixes. Matched onto another road once 8 m out, or never matched.
    #[test]
    fn a_frontage_road_beside_a_street() {
        let world = straight();
        let speed = 12.0;
        let start = 30;
        let lead = speed * start as f64;
        let path = [
            (0.0, 0.0),
            (0.0, lead),
            (15.0, lead + 5.0 * speed),
            (15.0, lead + 65.0 * speed),
        ];
        let count = start + 5 + 60;
        let mut outcomes = Vec::new();
        for (name, matched) in [("P (matched)", true), ("P (unmatched)", false)] {
            let fixes = trip_fixes(&path, speed, count, &|seen| {
                if !matched {
                    None
                } else if seen.truth.0 < 8.0 {
                    matched_onto(&world.points, seen, 1)
                } else {
                    matched_at(seen.truth, OFF_EDGE)
                }
            });
            let estimates = run(&world, &fixes);
            outcomes.push(leaving(name, &fixes, &estimates, start));
        }
        println!("P: {outcomes:?}");
        // What the provisional model does: off the route 5 fixes (60 m) after the move
        // begins, the fix after it is 14.6 m out, when matched; a fix later unmatched.
        assert_eq!(
            outcomes,
            [(Some(4), Some(5)), (Some(5), Some(6))],
            "(Suspect, OffRoute) fixes after the move begins"
        );
    }

    /// Q: a frontage road beside a motorway. A one-way edge with 4 lanes, at 28 m/s, a node
    /// with a way off at 8°; the traveler takes it and settles 20 m right. Matched onto the
    /// route's edges until 8 m out, then another road; or never matched.
    #[test]
    fn a_frontage_road_beside_a_motorway() {
        let points = [(0.0, 0.0), (0.0, 1000.0), (0.0, 3000.0)];
        let world = World::new(
            &points,
            &[
                edge(1, 0, 1, &[(8.0, true)]).lanes(Some(4), false),
                edge(2, 1, 2, &[]).lanes(Some(4), false),
            ],
        );
        let speed = 28.0;
        let up = 20.0 / 8.0f64.to_radians().tan();
        let path = [
            (0.0, 0.0),
            (0.0, 1000.0),
            (20.0, 1000.0 + up),
            (20.0, 3000.0),
        ];
        let count = (Path::new(&path).length() / speed) as usize;
        let mut outcomes = Vec::new();
        for (name, matched) in [("Q (matched)", true), ("Q (unmatched)", false)] {
            let fixes = trip_fixes(&path, speed, count, &|seen| {
                if !matched {
                    None
                } else if seen.along <= 1000.0 {
                    matched_onto(&points, seen, 1)
                } else if seen.truth.0 < 8.0 {
                    matched_onto(&points, seen, 2)
                } else {
                    matched_at(seen.truth, OFF_EDGE)
                }
            });
            let estimates = run(&world, &fixes);
            let node = fixes.iter().position(|f| f.along > 1000.0).unwrap();
            outcomes.push(leaving(name, &fixes, &estimates, node));
        }
        println!("Q: {outcomes:?}");
        // What the provisional model does: off the route 4 fixes (110 m) past the node when
        // matched, 5 unmatched.
        assert_eq!(
            outcomes,
            [(Some(3), Some(4)), (Some(4), Some(5))],
            "(Suspect, OffRoute) fixes after the node"
        );
    }

    /// R: lane position on the same 4-lane one-way road: 5.5 m right for 60 fixes, a lane
    /// change over 4 s to 5.5 m left, 60 more; ±3 m of noise, matched onto the route.
    #[test]
    fn changing_lanes_stays_on_the_route() {
        let points = [(0.0, 0.0), (0.0, 5000.0)];
        let world = World::new(&points, &[edge(1, 0, 1, &[]).lanes(Some(4), false)]);
        let speed = 28.0;
        let path = [
            (5.5, 0.0),
            (5.5, 60.0 * speed),
            (-5.5, 64.0 * speed),
            (-5.5, 130.0 * speed),
        ];
        let at_speed = |_| speed;
        let trip = Trip {
            noise: Some(11),
            ..Trip::along(&path, &at_speed, 124)
        };
        let fixes = fixes(&trip, &|seen| matched_onto(&points, seen, 1));
        let estimates = run(&world, &fixes);
        let terms = lateral_terms(&estimates);
        let mean = terms.iter().sum::<f64>() / terms.len() as f64;
        let top = peak(&estimates);
        let at = estimates.iter().position(|e| e.probability == top);
        println!(
            "R: peak {top:.6} at fix {at:?}; lateral mean {mean:.4}, during the change and 5 \
             after (fixes 58..70) {:?}\n{}",
            terms[58..70]
                .iter()
                .map(|t| format!("{t:.2}"))
                .collect::<Vec<_>>(),
            table(&fixes, &estimates, 56..72)
        );
        assert!(
            estimates.iter().all(|e| e.level == Level::OnRoute),
            "{}",
            table(&fixes, &estimates, 0..fixes.len())
        );
    }

    /// S: 12 m to the side of the two-way street for 60 fixes, no node near; matched onto
    /// the route's edge with the matched position on the route, or not matched.
    #[test]
    fn twelve_meters_beside_the_street() {
        let world = straight();
        let speed = 12.0;
        let path = [(12.0, 0.0), (12.0, 2400.0)];
        let mut outcomes = Vec::new();
        for (name, matched) in [("S (matched)", true), ("S (unmatched)", false)] {
            let fixes = trip_fixes(&path, speed, 60, &|seen| {
                matched
                    .then(|| matched_onto(&world.points, seen, 1))
                    .flatten()
            });
            let estimates = run(&world, &fixes);
            outcomes.push(leaving(name, &fixes, &estimates, 0));
        }
        println!("S: {outcomes:?}");
        // What the provisional model does: 12 m out is 5.8 m past the bound, and counts for
        // OFF every fix (1.42 at steady state); matched onto the route, the identity term
        // (−0.69) holds it to OffRoute at the 16th fix, unmatched at the 7th.
        assert_eq!(
            outcomes,
            [(Some(9), Some(15)), (Some(4), Some(6))],
            "(Suspect, OffRoute) fixes from the first"
        );
    }

    /// Fixes along the route `points` at `speed`, matched as `matched` says.
    fn fixes_on_route(
        points: &[(f64, f64)],
        speed: f64,
        count: usize,
        matched: &dyn Fn(&Seen) -> Option<Matched>,
    ) -> Vec<Fix> {
        fixes(&Trip::along(points, &|_| speed, count), matched)
    }

    /// N: a route that comes back past its own start.
    #[test]
    fn a_route_that_passes_near_itself_keeps_the_traveler_at_its_start() {
        // 500 m north, west, back south past the start, and east across 10 m south of it.
        let points = [
            (0.0, 0.0),
            (0.0, 500.0),
            (-100.0, 500.0),
            (-100.0, -10.0),
            (100.0, -10.0),
        ];
        let world = World::new(&points, &[edge(1, 0, 4, &[])]);
        let path = [(0.0, -2.0), (0.0, -2.0)];
        let trip = Trip {
            noise: Some(3),
            course: false,
            ..Trip::along(&path, &|_| 0.0, 30)
        };
        let fixes = fixes(&trip, &|_| None);
        let estimates = run(&world, &fixes);
        for (i, e) in estimates.iter().enumerate() {
            assert!(
                e.along_meters < 100.0,
                "fix {i}\n{}",
                table(&fixes, &estimates, 0..fixes.len())
            );
        }
        println!(
            "N: most along {:.1} m, peak {:.5}",
            estimates.iter().map(|e| e.along_meters).fold(0.0, f64::max),
            peak(&estimates)
        );
    }

    #[test]
    fn one_jump_to_a_later_leg_does_not_advance_the_route() {
        let points = [(0., 0.), (0., 400.), (100., 400.), (100., 0.), (0., 0.)];
        let world = World::new(
            &points,
            &[
                edge(1, 0, 1, &[(0., true)]),
                edge(2, 1, 2, &[]),
                edge(3, 2, 3, &[]),
                edge(4, 3, 4, &[]),
            ],
        );
        let mut fixes = fixes(&Trip::along(&points, &|_| 10., 41), &|seen| {
            matched_at(seen.truth, 1)
        });
        displace(&mut fixes[10], 85., 0.);
        fixes[10].observation.matched = matched_at((100., 100.), 3);
        for speed in [Some(10.), None] {
            fixes[10].observation.speed = speed;
            let estimates = run(&world, &fixes);
            assert_eq!(estimates[10], estimates[9]);
            for (fix, e) in fixes.iter().zip(&estimates).skip(11) {
                assert!((e.along_meters - fix.along).abs() < 0.1, "{e:?}");
                assert_eq!(e.level, Level::OnRoute);
            }
            assert!(estimates[39..].iter().any(|e| e.hazard > 0.01));
        }
    }

    #[test]
    fn sparse_fixes_without_speed_advance_without_accepting_a_single_large_jump() {
        let mut detector = straight().detector();
        let mut fixes = sideways(&[0.; 10], 100.);
        displace(&mut fixes[4], 0., 1000.);
        for (i, fix) in fixes.iter_mut().enumerate() {
            fix.observation.speed = None;
            fix.observation.timestamp_ms = START_MS + i as i64 * 10_000;
            let e = detector.update(&fix.observation);
            let expected = if i == 4 { 400. } else { fix.along };
            assert!((e.along_meters - expected).abs() < 0.1, "{e:?}");
            assert_eq!(e.level, Level::OnRoute);
        }
    }

    #[test]
    fn only_a_newer_fix_can_confirm_a_jump() {
        let mut detector = straight().detector();
        let fixes = sideways(&[0., 0., 0.], 10.);
        let before = detector.update(&fixes[0].observation);
        let jump = Observation {
            lat: at((0., 900.)).lat,
            ..fixes[1].observation
        };
        assert_eq!(detector.try_update(&jump), None);
        assert_eq!(detector.update(&jump), before);
        let after = detector.update(&Observation {
            lat: at((0., 910.)).lat,
            ..fixes[2].observation
        });
        assert!((after.along_meters - 910.).abs() < 0.1);
    }

    #[test]
    fn repeated_or_late_observations_leave_no_evidence() {
        let mut detector = straight().detector();
        let mut control = straight().detector();
        let mut fixes = sideways(&[0.; 25], 10.);
        fixes[20].observation.course = Some(180.);
        for fix in &fixes[..=20] {
            assert_eq!(
                detector.update(&fix.observation),
                control.update(&fix.observation)
            );
        }
        let last = control.last.unwrap();
        for i in [20, 20, 20, 3, 2, 1] {
            assert_eq!(detector.update(&fixes[i].observation), last);
        }
        for fix in &fixes[21..] {
            assert_eq!(
                detector.update(&fix.observation),
                control.update(&fix.observation)
            );
        }
    }

    #[test]
    fn one_noisy_fix_at_a_stop_cannot_supply_a_run_of_headings() {
        let mut fixes = sideways(&[0.; 40], 0.);
        displace(&mut fixes[20], 0., 15.);
        for speed in [Some(0.), None] {
            for fix in &mut fixes {
                fix.observation.speed = speed;
                fix.observation.course = None;
            }
            let estimates = run(&straight(), &fixes);
            assert!(estimates.iter().all(|e| e.level == Level::OnRoute));
            assert!(estimates[22..].iter().all(|e| e.heading_source.is_none()));
            if speed.is_some() {
                assert!(estimates.iter().all(|e| e.heading_source.is_none()));
            }
        }
        // Sustained movement without a course still produces fresh headings.
        let mut moving = sideways(&[0.; 12], 5.);
        for fix in &mut moving {
            fix.observation.course = None;
        }
        assert!(
            run(&straight(), &moving)
                .iter()
                .filter(|e| e.heading_source == Some(HeadingSource::Displacement))
                .count()
                >= 3
        );
    }

    #[test]
    fn a_planned_u_turn_follows_the_return_edge() {
        let mut points: Vec<_> = (0..=40).map(|i| (0., f64::from(i) * 10.)).collect();
        points.extend((0..40).rev().map(|i| (0., f64::from(i) * 10.)));
        let world = World::new(&points, &[edge(1, 0, 40, &[]), edge(2, 40, 80, &[])]);
        for (matched, course) in [(true, true), (true, false), (false, true), (false, false)] {
            let trip = Trip {
                course,
                ..Trip::along(&points, &|_| 10., 80)
            };
            let fixes = fixes(&trip, &|seen| {
                if matched {
                    matched_at(seen.truth, if seen.i > 40 { 2 } else { 1 })
                } else {
                    None
                }
            });
            let estimates = run(&world, &fixes);
            for (e, fix) in estimates.iter().zip(fixes).skip(41) {
                assert!(
                    (e.along_meters - fix.along).abs() < 0.1,
                    "matched {matched} course {course} {e:?}"
                );
                assert_eq!(e.level, Level::OnRoute);
            }
        }
    }

    #[test]
    fn the_short_arc_crosses_the_antimeridian_in_both_directions() {
        for sign in [1., -1.] {
            let points = [
                GeographicCoordinate {
                    lat: 0.,
                    lng: sign * 179.999,
                },
                GeographicCoordinate {
                    lat: 0.,
                    lng: -sign * 179.999,
                },
            ];
            let mut detector =
                Detector::new(&points, &straight().context, NavigationMode::Driving).unwrap();
            let base = sideways(&[0.], 11.)[0].observation;
            for i in 0..=20 {
                let lng = 179.999 + f64::from(i) * 0.0001;
                let e = detector.update(&Observation {
                    lat: 0.,
                    lng: sign * if lng > 180. { lng - 360. } else { lng },
                    timestamp_ms: START_MS + i64::from(i) * 1000,
                    course: None,
                    ..base
                });
                assert!(e.distance_meters < 0.01, "{e:?}");
                assert!((e.along_meters - 11.1195 * f64::from(i)).abs() < 0.1);
                assert_eq!(e.level, Level::OnRoute);
            }
            assert!(
                detector
                    .line
                    .nearest(&Frame::at(0., 0.), 0., f64::INFINITY)
                    .distance
                    > 19_000_000.
            );
        }
    }

    /// Over Seattle's tiles, from `CARDINAL_SEATTLE_TILES` (real data, so not in the
    /// repository): routes from the router itself, simulated and matched as navigation
    /// matches them, each fix fed to a detector. Run them in a release build:
    ///
    /// ```sh
    /// CARDINAL_SEATTLE_TILES=... cargo test --release -p routing_flutter off_route -- \
    ///     --ignored --nocapture
    /// ```
    mod seattle {
        use super::*;
        use crate::api::directions::NavigableRoute;
        use crate::api::matching::MatchedPosition;
        use crate::api::navigation::{NavLocation, match_limit};
        use crate::api::route_context::tests::seattle::{
            drive, fixes as simulate, point, route, router,
        };
        use crate::api::router::OfflineRouter;
        use std::time::Instant;

        /// Well-known public places, at the points this crate's other Seattle tests use.
        const LANDMARKS: [(&str, f64, f64); 10] = [
            ("Northgate", 47.7062, -122.3255),
            ("Sea-Tac", 47.4502, -122.3088),
            ("Pike Place", 47.6094, -122.3422),
            ("Seattle Center", 47.6205, -122.3493),
            ("Fremont", 47.6510, -122.3500),
            ("University of Washington", 47.6553, -122.3035),
            ("Green Lake", 47.6800, -122.3280),
            ("Wallingford", 47.6610, -122.3350),
            ("Westlake", 47.6114, -122.3375),
            ("Cal Anderson Park", 47.6170378, -122.3191692),
        ];

        /// Today's driving thresholds ([`MatchAwareDeviation`]'s): a matched position 10 m
        /// from the route is off it, a raw fix 50 m, and a fix worse than 25 m says nothing.
        ///
        /// [`MatchAwareDeviation`]: crate::api::navigation
        const TODAY_MATCHED: f64 = 10.0;
        const TODAY_RAW: f64 = 50.0;
        const TODAY_ACCURACY: f64 = 25.0;

        /// A simulated drive along `route` at 15 m/s (as the route context's Seattle tests
        /// make it: fixes at most 15 m apart, a second apart), each fix with its match
        /// through the app's window (the last up to 30 fixes), the first unmatched as there.
        fn matched_drive(
            router: &OfflineRouter,
            route: &NavigableRoute,
        ) -> Vec<(NavLocation, Option<MatchedPosition>)> {
            let fixes = simulate(route, 15.0);
            matched(router, &fixes, fixes.len())
        }

        /// The first `count` of `fixes`, each with its match, as [`matched_drive`] makes them.
        fn matched(
            router: &OfflineRouter,
            fixes: &[NavLocation],
            count: usize,
        ) -> Vec<(NavLocation, Option<MatchedPosition>)> {
            (0..fixes.len().min(count))
                .map(|i| {
                    let matched = (i > 0)
                        .then(|| {
                            router.match_position(
                                NavigationMode::Driving,
                                false,
                                fixes[i.saturating_sub(29)..=i].to_vec(),
                            )
                        })
                        .flatten();
                    (fixes[i], matched)
                })
                .collect()
        }

        fn observation(fix: &NavLocation, matched: Option<&MatchedPosition>) -> Observation {
            Observation {
                lat: fix.lat,
                lng: fix.lng,
                horizontal_accuracy: fix.horizontal_accuracy,
                course: fix.course,
                speed: fix.speed,
                timestamp_ms: fix.timestamp_ms,
                matched: matched.map(|m| Matched {
                    lat: m.lat,
                    lng: m.lng,
                    edge: m.edge_id,
                }),
            }
        }

        /// The index of the line's point that starts the segment `along` meters along it.
        fn shape_index(line: &Line, along: f64) -> usize {
            line.cum
                .partition_point(|&c| c <= along)
                .saturating_sub(1)
                .min(line.points.len() - 2)
        }

        /// The point `along` meters along the line.
        fn point_at(line: &Line, along: f64) -> GeographicCoordinate {
            let i = shape_index(line, along.clamp(0.0, line.length()));
            let (a, b) = (line.points[i], line.points[i + 1]);
            let length = line.cum[i + 1] - line.cum[i];
            let t = if length > 0.0 {
                ((along - line.cum[i]) / length).clamp(0.0, 1.0)
            } else {
                0.0
            };
            GeographicCoordinate {
                lat: a.lat + t * (b.lat - a.lat),
                lng: a.lng + t * (b.lng - a.lng),
            }
        }

        /// How far from the whole of `line` a point is, in meters.
        fn distance_from(line: &Line, lat: f64, lng: f64) -> f64 {
            line.nearest(&Frame::at(lat, lng), 0.0, f64::INFINITY)
                .distance
        }

        /// Where along `b` it first moves more than 2 m from `a`'s line, sampled every meter,
        /// and where along `a` that is; none if it never does.
        fn divergence(a: &Line, b: &Line) -> Option<(f64, f64)> {
            let mut along_a = 0.0;
            let mut s = 0.0;
            while s <= b.length() {
                let p = point_at(b, s);
                let frame = Frame::at(p.lat, p.lng);
                let near = a.nearest(&frame, along_a - 30.0, along_a + 60.0);
                if near.distance <= 2.0 {
                    along_a = near.along;
                } else if a.nearest(&frame, 0.0, f64::INFINITY).distance > 2.0 {
                    return Some((s, along_a));
                }
                s += 1.0;
            }
            None
        }

        /// The heading from one point to another.
        fn heading_between(from: GeographicCoordinate, to: GeographicCoordinate) -> f64 {
            let (east, north) = Frame::at(from.lat, from.lng).xy(to.lat, to.lng);
            bearing(east, north)
        }

        /// R1: a drive along the route it navigates.
        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES"]
        fn a_drive_along_the_route_stays_on_it() {
            let router = router();
            let route = drive(&router);
            let context = router
                .route_context(&route, NavigationMode::Driving, false)
                .unwrap();
            let geometry = &route.route.geometry;
            let line = Line::new(geometry).unwrap();
            let trip = matched_drive(&router, &route);
            let mut detector = Detector::new(geometry, &context, NavigationMode::Driving).unwrap();
            let estimates: Vec<Estimate> = trip
                .iter()
                .map(|(fix, matched)| detector.update(&observation(fix, matched.as_ref())))
                .collect();
            let count = |level| estimates.iter().filter(|e| e.level == level).count();
            let on = count(Level::OnRoute);
            println!(
                "R1: {} fixes ({} matched onto an edge), {:.1} km; peak {:.5}; {on} OnRoute, {} \
                 Suspect, {} OffRoute",
                estimates.len(),
                trip.iter()
                    .filter(|(_, m)| m.is_some_and(|m| m.edge_id.is_some()))
                    .count(),
                line.length() / 1000.0,
                peak(&estimates),
                count(Level::Suspect),
                count(Level::OffRoute),
            );
            let edge_at = |along: f64| {
                let shape = shape_index(&line, along) as u32;
                context
                    .edges()
                    .iter()
                    .find(|edge| shape < edge.end_shape_index)
                    .or(context.edges().last())
                    .map_or_else(String::new, |edge| {
                        format!("{} {}", edge.road_class, edge.road_use)
                    })
            };
            let row = |i: usize| {
                let e = &estimates[i];
                format!(
                    "  fix {i:>5} shape {:>5} ({}) y {:>6.1} lane {:>5.1} h {:>4.1} lat {:>5.2} \
                     head {} ({:?}) ident {} (on route {:?}, near branch {}) match {} ({:?} m) \
                     prior {:.5} floor {:.5} p {:.5} {:?}",
                    shape_index(&line, e.along_meters),
                    edge_at(e.along_meters),
                    e.lateral_meters,
                    e.lane_offset_meters,
                    e.half_width_meters,
                    e.terms.lateral,
                    term(e.terms.heading),
                    e.heading_source,
                    term(e.terms.identity),
                    e.edge_on_route,
                    e.near_branch,
                    term(e.terms.matched),
                    e.matched_distance_meters.map(|d| (d * 10.0).round() / 10.0),
                    e.prior,
                    e.floor,
                    e.probability,
                    e.level,
                )
            };
            for i in (0..estimates.len()).filter(|&i| estimates[i].level != Level::OnRoute) {
                println!("{}", row(i));
            }
            let mut order: Vec<usize> = (0..estimates.len()).collect();
            order.sort_by(|&a, &b| {
                estimates[b]
                    .probability
                    .total_cmp(&estimates[a].probability)
            });
            println!("  the 10 highest:");
            for &i in &order[..10.min(order.len())] {
                println!("{}", row(i));
            }
            // The matched term while driving the route itself: how often the matcher's position
            // was more than 10 m from it, and the longest run of such fixes.
            let fired: Vec<bool> = estimates
                .iter()
                .map(|e| e.terms.matched.is_some_and(|m| m > 0.0))
                .collect();
            let (mut longest, mut run) = (0, 0);
            for &f in &fired {
                run = if f { run + 1 } else { 0 };
                longest = longest.max(run);
            }
            println!(
                "  matched term fired on {} fixes (matched position > 10 m from the route); \
                 longest run {longest}; fixes {:?}",
                fired.iter().filter(|&&f| f).count(),
                (0..fired.len()).filter(|&i| fired[i]).collect::<Vec<_>>(),
            );
            // The road's half-width as the fixes found it, and the farthest the lane position
            // went from the line.
            let mut widths: std::collections::BTreeMap<String, usize> = Default::default();
            for e in &estimates {
                *widths
                    .entry(format!("{:.2}", e.half_width_meters))
                    .or_default() += 1;
            }
            let (widest, at) = estimates
                .iter()
                .enumerate()
                .map(|(i, e)| (e.lane_offset_meters.abs(), i))
                .fold((0.0, 0), |a, b| if b.0 > a.0 { b } else { a });
            let terms: Vec<f64> = estimates.iter().map(|e| e.terms.lateral).collect();
            println!(
                "  half-width (m): fixes {widths:?}; largest |lane offset| {widest:.2} m at fix \
                 {at}; lateral term mean {:.3}, most {:.3}, fixes with it above 0: {}\n{}",
                terms.iter().sum::<f64>() / terms.len().max(1) as f64,
                terms.iter().copied().fold(f64::NEG_INFINITY, f64::max),
                terms.iter().filter(|&&t| t > 0.0).count(),
                row(at),
            );
            assert!(on * 100 >= estimates.len() * 97);
        }

        /// R3: what [`Detector::update`] costs, over R1's drive.
        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES"]
        fn update_cost() {
            let router = router();
            let route = drive(&router);
            let context = router
                .route_context(&route, NavigationMode::Driving, false)
                .unwrap();
            let geometry = &route.route.geometry;
            let observations: Vec<Observation> = matched_drive(&router, &route)
                .iter()
                .map(|(fix, matched)| observation(fix, matched.as_ref()))
                .collect();
            let passes = 50;
            let mut total = 0.0;
            let mut sink = 0.0;
            for _ in 0..passes {
                let mut detector =
                    Detector::new(geometry, &context, NavigationMode::Driving).unwrap();
                let started = Instant::now();
                for observation in &observations {
                    sink += detector.update(observation).probability;
                }
                total += started.elapsed().as_secs_f64();
            }
            let started = Instant::now();
            let made = Detector::new(geometry, &context, NavigationMode::Driving).is_some();
            let construction = started.elapsed().as_secs_f64();
            println!(
                "R3: {} updates x {passes} passes over {} points, {} edges: mean {:.3} µs per \
                 update; construction {:.1} µs ({made}; checksum {sink:.3})",
                observations.len(),
                geometry.len(),
                context.edge_count(),
                total / (passes * observations.len()) as f64 * 1e6,
                construction * 1e6,
            );
        }

        /// One spliced trip: navigating route A, driving route B.
        struct Splice {
            origin: &'static str,
            a: &'static str,
            b: &'static str,
            route_a: NavigableRoute,
            route_b: NavigableRoute,
            /// Meters along B, and along A, where B leaves A.
            along_b: f64,
            along_a: f64,
        }

        /// What one spliced trip came to, in seconds from the parting.
        struct Outcome {
            name: String,
            /// A's road there, and the angle between the two routes 30 m on.
            place: String,
            angle: f64,
            suspect: Option<f64>,
            off: Option<f64>,
            off_meters: Option<f64>,
            /// The highest probability before the parting.
            before: f64,
            /// When today's detector would have asked for a new route.
            today: Option<f64>,
        }

        /// The spliced trips the provisional model puts off the route later than 20 s after
        /// the parting, and when (none: not within 1500 m).
        const LATE: [(&str, Option<f64>); 0] = [];

        /// When revision 1 of the model (distance and drift terms, before the lateral term)
        /// put each spliced trip off the route, in seconds from the parting.
        const REVISION_1: [(&str, f64); 20] = [
            ("Northgate -> Sea-Tac / Pike Place", 11.0),
            ("Northgate -> Sea-Tac / Seattle Center", 11.8),
            ("Sea-Tac -> Northgate / Pike Place", 10.3),
            ("Sea-Tac -> Northgate / Seattle Center", 7.8),
            ("Pike Place -> Northgate / Sea-Tac", 2.0),
            ("Pike Place -> Northgate / University of Washington", 1.8),
            (
                "Seattle Center -> Northgate / University of Washington",
                1.7,
            ),
            ("Seattle Center -> Northgate / Green Lake", 9.4),
            ("Fremont -> Northgate / Sea-Tac", 2.6),
            ("Fremont -> Northgate / Green Lake", 2.7),
            ("University of Washington -> Northgate / Sea-Tac", 2.2),
            ("University of Washington -> Northgate / Green Lake", 1.7),
            ("Green Lake -> Northgate / Sea-Tac", 1.8),
            ("Green Lake -> Sea-Tac / Pike Place", 10.1),
            ("Wallingford -> Northgate / Sea-Tac", 1.6),
            ("Wallingford -> Northgate / University of Washington", 2.2),
            ("Westlake -> Northgate / Sea-Tac", 2.4),
            ("Westlake -> Northgate / University of Washington", 2.6),
            ("Cal Anderson Park -> Northgate / Sea-Tac", 5.0),
            ("Cal Anderson Park -> Northgate / Seattle Center", 4.7),
        ];

        /// R2: navigating one route while driving another that leaves it.
        #[test]
        #[ignore = "needs CARDINAL_SEATTLE_TILES"]
        fn leaving_the_route_for_another_is_off_it_within_20_seconds() {
            let router = router();
            let mut splices: Vec<Splice> = Vec::new();
            let mut candidates = 0;
            for (o, &(origin, lat, lng)) in LANDMARKS.iter().enumerate() {
                let routes: Vec<(&'static str, NavigableRoute, Line)> = LANDMARKS
                    .iter()
                    .enumerate()
                    .filter(|&(d, _)| d != o)
                    .filter_map(|(_, &(name, to_lat, to_lng))| {
                        let found = route(
                            &router,
                            NavigationMode::Driving,
                            false,
                            point(lat, lng),
                            point(to_lat, to_lng),
                        )?;
                        let line = Line::new(&found.route.geometry)?;
                        Some((name, found, line))
                    })
                    .collect();
                let mut taken: Vec<GeographicCoordinate> = Vec::new();
                for (a, route_a, line_a) in &routes {
                    for (b, route_b, line_b) in &routes {
                        if a == b {
                            continue;
                        }
                        let Some((along_b, along_a)) = divergence(line_a, line_b) else {
                            continue;
                        };
                        if along_b < 300.0
                            || line_a.length() - along_a < 300.0
                            || line_b.length() - along_b < 600.0
                        {
                            continue;
                        }
                        candidates += 1;
                        // One pair for each place the routes part.
                        let at = point_at(line_b, along_b);
                        if taken
                            .iter()
                            .any(|t| meters_between(t.lat, t.lng, at.lat, at.lng) < 50.0)
                            || taken.len() >= 2
                        {
                            continue;
                        }
                        taken.push(at);
                        splices.push(Splice {
                            origin,
                            a,
                            b,
                            route_a: route_a.clone(),
                            route_b: route_b.clone(),
                            along_b,
                            along_a,
                        });
                    }
                }
            }
            println!(
                "R2: {candidates} pairs share 300 m or more of their start; {} taken (at most \
                 two places of parting from each origin)",
                splices.len()
            );
            assert!(splices.len() >= 6);

            let mut results: Vec<Outcome> = Vec::new();
            for splice in &splices {
                let context_a = router
                    .route_context(&splice.route_a, NavigationMode::Driving, false)
                    .unwrap();
                let geometry_a = &splice.route_a.route.geometry;
                let line_a = Line::new(geometry_a).unwrap();
                let line_b = Line::new(&splice.route_b.route.geometry).unwrap();
                // Where along B each fix is; the trip is cut 1500 m (100 s) past the parting.
                let simulated = simulate(&splice.route_b, 15.0);
                let mut along = Vec::with_capacity(simulated.len());
                let mut previous = 0.0;
                for (i, fix) in simulated.iter().enumerate() {
                    let frame = Frame::at(fix.lat, fix.lng);
                    let (lo, hi) = if i == 0 {
                        (0.0, 300.0)
                    } else {
                        (previous - 30.0, previous + 60.0)
                    };
                    previous = line_b.nearest(&frame, lo, hi).along;
                    along.push(previous);
                    if previous >= splice.along_b + 1500.0 {
                        break;
                    }
                }
                let trip = matched(&router, &simulated, along.len());
                let mut detector =
                    Detector::new(geometry_a, &context_a, NavigationMode::Driving).unwrap();
                let estimates: Vec<Estimate> = trip
                    .iter()
                    .map(|(fix, matched)| detector.update(&observation(fix, matched.as_ref())))
                    .collect();
                let crossing = along.iter().position(|&s| s >= splice.along_b).unwrap();
                let crossed = if crossing == 0 {
                    0.0
                } else {
                    let (s0, s1) = (along[crossing - 1], along[crossing]);
                    (crossing - 1) as f64 + (splice.along_b - s0) / (s1 - s0).max(1e-9)
                };
                let when = |i: usize| {
                    format!(
                        "{:+5.1} s {:+6.1} m (fix {i})",
                        i as f64 - crossed,
                        along[i] - splice.along_b
                    )
                };
                let suspect = first_at(&estimates, crossing, Level::Suspect);
                let off = first_at(&estimates, crossing, Level::OffRoute);
                let before = peak(&estimates[..crossing]);

                // Today's detector, by its rule: the matched position if there's a plausible
                // match (30 m, or twice the accuracy; 70% of that to return to matches after
                // a raw fix), else the raw fix, off when farther from the route's line than
                // 10 m or 50 m, with fixes worse than 25 m saying nothing; a reroute once off
                // for 3 seconds without a break.
                let mut on_raw = false;
                let today: Vec<bool> = trip
                    .iter()
                    .map(|(fix, matched)| {
                        let limit = match_limit(fix.horizontal_accuracy);
                        let allowed = if on_raw { 0.7 * limit } else { limit };
                        let plausible = matched
                            .filter(|m| meters_between(fix.lat, fix.lng, m.lat, m.lng) <= allowed);
                        on_raw = plausible.is_none();
                        let (lat, lng, threshold) = match plausible {
                            Some(m) => (m.lat, m.lng, TODAY_MATCHED),
                            None => (fix.lat, fix.lng, TODAY_RAW),
                        };
                        fix.horizontal_accuracy <= TODAY_ACCURACY
                            && distance_from(&line_a, lat, lng) > threshold
                    })
                    .collect();
                let reroute = (0..today.len().saturating_sub(3))
                    .find(|&j| today[j..=j + 3].iter().all(|&off| off));
                let reroute_text = reroute.map_or_else(
                    || "none".to_owned(),
                    |j| format!("{:+5.1} s (off from fix {j})", j as f64 + 3.0 - crossed),
                );

                let place = point_at(&line_a, splice.along_a);
                let shape = shape_index(&line_a, splice.along_a) as u32;
                let edge = context_a
                    .edges()
                    .iter()
                    .find(|edge| shape < edge.end_shape_index)
                    .or(context_a.edges().last())
                    .unwrap();
                let angle = angdiff(
                    heading_between(place, point_at(&line_a, splice.along_a + 30.0)),
                    heading_between(place, point_at(&line_b, splice.along_b + 30.0)),
                );
                let ways_off: usize = context_a
                    .edges()
                    .iter()
                    .filter(|e| {
                        let end =
                            line_a.cum[(e.end_shape_index as usize).min(line_a.points.len() - 1)];
                        (end - splice.along_a).abs() < 30.0
                    })
                    .map(|e| e.branches.iter().filter(|b| b.traversable).count())
                    .sum();
                println!(
                    "\n{} -> {} (A) / {} (B): parting {:.0} m in; A there: {} {}; {angle:.0}° \
                     apart 30 m on; {ways_off} traversable ways off at A's nodes within 30 m\n  \
                     Suspect {}\n  OffRoute {}\n  peak before parting {before:.5}\n  today's \
                     reroute {reroute_text}",
                    splice.origin,
                    splice.a,
                    splice.b,
                    splice.along_b,
                    edge.road_class,
                    edge.road_use,
                    suspect.map_or_else(|| "never".to_owned(), when),
                    off.map_or_else(|| "never".to_owned(), when),
                );
                let fixes: Vec<Fix> = trip
                    .iter()
                    .zip(&along)
                    .map(|((fix, matched), &s)| Fix {
                        observation: observation(fix, matched.as_ref()),
                        along: s,
                        position: (0.0, 0.0),
                    })
                    .collect();
                let to = off.unwrap_or(crossing + 20) + 3;
                print!(
                    "{}",
                    table(&fixes, &estimates, crossing.saturating_sub(3)..to)
                );
                if let Some(top) = (0..crossing).max_by(|&a, &b| {
                    estimates[a]
                        .probability
                        .total_cmp(&estimates[b].probability)
                }) {
                    print!(
                        "  the peak before the parting, {}:\n{}",
                        when(top),
                        table(&fixes, &estimates, top.saturating_sub(2)..top + 3)
                    );
                }
                let seconds = |i: usize| i as f64 - crossed;
                results.push(Outcome {
                    name: format!("{} -> {} / {}", splice.origin, splice.a, splice.b),
                    place: format!("{} {}, {angle:.0}°", edge.road_class, edge.road_use),
                    angle,
                    suspect: suspect.map(seconds),
                    off: off.map(seconds),
                    off_meters: off.map(|i| along[i] - splice.along_b),
                    before,
                    today: reroute.map(|j| j as f64 + 3.0 - crossed),
                });
            }
            let show = |value: Option<f64>| {
                value.map_or_else(|| "never".to_owned(), |v| format!("{v:.1}"))
            };
            let first = |name: &str| {
                REVISION_1
                    .iter()
                    .find(|(n, _)| *n == name)
                    .map(|&(_, off)| off)
            };
            println!(
                "\n{:<62} {:<26} {:>8} {:>8} {:>8} {:>8} {:>8} {:>8}",
                "navigating A, driving B",
                "A at the parting",
                "Suspect",
                "OffRoute",
                "(m)",
                "rev 1",
                "peak",
                "today"
            );
            for r in &results {
                println!(
                    "{:<62} {:<26} {:>8} {:>8} {:>8} {:>8} {:>8.4} {:>8}",
                    r.name,
                    r.place,
                    show(r.suspect),
                    show(r.off),
                    show(r.off_meters),
                    show(first(&r.name)),
                    r.before,
                    show(r.today)
                );
            }
            // Against today's detector: who is first, and by how much on average (the model's
            // time less today's), for sharp partings and shallow ones.
            let (mut sooner, mut later, mut same) = (0, 0, 0);
            for r in &results {
                match (r.off, r.today) {
                    (Some(off), Some(today)) if off < today => sooner += 1,
                    (Some(off), Some(today)) if off > today => later += 1,
                    (Some(_), Some(_)) => same += 1,
                    (Some(_), None) => sooner += 1,
                    (None, _) => later += 1,
                }
            }
            println!(
                "OffRoute before today's reroute: {sooner}; after: {later}; at the same time: {same}"
            );
            let against_first: Vec<f64> = results
                .iter()
                .filter_map(|r| Some(r.off? - first(&r.name)?))
                .collect();
            println!(
                "against revision 1: {} sooner, {} later, {} within 0.05 s; mean {:+.2} s",
                against_first.iter().filter(|&&d| d < -0.05).count(),
                against_first.iter().filter(|&&d| d > 0.05).count(),
                against_first.iter().filter(|&&d| d.abs() <= 0.05).count(),
                against_first.iter().sum::<f64>() / against_first.len().max(1) as f64,
            );
            for (name, sharp) in [("sharp (≥ 30°)", true), ("shallow (< 30°)", false)] {
                let differences: Vec<f64> = results
                    .iter()
                    .filter(|r| (r.angle >= 30.0) == sharp)
                    .filter_map(|r| Some(r.off? - r.today?))
                    .collect();
                println!(
                    "{name}: {} pairs, mean OffRoute − today's reroute {:+.2} s ({:?})",
                    differences.len(),
                    differences.iter().sum::<f64>() / differences.len().max(1) as f64,
                    differences
                        .iter()
                        .map(|d| (d * 10.0).round() / 10.0)
                        .collect::<Vec<_>>(),
                );
            }
            let commit = Params::for_mode(NavigationMode::Driving).commit_threshold;
            for r in &results {
                assert!(r.before < commit, "{}: {}", r.name, r.before);
                // Expected OffRoute within 20 s of the parting by design estimate; the
                // provisional model gives M s for these, all exits that leave a motorway (or
                // a ramp) at a shallow angle and run alongside it. On the 1500 m after the
                // parting, `None` means never.
                let late = LATE.iter().find(|(name, _)| *name == r.name);
                match late {
                    Some((_, Some(m))) => assert!(
                        r.off.is_some_and(|off| (off - m).abs() < 0.5),
                        "{}: {:?}",
                        r.name,
                        r.off
                    ),
                    Some((_, None)) => assert_eq!(r.off, None, "{}", r.name),
                    None => assert!(
                        r.off.is_some_and(|off| off <= 20.0),
                        "{}: {:?}",
                        r.name,
                        r.off
                    ),
                }
            }
        }
    }
}
