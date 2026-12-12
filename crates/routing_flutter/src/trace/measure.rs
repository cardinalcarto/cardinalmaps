//! The measurement of one driving navigation session: from each fix's match to drives along
//! whole edges and approaches to controls, with the rules of "What the phone leaves out"
//! (`valinor/docs/traffic-priors-from-traces.md`) applied as it goes.
//!
//! Navigation matches each fix with a window of the fixes before it
//! ([`crate::api::matching`]). The measurement reads the same answer: where each fix of the
//! window matched, and the IDs of the path's edges. Between two consecutive fixes (a *step*),
//! the path is the answer's edges from the first fix's to the second's; the step's time is
//! divided along it (see "Timing"), which times the moments the car crossed each node.
//! An edge entered and left at seen moments is a *whole* edge: its drive is its length over
//! the time between, less any time queued at a control.
//!
//! # States
//!
//! | State | What it holds |
//! |---|---|
//! | Unanchored | No fix to measure from: at the start, and after a break. |
//! | Partway | The last fix, on an edge the car was already on when it was anchored there (or that a long standstill spoiled). The edge can't count. |
//! | Whole | The last fix, on an edge the car entered at a seen moment. |
//!
//! # Transitions
//!
//! | From | To | When |
//! |---|---|---|
//! | Unanchored | Partway | A confident fix (see "Confidence") anchors the measurement on its edge. |
//! | Unanchored | Unanchored | A fix that isn't confident. |
//! | Partway or Whole | the same | A step along the same edge. |
//! | Partway or Whole | Whole | A step onto a later edge: the edge left is completed, and so is each edge the step crossed whole. |
//! | Whole | Partway | The car stood still on the edge for over [`STANDSTILL_SECONDS`], without creeping [`CREEP_METRES`]. |
//! | Partway or Whole | Unanchored, then Partway if the fix is confident | A break: the fix isn't confident; the path between it and the last is broken; the last fix's match moved to another edge (the matcher changed its mind); fix times didn't go forward; or a gap (see "Gaps") is too long or its path in doubt. |
//! | any | (done) | [`Measurement::finish`]. |
//!
//! A completed edge *counts* if it is whole, its road class is reported
//! ([`valinor_trace_report::reportable_class`]), it has a default speed, and it starts at least
//! [`TRIM_METRES`] after the session's start, and no part of it is within [`TRIM_METRES`] of
//! one of the trip's stops (see "Stops"). It then waits as
//! *pending* until the car has driven [`TRIM_METRES`] past its end and its match has settled
//! (the car left it [`SETTLE_SECONDS`] ago, or the window no longer reaches back to it), and
//! only then is counted for good:
//!
//! | Pending edge | Becomes | When |
//! |---|---|---|
//! | pending | counted | The car is [`TRIM_METRES`] past its end, and its match has settled. |
//! | pending | dropped | A later window's path doesn't hold it (the matcher changed its mind about it), or the session finishes. |
//!
//! So the first and last [`TRIM_METRES`] of a session, and as much around each stop,
//! are left out, and an edge only partly within them is left out whole.
//!
//! # Stops
//!
//! The trip's stops are given when the session starts, and an edge counts only if no part
//! of its shape is within [`TRIM_METRES`] of one, in a straight line, which leaves out at
//! least as much as [`TRIM_METRES`] driven either side, and more on a winding road.
//! This doesn't wait for navigation to say a stop was passed: navigation says so late, or
//! not at all, for a stop the route passes through mid-step (one left after a reroute), and
//! the edges before the stop would by then have counted. An edge whose distance can't be
//! read doesn't count.
//!
//! # Confidence
//!
//! A fix is confident when it matched (on its own, or interpolated between its neighbours'
//! matches: both are on the matched path), and its match is within navigation's
//! [`match_limit`] of it: the same test navigation applies before following a match, without
//! its hysteresis, which is about what to show, not whether the match is right.
//! A whole edge is confidently matched when every fix along it was, the path between them was
//! unbroken, every later window put the car's last fix on the same edge, and every later
//! window that reaches back over the edge, until it is counted, still holds it.
//!
//! # Timing
//!
//! A step's time is divided among the parts of the edges it covers in proportion to their
//! default travel times (their length over the edge's default speed), or to their lengths if
//! an edge has no default speed: as if the car kept the same pace relative to each road's
//! default speed. Between fixes a second apart this hardly matters; across a gap it decides
//! which edge the time is charged to.
//!
//! # Gaps
//!
//! A step longer than [`GAP_SECONDS`] is a gap in positioning. Its edges count, timed from
//! the fixes either side as any step's, when the matched path across it is the one plausible
//! path: the gap is at most [`MAX_GAP_SECONDS`], and the path is at most
//! [`GAP_DETOUR_RATIO`] times as long as the straight line between the two matches, plus
//! [`GAP_DETOUR_SLACK_METRES`]. A path that nearly follows the straight line has no rival:
//! any other way round is longer by at least the detour to a parallel road and back.
//! A longer path (a corner on a grid, say) has rivals of about the same length, so it is in
//! doubt. Navigation's window starts over after a gap of over 10 s, so for those the API
//! matches the fix before the gap with the window ([`Measurement::bridge_from`]).
//!
//! # Queuing
//!
//! Time spent below [`QUEUE_SPEED`] within [`QUEUE_METRES`] before a signal or stop sign
//! (as costing finds them: [`valinor_sif::control_delay::controlled_movement`]) is queued time
//! for that approach. It is left out of the moving seconds of the edges it was spent on, with
//! the metres crept meanwhile (an edge left with under [`MIN_MOVING_METRES`] has no drive), and
//! reported in the approach's control row, with the movement into the next edge. An approach
//! counts when the edge into the control counts, the [`QUEUE_METRES`] before it were driven
//! without a break, and it isn't a U-turn. Each second is queued for one control at most.
//!
//! # Odometer
//!
//! Trims are measured in distance driven: along the matched path for steps, and as the crow
//! flies between fixes across a break, which is never more than was driven, so a trim is never
//! shorter than it should be.

use super::answer::{Answer, OnEdge};
use super::clock::hour_of_week;
use super::graph::{EdgeFacts, Graph, Place};
use crate::api::navigation::{NavLocation, match_limit, meters_between};
use core::num::NonZeroU8;
use std::collections::VecDeque;
use valhalla_graphtile::GraphId;
use valinor_trace_report::{Control, HourOfWeek, Movement, RoadClass};

/// How far from the session's start and end, in metres driven, and from each stop, in a
/// straight line, edges are left out. Provisional ("The start, the end, and waypoints are
/// left out").
pub(crate) const TRIM_METRES: f64 = 300.0;

/// How long after the car left an edge its match is taken as settled, in seconds, when the
/// window reaches back further than that: a later window can still move the edge, but one
/// counted isn't taken back. It is the wait the measurement had when navigation's window was
/// 30 s long and no later window could reach an edge left that long ago; without it a session
/// would lose as much of its end as the window is long. Provisional.
pub(crate) const SETTLE_SECONDS: f64 = 30.0;

/// How long the car may stand still on an edge before the edge is left out, in seconds.
/// Provisional ("Long stops" in "Not yet decided").
pub(crate) const STANDSTILL_SECONDS: f64 = 300.0;

/// How far the car must move for a stop to be creeping, not standing still, in metres.
/// Provisional: about a car's length, and more than a matched position wanders while the car
/// stands.
pub(crate) const CREEP_METRES: f64 = 5.0;

/// A step longer than this, in seconds, is a gap in positioning (fixes come a second apart
/// while navigating). Provisional.
pub(crate) const GAP_SECONDS: f64 = 5.0;

/// The longest gap whose edges can count, in seconds: past it the phone can't tell whether the
/// car stood still. Provisional ("Gaps" in "Not yet decided").
pub(crate) const MAX_GAP_SECONDS: f64 = 300.0;

/// How many times the straight line between its ends a gap's path may be, for it to be the one
/// plausible path. Provisional (see "Gaps").
pub(crate) const GAP_DETOUR_RATIO: f64 = 1.2;

/// What a gap's path may be longer than [`GAP_DETOUR_RATIO`] allows, in metres, for the turns
/// at its ends. Provisional (see "Gaps").
pub(crate) const GAP_DETOUR_SLACK_METRES: f64 = 50.0;

/// How far before a control a slow car is queued for it, in metres. Provisional ("Queuing").
pub(crate) const QUEUE_METRES: f64 = 150.0;

/// Below this speed a car is queued, in metres per second: walking pace. Provisional.
pub(crate) const QUEUE_SPEED: f64 = 1.4;

/// The least distance an edge's drive must have left once its queue is taken out, in metres;
/// an edge the car only queued along has no drive.
pub(crate) const MIN_MOVING_METRES: f64 = 1.0;

/// When the car entered an edge, and the UTC offset of local time then.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Entry {
    ms: f64,
    utc_offset_seconds: i32,
}

/// The edge the car is on.
#[derive(Clone, Copy, Debug)]
struct Run {
    /// Tells the edge's slices from other edges', and its pending drive from others.
    id: u64,
    edge: GraphId,
    facts: EdgeFacts,
    /// When the car entered the edge; none if it entered unseen, or the edge was spoiled.
    entered: Option<Entry>,
    /// The odometer where the car entered the edge.
    start_odo: f64,
    /// When the car last moved [`CREEP_METRES`], and the odometer then.
    still_since_ms: f64,
    still_odo: f64,
    /// The furthest along the edge the car has been matched (0 at its start, 1 at its end):
    /// only progress beyond it counts, so a matched position wandering back and forth while
    /// the car stands adds no distance.
    furthest: f64,
}

impl Run {
    /// Notes that the car is at `odo` at `ms`, and spoils the edge after a long standstill.
    fn moved_to(&mut self, ms: f64, odo: f64) {
        if odo - self.still_odo > CREEP_METRES {
            self.still_since_ms = ms;
            self.still_odo = odo;
        } else if ms - self.still_since_ms > STANDSTILL_SECONDS * 1000.0 {
            self.entered = None;
        }
    }
}

/// Where the measurement stands: the last fix, and the edge it was on.
#[derive(Clone, Copy, Debug)]
struct Anchor {
    fix: NavLocation,
    run: Run,
}

/// A stretch of one step on one edge, kept for [`QUEUE_METRES`] to find queues in.
#[derive(Clone, Copy, Debug)]
struct Slice {
    run: u64,
    start_odo: f64,
    end_odo: f64,
    seconds: f64,
    slow: bool,
}

/// A drive along a whole edge that counts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CountedDrive {
    /// Where the edge's start node is.
    pub(crate) place: Place,
    pub(crate) class: RoadClass,
    pub(crate) default_kph: NonZeroU8,
    pub(crate) hour_of_week: HourOfWeek,
    pub(crate) metres: f64,
    pub(crate) moving_seconds: f64,
}

/// An approach to a control that counts.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct CountedApproach {
    /// Where the control is.
    pub(crate) place: Place,
    pub(crate) control: Control,
    pub(crate) movement: Movement,
    pub(crate) hour_of_week: HourOfWeek,
    pub(crate) queued_seconds: f64,
}

/// A completed edge that counts, waiting until the car is [`TRIM_METRES`] past it.
#[derive(Clone, Copy, Debug)]
struct Pending {
    run: u64,
    edge: GraphId,
    drive: CountedDrive,
    /// Seconds queued on the edge for the control at its end or a later one, and the metres
    /// crept meanwhile: neither is moving.
    queued_seconds: f64,
    queued_metres: f64,
    exit_ms: f64,
    end_odo: f64,
    /// The approach to the control at the edge's end, if it counts with the edge; its queue
    /// is final.
    approach: Option<CountedApproach>,
}

/// What a session's measurement counted.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Counted {
    pub(crate) drives: Vec<CountedDrive>,
    pub(crate) approaches: Vec<CountedApproach>,
}

/// One part of a step: the stretch of one edge it covers.
#[derive(Clone, Copy, Debug)]
struct Portion {
    edge: GraphId,
    facts: EdgeFacts,
    metres: f64,
}

/// The measurement of one session. See the [module documentation](self).
#[derive(Debug)]
pub(crate) struct Measurement {
    odo: f64,
    /// The last fix the odometer reached, as it came, for the distance across a break.
    odo_at: Option<(f64, f64)>,
    /// The newest fix seen.
    last_seen: Option<NavLocation>,
    anchor: Option<Anchor>,
    /// Edges starting before this odometer reading don't count: [`TRIM_METRES`] after the
    /// start.
    counting_from: f64,
    /// The trip's stops, as (longitude, latitude): no edge within [`TRIM_METRES`] of one
    /// counts.
    stops: Vec<(f64, f64)>,
    /// The odometer at the last break, since which driving was unbroken.
    continuous_from: f64,
    pending: VecDeque<Pending>,
    slices: VecDeque<Slice>,
    next_run: u64,
    counted: Counted,
    /// Edges left by this time have settled: the time of the first fix of the latest window
    /// (a later window never reaches back before it, so an edge left by then won't be matched
    /// again), or [`SETTLE_SECONDS`] before its newest fix, if that is later.
    settled_ms: f64,
    /// When the session started: earlier fixes (free drive's, in the window) aren't
    /// measured.
    started_ms: i64,
}

impl Default for Measurement {
    fn default() -> Self {
        Self {
            odo: 0.0,
            odo_at: None,
            last_seen: None,
            anchor: None,
            counting_from: TRIM_METRES,
            stops: Vec::new(),
            continuous_from: 0.0,
            pending: VecDeque::new(),
            slices: VecDeque::new(),
            next_run: 0,
            counted: Counted::default(),
            settled_ms: f64::NEG_INFINITY,
            started_ms: i64::MIN,
        }
    }
}

/// Whether two fixes are the same one.
fn same_fix(a: &NavLocation, b: &NavLocation) -> bool {
    a.timestamp_ms == b.timestamp_ms && a.lat == b.lat && a.lng == b.lng
}

/// Whether a fix's match is near enough to believe (see "Confidence").
fn plausible(fix: &NavLocation, on: &OnEdge) -> bool {
    meters_between(fix.lat, fix.lng, on.lat, on.lng) <= match_limit(fix.horizontal_accuracy)
}

/// A fix's time in milliseconds, as a float to interpolate with: exact for any fix time
/// (an `f64` holds every whole number of milliseconds for 285,000 years).
fn ms(fix: &NavLocation) -> f64 {
    fix.timestamp_ms as f64
}

impl Measurement {
    /// The measurement of a session that started at `started_ms` (milliseconds since the
    /// epoch), of a trip to `stops` (longitude, latitude): fixes before then aren't measured,
    /// nor driven for the trims, though they may be in the window navigation matches with.
    pub(crate) fn new(started_ms: i64, stops: Vec<(f64, f64)>) -> Self {
        Self {
            started_ms,
            stops,
            ..Self::default()
        }
    }

    /// The fix before a gap, to match with `fixes` (oldest first) when the window doesn't
    /// reach back to it: the anchor, if `fixes` don't include it and start at most
    /// [`MAX_GAP_SECONDS`] after it.
    pub(crate) fn bridge_from(&self, fixes: &[NavLocation]) -> Option<NavLocation> {
        let anchor = self.anchor.as_ref()?;
        let first = fixes.first()?;
        if fixes.iter().any(|f| same_fix(f, &anchor.fix)) {
            return None;
        }
        let gap = first.timestamp_ms.checked_sub(anchor.fix.timestamp_ms)?;
        let gap_seconds = gap as f64 / 1000.0;
        (gap > 0 && gap_seconds <= MAX_GAP_SECONDS).then_some(anchor.fix)
    }

    /// Measures the fixes of `fixes` (oldest first) not seen before, from `answer`, the
    /// `trace_attributes` answer that matched them all together (none if the match failed),
    /// where local time is `utc_offset_seconds` ahead of UTC.
    ///
    /// # Performance
    ///
    /// Reads the facts of the edges each new step covers, and the control at each node it
    /// crosses: a few tile lookups a fix.
    pub(crate) fn observe<G: Graph>(
        &mut self,
        graph: &G,
        fixes: &[NavLocation],
        answer: Option<&Answer>,
        utc_offset_seconds: i32,
    ) {
        let Some(newest) = fixes.last() else {
            return;
        };
        // The fixes after the last seen are new; if the window no longer holds it, those
        // later than it. If none is later, fix times went back: only the newest is new, and
        // nothing before it can time anything after.
        let first_new = match &self.last_seen {
            None => 0,
            Some(seen) => match fixes.iter().rposition(|f| same_fix(f, seen)) {
                Some(i) => i + 1,
                None => match fixes
                    .iter()
                    .position(|f| f.timestamp_ms > seen.timestamp_ms)
                {
                    Some(i) => i,
                    None => {
                        self.break_off();
                        fixes.len() - 1
                    }
                },
            },
        };
        // Fixes from before the session started (free drive's) aren't the session's.
        let first_new = first_new.max(
            fixes
                .iter()
                .position(|f| f.timestamp_ms >= self.started_ms)
                .unwrap_or(fixes.len()),
        );
        if first_new >= fixes.len() {
            return;
        }
        self.settled_ms = self
            .settled_ms
            .max(ms(&fixes[0]))
            .max(ms(newest) - SETTLE_SECONDS * 1000.0);
        let answer = answer.filter(|a| a.points.len() == fixes.len());
        if let Some(answer) = answer {
            self.agree_with(answer, ms(&fixes[0]));
        }

        // The anchor is the last fix measured; find it in the window, and check the answer
        // still puts it on the edge it was on.
        let mut prev = None;
        if let Some(anchor) = self.anchor {
            match fixes[..first_new]
                .iter()
                .rposition(|f| same_fix(f, &anchor.fix))
            {
                Some(i) => {
                    let edge = answer.and_then(|a| a.points[i].on.map(|on| a.edges[on.edge_index]));
                    match edge {
                        Some(edge) if edge == anchor.run.edge => prev = Some(i),
                        _ => {
                            // The matcher changed its mind: start again from where it now puts
                            // the fix, if it's confident there.
                            self.break_off();
                            if let Some(answer) = answer
                                && self.try_anchor(graph, &fixes[i], answer, i)
                            {
                                prev = Some(i);
                            }
                        }
                    }
                }
                None => self.break_off(),
            }
        }

        let mut last_ms = self.last_seen.map(|f| f.timestamp_ms);
        for k in first_new..fixes.len() {
            let fix = &fixes[k];
            // A fix at the same time as the one before says nothing new.
            if last_ms == Some(fix.timestamp_ms) {
                continue;
            }
            last_ms = Some(fix.timestamp_ms);
            let stepped = match (prev, answer) {
                (Some(i), Some(answer)) => {
                    self.step(graph, fixes, answer, i, k, utc_offset_seconds)
                }
                _ => false,
            };
            if !stepped {
                if let Some(from) = self.odo_at {
                    self.odo += meters_between(from.0, from.1, fix.lat, fix.lng);
                }
                self.break_off();
                if let Some(answer) = answer {
                    self.try_anchor(graph, fix, answer, k);
                }
            }
            self.odo_at = Some((fix.lat, fix.lng));
            prev = self.anchor.is_some().then_some(k);
        }
        self.last_seen = Some(*newest);
        self.release();
    }

    /// What the session counted. The edges within [`TRIM_METRES`] of its end, and the edge
    /// the car was on, are left out.
    pub(crate) fn finish(self) -> Counted {
        self.counted
    }

    /// The distance driven so far, as the trims measure it.
    #[cfg(test)]
    pub(crate) fn odometer(&self) -> f64 {
        self.odo
    }

    /// What was counted so far.
    #[cfg(test)]
    pub(crate) fn counted(&self) -> &Counted {
        &self.counted
    }

    /// Drops pending edges that the answer's window covers but its path doesn't hold.
    fn agree_with(&mut self, answer: &Answer, window_start_ms: f64) {
        self.pending
            .retain(|p| p.exit_ms <= window_start_ms || answer.edges.contains(&p.edge));
    }

    /// Anchors the measurement at fix `k` of the answer, partway along its edge, if it's
    /// confident there and the edge can be read. Whether it did.
    fn try_anchor<G: Graph>(
        &mut self,
        graph: &G,
        fix: &NavLocation,
        answer: &Answer,
        k: usize,
    ) -> bool {
        let Some(on) = answer.points[k].on.filter(|on| plausible(fix, on)) else {
            return false;
        };
        let edge = answer.edges[on.edge_index];
        let Some(facts) = graph.edge(edge) else {
            return false;
        };
        let mut run = self.new_run(edge, facts, None, ms(fix));
        run.furthest = on.along;
        self.anchor = Some(Anchor { fix: *fix, run });
        true
    }

    fn new_run(&mut self, edge: GraphId, facts: EdgeFacts, entered: Option<Entry>, ms: f64) -> Run {
        let id = self.next_run;
        self.next_run += 1;
        Run {
            id,
            edge,
            facts,
            entered,
            start_odo: self.odo,
            still_since_ms: ms,
            still_odo: self.odo,
            furthest: 0.0,
        }
    }

    /// A break: nothing before it times anything after.
    fn break_off(&mut self) {
        self.anchor = None;
        self.slices.clear();
        self.continuous_from = self.odo;
    }

    /// The parts of the step from fix `i` to fix `k` of `answer`, or none if the step breaks
    /// (see "Transitions" and "Gaps").
    fn plan<G: Graph>(
        &self,
        graph: &G,
        fixes: &[NavLocation],
        answer: &Answer,
        i: usize,
        k: usize,
    ) -> Option<Vec<Portion>> {
        let anchor = self.anchor.as_ref()?;
        let (from, to) = (&answer.points[i], &answer.points[k]);
        if from.ends_discontinuity || to.begins_discontinuity {
            return None;
        }
        let p = from.on.filter(|on| plausible(&fixes[i], on))?;
        // Progress on the anchor's edge counts from the furthest the car has been on it.
        let from_along = p.along.max(anchor.run.furthest);
        let q = to.on.filter(|on| plausible(&fixes[k], on))?;
        let dt = (ms(&fixes[k]) - ms(&fixes[i])) / 1000.0;
        if dt <= 0.0 || q.edge_index < p.edge_index {
            return None;
        }
        let mut portions = Vec::with_capacity(q.edge_index - p.edge_index + 1);
        for index in p.edge_index..=q.edge_index {
            let edge = answer.edges[index];
            let facts = if index == p.edge_index {
                anchor.run.facts
            } else {
                graph.edge(edge)?
            };
            let along = |a: f64| a * facts.metres;
            let metres = if p.edge_index == q.edge_index {
                along(q.along - from_along).max(0.0)
            } else if index == p.edge_index {
                along(1.0 - from_along)
            } else if index == q.edge_index {
                along(q.along)
            } else {
                facts.metres
            };
            portions.push(Portion {
                edge,
                facts,
                metres,
            });
        }
        if dt > GAP_SECONDS {
            let straight = meters_between(p.lat, p.lng, q.lat, q.lng);
            let path: f64 = portions.iter().map(|p| p.metres).sum();
            if dt > MAX_GAP_SECONDS || path > GAP_DETOUR_RATIO * straight + GAP_DETOUR_SLACK_METRES
            {
                return None;
            }
        }
        Some(portions)
    }

    /// Measures the step from fix `i` to fix `k`, both of the answer, the anchor at `i`.
    /// Whether it could; if not, nothing changed.
    fn step<G: Graph>(
        &mut self,
        graph: &G,
        fixes: &[NavLocation],
        answer: &Answer,
        i: usize,
        k: usize,
        utc_offset_seconds: i32,
    ) -> bool {
        let Some(portions) = self.plan(graph, fixes, answer, i, k) else {
            return false;
        };
        let (start_ms, end_ms) = (ms(&fixes[i]), ms(&fixes[k]));
        // Each part's share of the step's time (see "Timing").
        let by_default_time = portions.iter().all(|p| p.facts.default_kph > 0);
        let weight = |p: &Portion| {
            if by_default_time {
                p.metres / f64::from(p.facts.default_kph)
            } else {
                p.metres
            }
        };
        let total: f64 = portions.iter().map(weight).sum();
        let mut so_far = 0.0;
        let mut at_ms = start_ms;
        for (n, portion) in portions.iter().enumerate() {
            let last = n + 1 == portions.len();
            so_far += weight(portion);
            let until_ms = if last {
                end_ms
            } else if total > 0.0 {
                start_ms + (end_ms - start_ms) * (so_far / total)
            } else {
                start_ms
            };
            let Some(anchor) = self.anchor.as_mut() else {
                return true;
            };
            let run = anchor.run.id;
            self.slice(run, portion.metres, (until_ms - at_ms) / 1000.0);
            self.odo += portion.metres;
            let odo = self.odo;
            if let Some(anchor) = self.anchor.as_mut() {
                anchor.run.moved_to(until_ms, odo);
            }
            if !last {
                let next = portions[n + 1];
                self.complete(graph, next.edge, until_ms, utc_offset_seconds);
                let entered = Entry {
                    ms: until_ms,
                    utc_offset_seconds,
                };
                let run = self.new_run(next.edge, next.facts, Some(entered), until_ms);
                if let Some(anchor) = self.anchor.as_mut() {
                    anchor.run = run;
                }
            }
            at_ms = until_ms;
        }
        if let Some(anchor) = self.anchor.as_mut() {
            anchor.fix = fixes[k];
            if let Some(q) = answer.points[k].on {
                anchor.run.furthest = anchor.run.furthest.max(q.along);
            }
        }
        true
    }

    /// Keeps a stretch of `metres` driven in `seconds` on the edge of run `run`, for queues.
    fn slice(&mut self, run: u64, metres: f64, seconds: f64) {
        if seconds <= 0.0 {
            return;
        }
        let slow = metres / seconds < QUEUE_SPEED;
        let (start_odo, end_odo) = (self.odo, self.odo + metres);
        match self.slices.back_mut() {
            Some(last) if last.run == run && last.slow == slow => {
                last.end_odo = end_odo;
                last.seconds += seconds;
            }
            _ => self.slices.push_back(Slice {
                run,
                start_odo,
                end_odo,
                seconds,
                slow,
            }),
        }
        // Slices wholly more than `QUEUE_METRES` back can't be in a queue any more.
        while self
            .slices
            .front()
            .is_some_and(|s| s.end_odo < end_odo - QUEUE_METRES)
        {
            self.slices.pop_front();
        }
    }

    /// Completes the anchor's edge at the node into `next`, at `exit_ms` (where local time is
    /// `utc_offset_seconds` ahead of UTC): queues its approach, and keeps its drive as pending
    /// if it counts.
    fn complete<G: Graph>(
        &mut self,
        graph: &G,
        next: GraphId,
        exit_ms: f64,
        utc_offset_seconds: i32,
    ) {
        let Some(run) = self.anchor.map(|a| a.run) else {
            return;
        };
        let control = graph.control(run.edge, next);
        let mut queued = 0.0;
        let (mut own_seconds, mut own_metres) = (0.0, 0.0);
        if control.is_some() {
            let from = self.odo - QUEUE_METRES;
            for slice in self.slices.iter().filter(|s| s.slow) {
                // The part of the slice within `QUEUE_METRES` of the node: all of a slice
                // standing still there, and a share of one moving by its distance.
                let length = slice.end_odo - slice.start_odo;
                let part = if length > 0.0 {
                    ((slice.end_odo.min(self.odo) - slice.start_odo.max(from)) / length)
                        .clamp(0.0, 1.0)
                } else if slice.start_odo >= from {
                    1.0
                } else {
                    0.0
                };
                let (seconds, metres) = (slice.seconds * part, length * part);
                queued += seconds;
                if slice.run == run.id {
                    own_seconds += seconds;
                    own_metres += metres;
                } else if let Some(p) = self.pending.iter_mut().rev().find(|p| p.run == slice.run) {
                    p.queued_seconds += seconds;
                    p.queued_metres += metres;
                }
            }
            // Each second is queued for one control at most.
            self.slices.clear();
        }
        let Some(entered) = run.entered else {
            return;
        };
        let (Some(class), Some(default_kph)) =
            (run.facts.class, NonZeroU8::new(run.facts.default_kph))
        else {
            return;
        };
        if run.start_odo < self.counting_from {
            return;
        }
        // Near a stop, or not known not to be.
        if self.stops.iter().any(|&(lng, lat)| {
            graph
                .distance(run.edge, lng, lat)
                .is_none_or(|metres| metres < TRIM_METRES)
        }) {
            return;
        }
        let Some(place) = graph.place(run.edge) else {
            return;
        };
        // The approach counts with its edge, if the queue before it was seen whole and it
        // isn't a U-turn.
        let unbroken = self.continuous_from <= self.odo - QUEUE_METRES;
        let approach = control.filter(|_| unbroken).and_then(|at| {
            Some(CountedApproach {
                place: at.place,
                control: at.control,
                movement: at.movement?,
                hour_of_week: hour_of_week(exit_ms, utc_offset_seconds),
                queued_seconds: queued,
            })
        });
        self.pending.push_back(Pending {
            run: run.id,
            edge: run.edge,
            drive: CountedDrive {
                place,
                class,
                default_kph,
                hour_of_week: hour_of_week(entered.ms, entered.utc_offset_seconds),
                metres: run.facts.metres,
                moving_seconds: (exit_ms - entered.ms) / 1000.0,
            },
            queued_seconds: own_seconds,
            queued_metres: own_metres,
            exit_ms,
            end_odo: self.odo,
            approach,
        });
    }

    /// Counts the pending edges the car is [`TRIM_METRES`] past, and whose match has settled:
    /// left [`SETTLE_SECONDS`] ago, or no later than the latest window's first fix.
    fn release(&mut self) {
        while let Some(p) = self.pending.front()
            && p.end_odo + TRIM_METRES <= self.odo
            && p.exit_ms <= self.settled_ms
        {
            let Some(p) = self.pending.pop_front() else {
                break;
            };
            // What was queued, and crept meanwhile, isn't moving: an edge the car only queued
            // along has no drive, only its approach.
            let metres = p.drive.metres - p.queued_metres;
            let moving_seconds = p.drive.moving_seconds - p.queued_seconds;
            if metres >= MIN_MOVING_METRES && moving_seconds > 0.0 {
                self.counted.drives.push(CountedDrive {
                    metres,
                    moving_seconds,
                    ..p.drive
                });
            }
            self.counted.approaches.extend(p.approach);
        }
    }
}

#[cfg(test)]
mod tests {
    //! Synthetic drives along a made-up graph: a straight road of 100 m edges at 36 km/h
    //! (10 m/s) along the equator, edge `k` from `100 k` m to `100 (k + 1)` m, and, where a
    //! test asks, a parallel road. Each fix is matched as navigation matches it, with a window
    //! of the fixes before it (300 s at most, starting over after a gap of over 10 s), and the
    //! answer is made from where each fix truly was.

    use super::*;
    use crate::trace::answer::AnswerPoint;
    use crate::trace::graph::ControlAt;
    use std::collections::HashMap;
    use valinor_trace_report::{DistrictIndex, TileId, Weekday};

    const EDGE_METRES: f64 = 100.0;
    const METRES_PER_DEGREE: f64 = 111_195.08;
    /// Monday 2026-11-30 17:00 UTC.
    const MONDAY_5PM: i64 = 1_796_058_000_000;

    fn place() -> Place {
        Place {
            tile: TileId::try_new(518_400).unwrap(),
            district: DistrictIndex::try_new(0).unwrap(),
        }
    }

    fn edge_id(road: u64, k: usize) -> GraphId {
        GraphId::try_from_components(2, 1000 + road, k as u64).unwrap()
    }

    fn residential() -> EdgeFacts {
        EdgeFacts {
            metres: EDGE_METRES,
            default_kph: 36,
            class: Some(RoadClass::Residential),
        }
    }

    /// The made-up graph: roads of 40 edges each, and the controls at the ends of some.
    struct Line {
        facts: HashMap<GraphId, EdgeFacts>,
        controls: HashMap<GraphId, ControlAt>,
        /// Whether edges' shapes can't be read, as if their tiles weren't there.
        shapeless: bool,
    }

    impl Line {
        fn new(roads: u64) -> Self {
            let facts = (0..roads)
                .flat_map(|road| (0..40).map(move |k| (edge_id(road, k), residential())))
                .collect();
            Self {
                facts,
                controls: HashMap::new(),
                shapeless: false,
            }
        }

        /// A control at the end of edge `k` of the main road.
        fn control(mut self, k: usize, control: Control, movement: Option<Movement>) -> Self {
            self.controls.insert(
                edge_id(0, k),
                ControlAt {
                    control,
                    movement,
                    place: place(),
                },
            );
            self
        }
    }

    impl Graph for Line {
        fn edge(&self, id: GraphId) -> Option<EdgeFacts> {
            self.facts.get(&id).copied()
        }

        fn place(&self, id: GraphId) -> Option<Place> {
            self.facts.contains_key(&id).then(place)
        }

        fn distance(&self, id: GraphId, lng: f64, lat: f64) -> Option<f64> {
            // Road 0 runs east along the equator from 0°, the others 15 m north of it.
            if self.shapeless || !self.facts.contains_key(&id) {
                return None;
            }
            let road = id.tile_id() - 1000;
            let start = id.feature_index() as f64 * EDGE_METRES;
            let (x, y) = (lng * METRES_PER_DEGREE, lat * METRES_PER_DEGREE);
            let dx = x - x.clamp(start, start + EDGE_METRES);
            let dy = y - if road == 0 { 0.0 } else { 15.0 };
            Some(dx.hypot(dy))
        }

        fn control(&self, from: GraphId, _to: GraphId) -> Option<ControlAt> {
            self.controls.get(&from).copied()
        }
    }

    /// Where a fix truly was: on edge `k` of `road`, `along` of the way.
    #[derive(Clone, Copy, Debug)]
    struct Truth {
        road: u64,
        k: usize,
        along: f64,
    }

    fn at(metres: f64) -> Truth {
        let k = (metres / EDGE_METRES).floor() as usize;
        Truth {
            road: 0,
            k,
            along: (metres - k as f64 * EDGE_METRES) / EDGE_METRES,
        }
    }

    struct Drive {
        line: Line,
        m: Measurement,
        /// Every fix sent, and where it truly matched (none: unmatched).
        sent: Vec<(NavLocation, Option<Truth>)>,
        /// Navigation's window.
        window: Vec<NavLocation>,
        /// The times of fixes matched 100 m from where they were.
        far: std::collections::HashSet<i64>,
        now_ms: i64,
        utc_offset_seconds: i32,
    }

    impl Drive {
        fn new(line: Line) -> Self {
            Self {
                line,
                m: Measurement::new(0, Vec::new()),
                sent: Vec::new(),
                window: Vec::new(),
                far: std::collections::HashSet::new(),
                now_ms: MONDAY_5PM,
                utc_offset_seconds: 0,
            }
        }

        fn truth(&self, fix: &NavLocation) -> Option<Truth> {
            self.sent
                .iter()
                .rev()
                .find(|(f, _)| same_fix(f, fix))
                .and_then(|(_, t)| *t)
        }

        /// The answer for `fixes`, from where each truly was.
        fn answer(&self, fixes: &[NavLocation]) -> Answer {
            let truths: Vec<Option<Truth>> = fixes.iter().map(|f| self.truth(f)).collect();
            let mut edges: Vec<GraphId> = Vec::new();
            let mut points = Vec::new();
            for (n, (truth, fix)) in truths.iter().zip(fixes).enumerate() {
                let far = if self.far.contains(&fix.timestamp_ms) {
                    100.0 / METRES_PER_DEGREE
                } else {
                    0.0
                };
                let on = truth.map(|t| {
                    // The path: from the previous matched point's edge on, along the road.
                    let id = edge_id(t.road, t.k);
                    let previous = truths[..n].iter().rev().flatten().next();
                    match previous {
                        Some(p) if p.road == t.road && edges.last().is_some() => {
                            for k in p.k + 1..=t.k {
                                edges.push(edge_id(t.road, k));
                            }
                        }
                        _ => edges.push(id),
                    }
                    let metres = t.k as f64 * EDGE_METRES + t.along * EDGE_METRES;
                    OnEdge {
                        lat: if t.road == 0 {
                            0.0
                        } else {
                            15.0 / METRES_PER_DEGREE
                        },
                        lng: metres / METRES_PER_DEGREE + far,
                        edge_index: edges.len() - 1,
                        along: t.along,
                    }
                });
                points.push(AnswerPoint {
                    on,
                    begins_discontinuity: false,
                    ends_discontinuity: false,
                });
            }
            Answer { points, edges }
        }

        /// Sends a fix `seconds` after the last, truly at `truth` (unmatched if none), and
        /// measures it as the API does.
        fn send(&mut self, seconds: f64, truth: Option<Truth>) {
            self.now_ms += (seconds * 1000.0).round() as i64;
            let metres = truth.map_or(0.0, |t| t.k as f64 * EDGE_METRES + t.along * EDGE_METRES);
            let fix = NavLocation {
                lat: truth.map_or(0.0, |t| {
                    if t.road == 0 {
                        0.0
                    } else {
                        15.0 / METRES_PER_DEGREE
                    }
                }),
                lng: metres / METRES_PER_DEGREE,
                horizontal_accuracy: 5.0,
                course: None,
                course_accuracy: None,
                speed: None,
                speed_accuracy: None,
                fix_id: None,
                timestamp_ms: self.now_ms,
            };
            self.sent.push((fix, truth));
            if self
                .window
                .last()
                .is_some_and(|last| self.now_ms - last.timestamp_ms > 10_000)
            {
                self.window.clear();
            }
            self.window.push(fix);
            self.window
                .retain(|f| self.now_ms - f.timestamp_ms <= 300_000);
            let fixes = match self.m.bridge_from(&self.window) {
                Some(before) => core::iter::once(before)
                    .chain(self.window.iter().copied())
                    .collect(),
                None => self.window.clone(),
            };
            let answer = self.answer(&fixes);
            self.m
                .observe(&self.line, &fixes, Some(&answer), self.utc_offset_seconds);
        }

        /// Drives from `from` to `to` metres along the main road at `speed` m/s, a fix a
        /// second.
        fn drive(&mut self, from: f64, to: f64, speed: f64) {
            let mut metres = from;
            if self.sent.is_empty() {
                self.send(0.0, Some(at(metres)));
            }
            while metres + speed <= to + 1e-9 {
                metres += speed;
                self.send(1.0, Some(at(metres)));
            }
            // The rest of the way, in its share of a second.
            if to - metres > 1e-9 {
                self.send((to - metres) / speed, Some(at(to)));
            }
        }

        /// Stands at `metres` for `seconds`, a fix a second.
        fn stand(&mut self, metres: f64, seconds: u32) {
            for _ in 0..seconds {
                self.send(1.0, Some(at(metres)));
            }
        }

        fn counted(&self) -> &Counted {
            &self.m.counted
        }

        /// The counted drives' edges, as indexes along the main road.
        fn finish(self) -> Counted {
            self.m.finish()
        }
    }

    fn hour(day: Weekday, h: u8) -> HourOfWeek {
        HourOfWeek::from_day_hour(day, h).unwrap()
    }

    /// Sums of what was counted: (drives, metres, seconds).
    fn sums(c: &Counted) -> (usize, f64, f64) {
        (
            c.drives.len(),
            c.drives.iter().map(|d| d.metres).sum(),
            c.drives.iter().map(|d| d.moving_seconds).sum(),
        )
    }

    #[test]
    fn whole_edges_count_beyond_the_trims() {
        let mut d = Drive::new(Line::new(1));
        // 1505 m at 10 m/s: the edges from 300 m to 1200 m count; the first, partly driven
        // edge is inside the start's trim anyway.
        d.drive(0.0, 1505.0, 10.0);
        let c = d.finish();
        let (n, metres, seconds) = sums(&c);
        assert_eq!(n, 9, "{c:?}");
        assert!((metres - 900.0).abs() < 1e-6);
        assert!((seconds - 90.0).abs() < 1e-6, "{seconds}");
        for drive in &c.drives {
            assert_eq!(drive.class, RoadClass::Residential);
            assert_eq!(drive.default_kph.get(), 36);
            assert_eq!(drive.hour_of_week, hour(Weekday::Monday, 17));
            assert_eq!(drive.place, place());
        }
        assert!(c.approaches.is_empty());
    }

    #[test]
    fn unanchored_to_partway_on_the_first_confident_fix() {
        let mut d = Drive::new(Line::new(1));
        // Unmatched at first: nothing to measure from.
        d.send(0.0, None);
        assert!(d.m.anchor.is_none());
        // A match farther from its fix than navigation's limit isn't confident either.
        d.far.insert(d.now_ms + 1000);
        d.send(1.0, Some(at(5.0)));
        assert!(d.m.anchor.is_none());
        // A confident one anchors, partway: its edge was entered unseen.
        d.send(1.0, Some(at(15.0)));
        let anchor = d.m.anchor.unwrap();
        assert_eq!(anchor.run.edge, edge_id(0, 0));
        assert_eq!(anchor.run.entered, None);
    }

    #[test]
    fn steps_along_an_edge_complete_nothing_and_onto_the_next_make_it_whole() {
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 90.0, 10.0);
        assert_eq!(d.m.anchor.unwrap().run.edge, edge_id(0, 0));
        assert!(d.m.pending.is_empty());
        // Onto the next edge, entered between the fixes at 90 m and 105 m, at 100 m.
        d.send(1.5, Some(at(105.0)));
        let run = d.m.anchor.unwrap().run;
        assert_eq!(run.edge, edge_id(0, 1));
        let entered = run.entered.unwrap();
        let fix_at_90 = MONDAY_5PM + 9000;
        assert!(
            (entered.ms - (fix_at_90 as f64 + 1000.0)).abs() < 1e-6,
            "{entered:?}"
        );
        // The partway edge it left doesn't count.
        assert!(d.m.pending.is_empty());
    }

    #[test]
    fn a_step_across_edges_completes_each_whole() {
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 350.0, 10.0);
        // 5 s across 250 m: edge 4 (400–500 m) is crossed whole within the step, and edge 3,
        // entered at 300 m, is left at 400 m.
        d.send(5.0, Some(at(600.0)));
        let pending: Vec<(GraphId, f64)> =
            d.m.pending
                .iter()
                .map(|p| (p.edge, p.drive.moving_seconds))
                .collect();
        // Edge 3: 50 m in 5 s, then 50 m at the step's 50 m/s; edges 4 and 5: 100 m at
        // 50 m/s; the fix at 600 m is at the start of edge 6.
        assert_eq!(pending.len(), 3, "{pending:?}");
        assert_eq!(pending[0].0, edge_id(0, 3));
        assert!((pending[0].1 - 6.0).abs() < 1e-6);
        assert_eq!(pending[1].0, edge_id(0, 4));
        assert!((pending[1].1 - 2.0).abs() < 1e-6);
        assert_eq!(pending[2].0, edge_id(0, 5));
        assert!((pending[2].1 - 2.0).abs() < 1e-6);
        assert_eq!(d.m.anchor.unwrap().run.edge, edge_id(0, 6));
    }

    #[test]
    fn a_long_standstill_spoils_the_edge_and_creeping_does_not() {
        // Over 5 minutes still: the edge is left out.
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 450.0, 10.0);
        d.stand(450.0, 301);
        assert_eq!(d.m.anchor.unwrap().run.entered, None);
        d.drive(450.0, 1205.0, 10.0);
        let c = d.finish();
        assert!(c.drives.iter().all(|x| x.moving_seconds < 20.0), "{c:?}");
        // Edges 3, and 5 to 8 (ending by 905 m); not 4.
        assert_eq!(c.drives.len(), 5);

        // Exactly 5 minutes, or creeping forward 6 m now and then: it counts, slowly.
        for creep in [false, true] {
            let mut d = Drive::new(Line::new(1));
            d.drive(0.0, 410.0, 10.0);
            let mut metres = 410.0;
            for s in 1..=(if creep { 600 } else { 300 }) {
                if creep && s % 120 == 0 {
                    metres += 6.0;
                }
                d.send(1.0, Some(at(metres)));
            }
            assert!(d.m.anchor.unwrap().run.entered.is_some(), "creep {creep}");
            d.drive(metres, 1205.0, 10.0);
            let c = d.finish();
            assert!(
                c.drives.iter().any(|x| x.moving_seconds > 300.0),
                "creep {creep}: {c:?}"
            );
        }
    }

    #[test]
    fn an_unconfident_fix_breaks_and_the_next_confident_one_anchors() {
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 450.0, 10.0);
        // One unmatched fix: the edge being driven (400–500 m) is lost.
        d.send(1.0, None);
        assert!(d.m.anchor.is_none());
        d.send(1.0, Some(at(470.0)));
        assert_eq!(d.m.anchor.unwrap().run.edge, edge_id(0, 4));
        assert_eq!(d.m.anchor.unwrap().run.entered, None);
    }

    #[test]
    fn a_break_drops_the_edge_being_driven_only() {
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 450.0, 10.0);
        d.send(1.0, None);
        d.send(1.0, Some(at(470.0)));
        d.drive(470.0, 1505.0, 10.0);
        let c = d.finish();
        // Edges 3 to 11 but 4, where the fix was lost.
        assert_eq!(c.drives.len(), 8, "{c:?}");
    }

    #[test]
    fn a_broken_path_breaks() {
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 450.0, 10.0);
        let mut answer_window = d.window.clone();
        d.now_ms += 1000;
        let fix = NavLocation {
            lng: 460.0 / METRES_PER_DEGREE,
            timestamp_ms: d.now_ms,
            ..answer_window[0]
        };
        d.sent.push((fix, Some(at(460.0))));
        answer_window.push(fix);
        let mut answer = d.answer(&answer_window);
        let n = answer.points.len();
        answer.points[n - 1].begins_discontinuity = true;
        d.m.observe(&d.line, &answer_window, Some(&answer), 0);
        assert_eq!(d.m.anchor.unwrap().run.entered, None);
    }

    #[test]
    fn the_matcher_changing_its_mind_about_the_last_fix_breaks() {
        let mut d = Drive::new(Line::new(2));
        d.drive(0.0, 450.0, 10.0);
        // The window now says the car was on the parallel road all along.
        for (_, truth) in d.sent.iter_mut().rev().take(10) {
            if let Some(t) = truth {
                t.road = 1;
            }
        }
        d.send(
            1.0,
            Some(Truth {
                road: 1,
                ..at(460.0)
            }),
        );
        let run = d.m.anchor.unwrap().run;
        assert_eq!(run.edge, edge_id(1, 4));
        assert_eq!(run.entered, None);
    }

    #[test]
    fn a_pending_edge_a_later_window_does_not_hold_is_dropped() {
        let mut d = Drive::new(Line::new(2));
        d.drive(0.0, 550.0, 10.0);
        let pending: Vec<GraphId> = d.m.pending.iter().map(|p| p.edge).collect();
        assert_eq!(pending, [edge_id(0, 3), edge_id(0, 4)]);
        // The next window's path has the fixes on edge 4 of the other road instead, as if the
        // car had come over from it: edge 4 of the main road is dropped; edge 3, left before
        // the window starts, stays.
        d.sent.push((
            NavLocation {
                lng: 560.0 / METRES_PER_DEGREE,
                timestamp_ms: d.now_ms + 1000,
                ..d.window[0]
            },
            Some(at(560.0)),
        ));
        d.now_ms += 1000;
        let mut window = d.window.clone();
        window.push(d.sent.last().unwrap().0);
        let mut answer = d.answer(&window);
        for edge in &mut answer.edges {
            if *edge == edge_id(0, 4) {
                *edge = edge_id(1, 4);
            }
        }
        d.m.observe(&d.line, &window, Some(&answer), 0);
        let pending: Vec<GraphId> = d.m.pending.iter().map(|p| p.edge).collect();
        assert_eq!(pending, [edge_id(0, 3)]);
    }

    #[test]
    fn fix_times_that_go_back_break() {
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 450.0, 10.0);
        d.send(-60.0, Some(at(460.0)));
        assert_eq!(d.m.anchor.unwrap().run.entered, None);
        // A fix at the same time as the last is nothing new.
        let before = d.m.odo;
        d.send(0.0, Some(at(470.0)));
        assert_eq!(d.m.odo, before);
    }

    #[test]
    fn a_short_gap_on_one_road_counts_timed_from_either_side() {
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 350.0, 10.0);
        // 60 s without fixes (a tunnel), then 300 m on: the window starts over, the gap is
        // bridged, and its edges count, slowly.
        d.send(60.0, Some(at(650.0)));
        d.drive(650.0, 1505.0, 10.0);
        let c = d.finish();
        let slow: Vec<f64> = c
            .drives
            .iter()
            .map(|x| x.moving_seconds)
            .filter(|s| *s > 11.0)
            .collect();
        // The gap's 60 s over 300 m: 20 s an edge. Edges 4 and 5 are inside it, and 3 and 6
        // half (5 s for the other half of each).
        assert_eq!(slow.len(), 4, "{c:?}");
        for (seconds, expected) in slow.iter().zip([15.0, 20.0, 20.0, 15.0]) {
            assert!((seconds - expected).abs() < 1e-6, "{slow:?}");
        }
        assert_eq!(c.drives.len(), 9);
    }

    #[test]
    fn a_gaps_time_is_divided_by_default_time() {
        let mut line = Line::new(1);
        line.facts.insert(
            edge_id(0, 4),
            EdgeFacts {
                default_kph: 72,
                ..residential()
            },
        );
        let mut d = Drive::new(line);
        d.drive(0.0, 350.0, 10.0);
        // 30 s over 300 m: edge 4 takes 100 m at twice the others' default speed, so half
        // the time of edge 5's 100 m.
        d.send(30.0, Some(at(650.0)));
        let pending: Vec<f64> = d.m.pending.iter().map(|p| p.drive.moving_seconds).collect();
        assert_eq!(pending.len(), 3);
        for (seconds, expected) in pending.iter().zip([5.0 + 6.0, 6.0, 12.0]) {
            assert!((seconds - expected).abs() < 1e-6, "{pending:?}");
        }
    }

    #[test]
    fn a_gap_over_five_minutes_or_with_a_detour_breaks() {
        // Over 5 minutes: nothing across it counts.
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 350.0, 10.0);
        d.send(301.0, Some(at(650.0)));
        assert_eq!(d.m.anchor.unwrap().run.entered, None);

        // A path much longer than the straight line: in doubt.
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 350.0, 10.0);
        let before = d.m.anchor.unwrap().fix;
        d.now_ms += 20_000;
        let fix = NavLocation {
            lng: 650.0 / METRES_PER_DEGREE,
            timestamp_ms: d.now_ms,
            ..before
        };
        d.sent.push((fix, Some(at(650.0))));
        let fixes = [before, fix];
        let mut answer = d.answer(&fixes);
        // Its matched points as near each other as 100 m: the path is 300 m.
        answer.points[1].on.as_mut().unwrap().lng = before.lng + 100.0 / METRES_PER_DEGREE;
        let mut fixes = fixes;
        fixes[1].lng = answer.points[1].on.unwrap().lng;
        d.m.observe(&d.line, &fixes, Some(&answer), 0);
        assert_eq!(d.m.anchor.unwrap().run.entered, None);
    }

    #[test]
    fn a_stop_leaves_out_the_edges_near_it() {
        // A stop at 1005 m along the road, which navigation never says was passed.
        let mut d = Drive::new(Line::new(1));
        d.m = Measurement::new(0, vec![(1005.0 / METRES_PER_DEGREE, 0.0)]);
        d.drive(0.0, 2205.0, 10.0);
        let c = d.finish();
        // Edges 3 to 6 (ending by 700 m, 305 m before it) and 14 to 18 (from 1400 m, 395 m
        // after it, to the end trim at 1905 m); edges 7 to 13 come within 300 m of it.
        assert_eq!(c.drives.len(), 4 + 5, "{c:?}");
        // A stop 15 m off the road, on the next street, leaves out as much.
        let mut d = Drive::new(Line::new(2));
        d.m = Measurement::new(
            0,
            vec![(1005.0 / METRES_PER_DEGREE, 15.0 / METRES_PER_DEGREE)],
        );
        d.drive(0.0, 2205.0, 10.0);
        assert_eq!(d.finish().drives.len(), 4 + 5);
        // Without the stop, all of edges 3 to 18 count.
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 2205.0, 10.0);
        assert_eq!(d.finish().drives.len(), 16);
    }

    #[test]
    fn an_edge_whose_distance_to_a_stop_cant_be_read_doesnt_count() {
        let mut line = Line::new(1);
        line.shapeless = true;
        let mut d = Drive::new(line);
        // A stop far away, but no edge's distance to it can be read.
        d.m = Measurement::new(0, vec![(1.0, 1.0)]);
        d.drive(0.0, 2205.0, 10.0);
        assert_eq!(d.finish().drives.len(), 0);
    }

    #[test]
    fn finishing_drops_the_last_trim_and_the_edge_being_driven() {
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 950.0, 10.0);
        assert!(!d.m.pending.is_empty());
        let c = d.finish();
        // Edges 3 to 5, ending by 650 m.
        assert_eq!(c.drives.len(), 3);
    }

    #[test]
    fn a_session_within_the_trims_counts_nothing() {
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 599.0, 10.0);
        assert_eq!(d.finish(), Counted::default());
        // One edge longer than the whole session: never whole.
        let mut line = Line::new(1);
        line.facts.insert(
            edge_id(0, 0),
            EdgeFacts {
                metres: 5000.0,
                ..residential()
            },
        );
        let mut d = Drive::new(line);
        d.send(
            0.0,
            Some(Truth {
                road: 0,
                k: 0,
                along: 0.0,
            }),
        );
        for s in 1..=300 {
            d.send(
                1.0,
                Some(Truth {
                    road: 0,
                    k: 0,
                    along: f64::from(s) * 10.0 / 5000.0,
                }),
            );
        }
        assert_eq!(d.finish(), Counted::default());
    }

    #[test]
    fn queues_before_a_signal_are_reported_and_left_out_of_moving_time() {
        let line = Line::new(1).control(5, Control::Signal, Some(Movement::Left));
        let mut d = Drive::new(line);
        // Up to 560 m, wait 40 s 40 m before the signal at 600 m, then on.
        d.drive(0.0, 560.0, 10.0);
        d.stand(560.0, 40);
        d.drive(560.0, 1505.0, 10.0);
        let c = d.finish();
        let approach = c.approaches.single();
        assert_eq!(approach.control, Control::Signal);
        assert_eq!(approach.movement, Movement::Left);
        assert_eq!(approach.hour_of_week, hour(Weekday::Monday, 17));
        assert_eq!(approach.place, place());
        assert!(
            (approach.queued_seconds - 40.0).abs() < 1e-6,
            "{approach:?}"
        );
        // Edge 5 (500–600 m) took 50 s, 40 of them queued: every edge moved at 10 m/s.
        assert_eq!(c.drives.len(), 9);
        for drive in &c.drives {
            assert!((drive.metres - 100.0).abs() < 1e-6, "{c:?}");
            assert!((drive.moving_seconds - 10.0).abs() < 1e-6, "{c:?}");
        }
    }

    #[test]
    fn a_queue_reaching_back_over_edges_is_left_out_of_each() {
        let line = Line::new(1).control(6, Control::StopSign, Some(Movement::Straight));
        let mut d = Drive::new(line);
        // Crawling at 1 m/s from 560 m to the stop sign at 700 m: the queue's 150 m reach
        // back to 550 m, over edges 5 and 6.
        d.drive(0.0, 560.0, 10.0);
        d.drive(560.0, 700.0, 1.0);
        d.drive(700.0, 1505.0, 10.0);
        let c = d.finish();
        let approach = c.approaches.single();
        assert!(
            (approach.queued_seconds - 140.0).abs() < 1e-6,
            "{approach:?}"
        );
        assert_eq!(approach.control, Control::StopSign);
        // What's left of edge 5 is the 60 m driven at 10 m/s; edge 6 was only crept along,
        // so it has no drive.
        let drives: Vec<(f64, f64)> = c
            .drives
            .iter()
            .map(|x| (x.metres, x.moving_seconds))
            .collect();
        assert_eq!(drives.len(), 8, "{drives:?}");
        assert!((drives[2].0 - 60.0).abs() < 1e-6, "{drives:?}");
        assert!(
            drives.iter().all(|(m, s)| (m / s - 10.0).abs() < 1e-6),
            "{drives:?}"
        );
    }

    #[test]
    fn u_turns_and_broken_approaches_are_not_reported() {
        // A U-turn's queue is left out of moving time, but no row says so.
        let line = Line::new(1).control(5, Control::Signal, None);
        let mut d = Drive::new(line);
        d.drive(0.0, 560.0, 10.0);
        d.stand(560.0, 40);
        d.drive(560.0, 1505.0, 10.0);
        let c = d.finish();
        assert!(c.approaches.is_empty());
        assert!(c.drives.iter().all(|x| x.moving_seconds < 11.5));

        // A break within 150 m of the control: its queue can't be told.
        let line = Line::new(1).control(5, Control::Signal, Some(Movement::Right));
        let mut d = Drive::new(line);
        d.drive(0.0, 480.0, 10.0);
        d.send(1.0, None);
        d.send(1.0, Some(at(490.0)));
        d.drive(490.0, 1505.0, 10.0);
        assert!(d.finish().approaches.is_empty());

        // An approach within the start's trim.
        let line = Line::new(1).control(1, Control::Signal, Some(Movement::Right));
        let mut d = Drive::new(line);
        d.drive(0.0, 1505.0, 10.0);
        assert!(d.finish().approaches.is_empty());
    }

    #[test]
    fn an_edge_is_in_the_hour_it_was_entered() {
        let mut d = Drive::new(Line::new(1));
        // Monday 16:59:20 UTC, in Seattle (UTC−8): 08:59:20, driven past 09:00.
        d.now_ms = MONDAY_5PM - 40_000;
        d.utc_offset_seconds = -8 * 3600;
        d.drive(0.0, 1505.0, 10.0);
        let hours: Vec<HourOfWeek> = d.finish().drives.iter().map(|x| x.hour_of_week).collect();
        // Edges 3 (entered at 16:59:50) and 4 (at 17:00:00) are in the two hours.
        assert_eq!(hours[0], hour(Weekday::Monday, 8));
        assert_eq!(hours[1], hour(Weekday::Monday, 9));
        assert!(hours[1..].iter().all(|h| *h == hour(Weekday::Monday, 9)));
    }

    #[test]
    fn the_time_zone_is_each_fixs_own() {
        let mut d = Drive::new(Line::new(1));
        // Sunday 23:59:20 in Seattle, crossing midnight into Monday as the week wraps;
        // then the phone's time zone changes.
        d.now_ms = MONDAY_5PM - 9 * 3_600_000 - 40_000;
        d.utc_offset_seconds = -8 * 3600;
        d.drive(0.0, 805.0, 10.0);
        d.utc_offset_seconds = -7 * 3600;
        d.drive(805.0, 1505.0, 10.0);
        let hours: Vec<HourOfWeek> = d.finish().drives.iter().map(|x| x.hour_of_week).collect();
        assert_eq!(hours[0], hour(Weekday::Sunday, 23));
        assert_eq!(hours[1], hour(Weekday::Monday, 0));
        assert_eq!(*hours.last().unwrap(), hour(Weekday::Monday, 1));
    }

    #[test]
    fn a_position_wandering_while_standing_adds_no_distance() {
        let mut d = Drive::new(Line::new(1));
        d.drive(0.0, 450.0, 10.0);
        // 400 s at 450 m, the match wandering 1.5 m back and forth: still standing.
        for s in 0..400 {
            d.send(1.0, Some(at(if s % 2 == 0 { 451.5 } else { 450.0 })));
        }
        assert!(d.m.odometer() - 450.0 <= 1.5 + 1e-6, "{}", d.m.odometer());
        assert_eq!(d.m.anchor.unwrap().run.entered, None);
        // Moving on, distance counts from the furthest point reached.
        d.drive(451.5, 470.0, 10.0);
        assert!((d.m.odometer() - 470.0).abs() < 1e-6, "{}", d.m.odometer());
    }

    #[test]
    fn a_position_wandering_at_a_signal_is_all_queue() {
        for jitter in [0.0, 1.0, 2.0] {
            let line = Line::new(1).control(4, Control::Signal, Some(Movement::Straight));
            let mut d = Drive::new(line);
            d.drive(0.0, 450.0, 10.0);
            for s in 0..90 {
                d.send(
                    1.0,
                    Some(at(if s % 2 == 0 { 450.0 + jitter } else { 450.0 })),
                );
            }
            d.drive(450.0 + jitter, 1505.0, 10.0);
            let c = d.finish();
            // At most the first second, when the match jumped forward, isn't queued.
            let queued = c.approaches.single().queued_seconds;
            assert!(queued >= 89.0 - 1e-6, "jitter {jitter}: {queued}");
            // Edge 4 is still driven at 10 m/s, on nearly all of its length.
            assert_eq!(c.drives.len(), 9, "jitter {jitter}: {c:?}");
            let edge4 = c.drives[1];
            assert!(edge4.metres >= 100.0 - jitter - 1e-6, "{edge4:?}");
            assert!(
                (edge4.metres / edge4.moving_seconds - 10.0).abs() < 0.5 + 2.0 * jitter,
                "jitter {jitter}: {edge4:?}"
            );
        }
    }

    #[test]
    fn an_edge_waits_until_its_match_has_settled() {
        let mut d = Drive::new(Line::new(2));
        // 30 m/s: the trim passes in 10 s, a match settles in 30 s.
        d.drive(0.0, 1500.0, 30.0);
        // Only edges left 30 s ago (by 20 s, 600 m) are counted for good.
        assert_eq!(d.counted().drives.len(), 3);
        // The matcher now puts the last 20 s (900 to 1500 m) on the parallel road.
        for (_, truth) in d.sent.iter_mut().rev().take(21) {
            if let Some(t) = truth {
                t.road = 1;
            }
        }
        d.send(
            1.0,
            Some(Truth {
                road: 1,
                ..at(1530.0)
            }),
        );
        assert_eq!(d.counted().drives.len(), 3);
        assert!(
            d.m.pending
                .iter()
                .all(|p| p.edge.feature_index() < 9 || p.edge.tile_id() != 1000),
            "{:?}",
            d.m.pending
        );
    }

    #[test]
    fn a_window_longer_than_the_drive_holds_nothing_back() {
        let mut d = Drive::new(Line::new(1));
        // 3005 m at 10 m/s is 300 s, all of it in the window at the end: the edges from
        // 300 m to 2700 m count all the same, the last of them left 30 s before the end.
        d.drive(0.0, 3005.0, 10.0);
        assert_eq!(d.window.len(), 301);
        assert_eq!(d.finish().drives.len(), 24);
    }

    #[test]
    fn an_edge_waiting_on_the_trim_can_still_be_moved() {
        let mut d = Drive::new(Line::new(2));
        // 5 m/s: the trim takes 60 s, so an edge has settled before the car is past it.
        d.drive(0.0, 995.0, 5.0);
        // Edges 3 to 5 (300 m to 600 m) are counted; 6 to 8 wait on the trim, and 6, left
        // 59 s ago, has settled.
        assert_eq!(d.counted().drives.len(), 3);
        assert_eq!(d.m.pending.len(), 3);
        // The matcher now puts everything from 600 m on on the parallel road.
        for (_, truth) in d.sent.iter_mut() {
            if let Some(t) = truth
                && t.k >= 6
            {
                t.road = 1;
            }
        }
        d.send(
            1.0,
            Some(Truth {
                road: 1,
                ..at(1005.0)
            }),
        );
        // The edges still waiting are dropped; those counted stay.
        assert_eq!(d.counted().drives.len(), 3);
        assert!(
            d.m.pending.iter().all(|p| p.edge.tile_id() != 1000),
            "{:?}",
            d.m.pending
        );
    }

    #[test]
    fn fixes_from_before_the_session_are_not_measured() {
        let mut d = Drive::new(Line::new(1));
        // Free drive's fixes for the first 30 s are in the window when the trip starts.
        d.m = Measurement::new(d.now_ms + 30_000, Vec::new());
        d.drive(0.0, 450.0, 10.0);
        assert!((d.m.odometer() - 150.0).abs() < 1e-6, "{}", d.m.odometer());
        d.drive(450.0, 1505.0, 10.0);
        // From 600 m (300 m into the session) to 1205 m: edges 6 to 11.
        assert_eq!(d.finish().drives.len(), 6);
    }

    trait Single<T> {
        fn single(&self) -> &T;
    }

    impl<T: core::fmt::Debug> Single<T> for Vec<T> {
        fn single(&self) -> &T {
            assert_eq!(self.len(), 1, "{self:?}");
            &self[0]
        }
    }
}
