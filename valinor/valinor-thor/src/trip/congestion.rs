//! Modelled congestion: the congestion numbers a leg's shape gets from the costing itself
//! (`shape_attributes.congestion`, and OSRM's congestion annotation),
//! where live traffic has none. A Valinor extension: mainline's numbers are live traffic's
//! alone, and unknown everywhere else.
//!
//! # What counts
//!
//! Everything the costing knows that makes a stretch slower than its default speed:
//!
//! - a speed below the edge's default speed at the request's time, whatever it came from
//!   (the traffic priors of a speed profile, a tile's own predicted speeds, or live traffic
//!   blended into them); and
//! - the whole control delay charged on the way
//!   (`valinor_control_delays`: a signal's or a stop sign's, at any hour).
//!
//! An edge's number is how far its speed over the part the leg uses, its share of a control
//! delay included, is below its default speed, on the scale live traffic records use
//! ([`congestion_of_speed_share`]): `1 + round(62 × (1 − default time / time))`.
//! So a number means the same whether a provider measured it or the costing modelled it.
//!
//! # Where a control's delay goes
//!
//! A control's delay belongs to the approach to it: the edges the leg came along over the
//! last [`CONTROL_REACH_M`] before the control (whole edges, so a little more), back to the
//! control before it at most. Edges end at every junction and crossing, and the one before
//! a signal is often a few meters long: with the delay on that edge alone, a route would
//! show a dash of the worst congestion at every signal and nothing before it.
//! Over the approach, the delay slows every edge by the same share (it is divided by the
//! edges' default times), so an approach at its default speed is one number throughout:
//! a short block between two signals reads as slow at any hour, and the last stretch of a
//! long road as a little slow.
//!
//! Where the leg knows less than the reach of an approach (it starts within the reach of the
//! control, or the edges before are not modelled: a live record's, or the far side of a
//! discontinuity), the edges it does know take only their part of the delay, as though the
//! approach ran the whole reach at their speeds. The rest of the delay is drawn nowhere:
//! a leg that starts 5 m before a signal reads as the end of an approach to it, not as
//! a dash of the worst congestion.
//!
//! # Where it applies
//!
//! - Only for a costing that tells its speeds ([`Costing::congestion_speeds`]: auto),
//!   and only for a request with a time: without one the costing knows no hour to speak of.
//! - Only on an edge whose live traffic record cuts no sub-segments
//!   (none, or one without breakpoints). An edge with a record keeps the record's numbers,
//!   unknown ones too, exactly as mainline writes them, and no approach reaches across it.
//! - An edge the costing has nothing to say about (its default speed, and no share of a
//!   control delay) stays unknown (0), as it was. So a request with control delays off,
//!   on tiles without speeds by time and a router without a speed profile,
//!   gets mainline's answer.
//!
//! # How it is built
//!
//! A control's delay is known only once the leg reaches the edge after it,
//! so the edges a control may still reach wait in a [`Modelled`] until then,
//! and are settled on their own once the leg is [`CONTROL_REACH_M`] past them.
//! The speeds come from the costing at the edge's own time, not from the path's elapsed
//! times: whole numbers of km/h, so that an edge at its default speed is exactly that,
//! with no rounding from sums of seconds to turn "nothing to say" into "a little".

use core::ops::Range;
use std::collections::VecDeque;

use valhalla_graphtile::GraphId;
use valhalla_graphtile::graph_tile::{DirectedEdge, GraphTile, NodeInfo};
use valhalla_graphtile::tile_provider::GraphTileProvider;
use valhalla_graphtile::traffic_tile::{UNKNOWN_CONGESTION_VAL, congestion_of_speed_share};
use valhalla_proto::TripLeg;
use valinor_sif::{CongestionSpeeds, Costing, CostingError, TimeInfo};

use crate::path::PathEdge;

/// How far back along the leg a control's delay reaches, in meters: about the room a queue
/// at a signal and the braking before it take, and a city block.
/// Provisional: it decides how the delay is drawn, not how long the route takes.
pub(crate) const CONTROL_REACH_M: f64 = 150.0;

/// Seconds to cover `meters` at `kph`; infinite at a standstill.
#[inline]
fn seconds_at(meters: f64, kph: u32) -> f64 {
    meters * 3.6 / f64::from(kph)
}

/// The congestion value of `meters` of an edge with the costing's `speeds` and
/// `control_seconds` of control delay as its share (see the [module documentation](self)):
/// [`UNKNOWN_CONGESTION_VAL`] where the costing has nothing to say,
/// and otherwise from 1 to 62.
///
/// Nothing to say is an edge at or above its basis speed with no control delay,
/// a basis speed of 0, or no length to speak of.
pub(crate) fn modelled_congestion(
    meters: f64,
    speeds: CongestionSpeeds,
    control_seconds: f64,
) -> u8 {
    // A delay that isn't a positive number is no delay.
    let control_seconds = if control_seconds > 0.0 {
        control_seconds
    } else {
        0.0
    };
    let slowed = speeds.kph < speeds.basis_kph || control_seconds > 0.0;
    if !slowed || speeds.basis_kph == 0 || meters.is_nan() || meters <= 0.0 {
        return UNKNOWN_CONGESTION_VAL;
    }
    let seconds = seconds_at(meters, speeds.kph) + control_seconds;
    congestion_of_speed_share(seconds_at(meters, speeds.basis_kph) / seconds)
}

/// The part of an edge a leg uses, whose congestion the costing models.
#[derive(Clone, Debug)]
struct Part {
    /// Meters of the edge the leg uses.
    meters: f64,
    speeds: CongestionSpeeds,
    /// Where the edge's values are in the leg's `shape_attributes.congestion`.
    values: Range<usize>,
}

impl Part {
    /// The seconds the part takes at its basis speed: what a control's delay is shared out
    /// by. 0 for a part with no basis speed or no length, which has nothing to say anyway.
    fn basis_seconds(&self) -> f64 {
        let seconds = seconds_at(self.meters, self.speeds.basis_kph);
        if seconds.is_finite() && seconds > 0.0 {
            seconds
        } else {
            0.0
        }
    }

    /// Writes the part's congestion into the leg, with its share of a control's delay.
    /// A part the costing has nothing to say about keeps the unknown it was given.
    fn settle(self, leg: &mut TripLeg, control_seconds: f64) {
        let value = modelled_congestion(self.meters, self.speeds, control_seconds);
        if value == UNKNOWN_CONGESTION_VAL {
            return;
        }
        if let Some(values) = leg
            .shape_attributes
            .as_mut()
            .and_then(|attributes| attributes.congestion.get_mut(self.values))
        {
            values.fill(u32::from(value));
        }
    }
}

/// The edge of a leg's last modelled part, which approaches whatever control is at its end.
#[derive(Debug)]
struct Approach {
    id: GraphId,
    edge: DirectedEdge,
    /// Whether the leg uses the edge to its end, and so passes the node there.
    to_end: bool,
}

/// The modelled congestion of a leg as it is built (see the [module documentation](self)):
/// the parts of edges that a control further on may still reach, oldest first.
///
/// The leg builder calls [`arrive`](Self::arrive) at each edge, then
/// [`push`](Self::push) once the edge's shape attributes are written,
/// and [`finish`](Self::finish) after the last.
#[derive(Debug, Default)]
pub(crate) struct Modelled {
    parts: VecDeque<Part>,
    /// The last part's edge; `None` exactly when there are no parts.
    approach: Option<Approach>,
    /// Whether the parts waiting began at a control, which is where its successor's approach
    /// begins however short it is. If not (at the start of the leg, or after an edge that
    /// isn't modelled or a discontinuity), the approach may have begun before them.
    after_control: bool,
}

impl Modelled {
    /// The leg has come to `next`, its next edge: the control delay the costing charges for
    /// going onto it from the last modelled edge, if any, is shared out over the parts
    /// waiting, which are then settled.
    ///
    /// `node` is the node `next` starts at, `tile` holds `next`, and `time` is the time
    /// there, as the leg builder has them.
    ///
    /// There is no delay where the leg doesn't pass the node at the end of the last edge
    /// (it goes on along the same edge past a location in the middle of it).
    /// And the delay is never more than the path's own transition onto `next`,
    /// which holds it: the path may have been costed at a slightly different time,
    /// and a stretch must not take longer here than it does in the route's time.
    /// After a discontinuity (map matching's), the parts before it are settled on their own:
    /// no control further on reaches back across it.
    ///
    /// # Errors
    ///
    /// Fails if the costing can't read the intersection.
    #[expect(
        clippy::too_many_arguments,
        reason = "the transition's inputs, as the leg builder has them"
    )]
    pub(crate) fn arrive<C: Costing, T: GraphTile, P: GraphTileProvider>(
        &mut self,
        leg: &mut TripLeg,
        costing: &C,
        provider: &P,
        node: &NodeInfo,
        next: &PathEdge,
        next_edge: &DirectedEdge,
        tile: &T,
        time: &TimeInfo,
    ) -> Result<(), CostingError> {
        let Some(approach) = &self.approach else {
            return Ok(());
        };
        if next.is_disconnected {
            self.flush(leg);
            return Ok(());
        }
        if !approach.to_end || next.edge_id == approach.id {
            return Ok(());
        }
        let charged = f64::from(next.transition_cost.secs);
        // Nothing was charged, so there is nothing to look up.
        if charged.is_nan() || charged <= 0.0 {
            return Ok(());
        }
        let control = costing
            .control_delay(
                &approach.edge,
                node,
                next_edge,
                tile,
                provider,
                time.seconds_of_week(),
            )?
            .map_or(0.0, |seconds| f64::from(seconds).clamp(0.0, charged));
        if control > 0.0 {
            self.spread(leg, control);
        }
        Ok(())
    }

    /// Takes the leg's newest edge, from `start_pct` to `end_pct` of it at `time`:
    /// `values` is where its congestion values are in the leg if the costing may model them
    /// (the live record cut nothing), and `None` if not.
    ///
    /// An edge that isn't modelled (no values, a request without a time, or a costing that
    /// tells no speeds) settles the parts waiting on their own: no control reaches across it.
    ///
    /// # Errors
    ///
    /// Fails if the costing can't read the edge's speed.
    #[expect(
        clippy::too_many_arguments,
        reason = "the edge and the part of it the leg uses, as the leg builder has them"
    )]
    pub(crate) fn push<C: Costing, T: GraphTile>(
        &mut self,
        leg: &mut TripLeg,
        costing: &C,
        edge: &DirectedEdge,
        edge_id: GraphId,
        tile: &T,
        time: &TimeInfo,
        start_pct: f64,
        end_pct: f64,
        values: Option<Range<usize>>,
    ) -> Result<(), CostingError> {
        let speeds = match &values {
            Some(values) if !values.is_empty() && time.seconds_of_week().is_some() => {
                costing.congestion_speeds(edge, edge_id, tile, time)?
            }
            _ => None,
        };
        let (Some(values), Some(speeds)) = (values, speeds) else {
            self.flush(leg);
            return Ok(());
        };
        self.approach = Some(Approach {
            id: edge_id,
            edge: edge.clone(),
            to_end: end_pct >= 1.0,
        });
        self.add(
            leg,
            Part {
                meters: (f64::from(edge.length()) * (end_pct - start_pct)).max(0.0),
                speeds,
                values,
            },
        );
        Ok(())
    }

    /// Adds a part, and settles on their own the parts a control at the end of it, or
    /// further on, can no longer reach: those with [`CONTROL_REACH_M`] or more after them.
    fn add(&mut self, leg: &mut TripLeg, part: Part) {
        self.parts.push_back(part);
        let mut after: f64 = self.parts.iter().skip(1).map(|part| part.meters).sum();
        while after >= CONTROL_REACH_M {
            let Some(front) = self.parts.pop_front() else {
                break;
            };
            front.settle(leg, 0.0);
            after -= self.parts.front().map_or(after, |part| part.meters);
        }
    }

    /// Settles every part waiting with its share of a control's delay: the delay divided by
    /// the parts' seconds at their basis speeds, so each is slowed by the same share.
    ///
    /// Parts that didn't begin at a control and are short of [`CONTROL_REACH_M`] are the end
    /// of an approach the leg doesn't know the rest of: they take the delay in proportion
    /// to their length of the reach, and the rest of it goes to no part.
    fn spread(&mut self, leg: &mut TripLeg, control_seconds: f64) {
        let meters: f64 = self.parts.iter().map(|part| part.meters).sum();
        let control_seconds = if !self.after_control && meters < CONTROL_REACH_M {
            control_seconds * meters.max(0.0) / CONTROL_REACH_M
        } else {
            control_seconds
        };
        let basis: f64 = self.parts.iter().map(Part::basis_seconds).sum();
        for part in self.parts.drain(..) {
            let share = if basis > 0.0 {
                part.basis_seconds() / basis
            } else {
                0.0
            };
            part.settle(leg, control_seconds * share);
        }
        self.approach = None;
        self.after_control = true;
    }

    /// Settles every part waiting on its own, with no control delay.
    fn flush(&mut self, leg: &mut TripLeg) {
        for part in self.parts.drain(..) {
            part.settle(leg, 0.0);
        }
        self.approach = None;
        self.after_control = false;
    }

    /// The leg is built: its last edge goes on to nothing, so no control delay is charged
    /// at its end, and the parts waiting are settled on their own.
    pub(crate) fn finish(mut self, leg: &mut TripLeg) {
        self.flush(leg);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn speeds(kph: u32, basis_kph: u32) -> CongestionSpeeds {
        CongestionSpeeds { kph, basis_kph }
    }

    /// A leg with `segments` unknown congestion values.
    fn leg(segments: usize) -> TripLeg {
        let mut leg = TripLeg::default();
        leg.shape_attributes.get_or_insert_default().congestion = vec![0; segments];
        leg
    }

    fn congestion(leg: &TripLeg) -> &[u32] {
        &leg.shape_attributes
            .as_ref()
            .expect("attributes")
            .congestion
    }

    /// Parts of `meters` at `speeds`, each with one value, in order.
    fn parts(modelled: &mut Modelled, leg: &mut TripLeg, parts: &[(f64, CongestionSpeeds)]) {
        let first = modelled.parts.back().map_or(0, |part| part.values.end);
        for (i, &(meters, speeds)) in parts.iter().enumerate() {
            let values = first + i..first + i + 1;
            modelled.add(
                leg,
                Part {
                    meters,
                    speeds,
                    values,
                },
            );
        }
    }

    #[test]
    fn a_control_s_delay_is_shared_over_the_edges_of_its_approach() {
        let at_default = speeds(50, 50);
        // A 5 m edge before a signal, and the 130 m before that, back to the signal before,
        // in two edges: 135 m at 50 km/h is 9.72 s, and 8.9 s more makes it 52% of the speed,
        // all the way.
        let (mut modelled, mut leg) = (Modelled::default(), leg(3));
        modelled.after_control = true;
        parts(
            &mut modelled,
            &mut leg,
            &[(100.0, at_default), (30.0, at_default), (5.0, at_default)],
        );
        assert_eq!(congestion(&leg), [0, 0, 0], "nothing is settled yet");
        modelled.spread(&mut leg, 8.9);
        assert_eq!(congestion(&leg), [31, 31, 31]);
        assert!(modelled.parts.is_empty() && modelled.approach.is_none());

        // The same share whatever the edges' default speeds: 100 m at 30 km/h and 50 m at
        // 60 km/h are 15 s, and 5 s more is three quarters of the speed on both.
        let (mut modelled, mut leg) = (Modelled::default(), self::leg(2));
        parts(
            &mut modelled,
            &mut leg,
            &[(100.0, speeds(30, 30)), (50.0, speeds(60, 60))],
        );
        modelled.spread(&mut leg, 5.0);
        assert_eq!(congestion(&leg), [17, 17]);

        // An edge that is slow at the hour as well is slower than the rest of the approach.
        let (mut modelled, mut leg) = (Modelled::default(), self::leg(2));
        parts(
            &mut modelled,
            &mut leg,
            &[(75.0, speeds(25, 50)), (75.0, at_default)],
        );
        modelled.spread(&mut leg, 5.4);
        // 10.8 s at the default speed, so each edge takes 2.7 s of the delay:
        // 5.4 s becomes 13.5 s on the first, and 8.1 s on the second.
        assert_eq!(congestion(&leg), [38, 22]);
    }

    #[test]
    fn an_approach_cut_short_takes_its_part_of_the_delay() {
        // One edge of `meters` at 50 km/h, with the leg's value `at`.
        let part = |meters: f64, at: usize| Part {
            meters,
            speeds: speeds(50, 50),
            values: at..at + 1,
        };
        // A leg that starts 5 m before a signal: 0.36 s of road, and 5 of the reach's 150 m
        // of the 8.9 s. It reads as a whole 150 m approach does (10.8 s and 8.9 s), not 61.
        let (mut modelled, mut leg) = (Modelled::default(), leg(4));
        modelled.add(&mut leg, part(5.0, 0));
        modelled.spread(&mut leg, 8.9);
        assert_eq!(congestion(&leg), [29, 0, 0, 0]);

        // The next signal is 50 m on, and its approach is the block between the two:
        // 3.6 s of road takes all 8.9 s.
        modelled.add(&mut leg, part(50.0, 1));
        modelled.spread(&mut leg, 8.9);
        assert_eq!(congestion(&leg), [29, 45, 0, 0]);

        // An edge that isn't modelled (or a discontinuity) cuts the next approach short
        // as the start of the leg does.
        modelled.flush(&mut leg);
        modelled.add(&mut leg, part(20.0, 2));
        modelled.spread(&mut leg, 8.9);
        assert_eq!(congestion(&leg), [29, 45, 29, 0]);

        // A cut with the reach or more after it changes nothing: 150 m takes it all.
        modelled.flush(&mut leg);
        modelled.add(&mut leg, part(CONTROL_REACH_M, 3));
        modelled.spread(&mut leg, 8.9);
        assert_eq!(congestion(&leg), [29, 45, 29, 29]);
    }

    #[test]
    fn a_control_reaches_back_over_whole_edges_and_no_further() {
        let at_default = speeds(50, 50);
        // 400 m, then 100 m, 60 m, and 5 m to the signal: the last three are the approach
        // (the last 150 m ends within the 100 m edge), and the 400 m edge is on its own.
        let (mut modelled, mut leg) = (Modelled::default(), leg(4));
        parts(
            &mut modelled,
            &mut leg,
            &[
                (400.0, speeds(40, 50)),
                (100.0, at_default),
                (60.0, at_default),
                (5.0, at_default),
            ],
        );
        // The first edge was settled, by its own speed, once the leg was 150 m past it.
        assert_eq!(congestion(&leg), [13, 0, 0, 0]);
        assert_eq!(modelled.parts.len(), 3);
        modelled.spread(&mut leg, 8.9);
        // 165 m is 11.88 s, and 20.78 s with the delay.
        assert_eq!(congestion(&leg), [13, 28, 28, 28]);

        // A long edge up to the signal is the whole approach: 2 km, and hardly slowed.
        let (mut modelled, mut leg) = (Modelled::default(), self::leg(2));
        parts(
            &mut modelled,
            &mut leg,
            &[(80.0, at_default), (2_000.0, at_default)],
        );
        assert_eq!(modelled.parts.len(), 1);
        modelled.spread(&mut leg, 8.9);
        assert_eq!(congestion(&leg), [0, 5]);

        // Exactly the reach after an edge puts it out of reach.
        let (mut modelled, mut leg) = (Modelled::default(), self::leg(2));
        parts(
            &mut modelled,
            &mut leg,
            &[(10.0, at_default), (CONTROL_REACH_M, at_default)],
        );
        assert_eq!(modelled.parts.len(), 1);
    }

    #[test]
    fn edges_without_a_control_ahead_are_settled_by_their_own_speeds() {
        let (mut modelled, mut leg) = (Modelled::default(), leg(3));
        parts(
            &mut modelled,
            &mut leg,
            &[
                (60.0, speeds(50, 50)),
                (60.0, speeds(38, 50)),
                (20.0, speeds(50, 50)),
            ],
        );
        modelled.finish(&mut leg);
        assert_eq!(congestion(&leg), [0, 16, 0]);

        // A control after edges that have no length or no speed to judge by is nobody's.
        let (mut modelled, mut leg) = (Modelled::default(), self::leg(2));
        parts(
            &mut modelled,
            &mut leg,
            &[(0.0, speeds(50, 50)), (30.0, speeds(20, 0))],
        );
        modelled.spread(&mut leg, 8.9);
        assert_eq!(congestion(&leg), [0, 0]);
    }

    #[test]
    fn an_edge_at_its_default_speed_with_no_control_says_nothing() {
        for (kph, basis) in [(50, 50), (60, 50), (140, 140), (1, 1)] {
            for meters in [0.5, 12.0, 200.0, 25_000.0] {
                assert_eq!(modelled_congestion(meters, speeds(kph, basis), 0.0), 0);
                // A delay that isn't a positive number is no delay.
                for control in [-3.0, -0.0, f64::NAN, f64::NEG_INFINITY] {
                    assert_eq!(modelled_congestion(meters, speeds(kph, basis), control), 0);
                }
            }
        }
        // Nothing to judge against, and nothing to judge.
        assert_eq!(modelled_congestion(100.0, speeds(30, 0), 5.0), 0);
        assert_eq!(modelled_congestion(100.0, speeds(0, 0), 0.0), 0);
        for meters in [0.0, -1.0, f64::NAN] {
            assert_eq!(modelled_congestion(meters, speeds(30, 50), 5.0), 0);
        }
    }

    #[test]
    fn a_speed_below_the_default_is_its_share_of_it_on_the_live_scale() {
        // The values the live traffic conflator writes for the same shares of a road's speed.
        for (kph, basis, value) in [
            (49, 50, 2),
            (45, 50, 7),
            (38, 50, 16),
            (25, 50, 32),
            (12, 50, 48),
            (1, 50, 62),
            (0, 50, 62),
            (90, 100, 7),
        ] {
            // The length doesn't matter without a control.
            for meters in [1.0, 80.0, 3_000.0] {
                assert_eq!(
                    modelled_congestion(meters, speeds(kph, basis), 0.0),
                    value,
                    "{kph} of {basis} km/h over {meters} m"
                );
            }
        }
    }

    #[test]
    fn all_of_a_control_delay_counts_against_the_stretch_it_is_charged_to() {
        // 200 m at 50 km/h is 14.4 s; 6.9 s at a signal makes it 21.3 s, 68% of the speed.
        assert_eq!(modelled_congestion(200.0, speeds(50, 50), 6.9), 21);
        // The same signal after a short block, and after a long one.
        assert_eq!(modelled_congestion(80.0, speeds(50, 50), 6.9), 35);
        assert_eq!(modelled_congestion(10.0, speeds(50, 50), 6.9), 57);
        assert_eq!(modelled_congestion(2_000.0, speeds(50, 50), 6.9), 4);
        // With a slow hour as well: 200 m at 38 km/h is 18.9 s, and 8.9 s more is 27.8 s.
        assert_eq!(modelled_congestion(200.0, speeds(38, 50), 8.9), 31);
        // More delay is never less congestion, and it never reads as closed (63).
        let mut last = 0;
        for tenths in 0..=6_000 {
            let value = modelled_congestion(200.0, speeds(50, 50), f64::from(tenths) / 10.0);
            assert!(
                value >= last && value <= 62,
                "{tenths}: {value} after {last}"
            );
            last = value;
        }
        assert_eq!(last, 62);
        assert_eq!(
            modelled_congestion(200.0, speeds(50, 50), f64::INFINITY),
            62
        );
        // An edge faster than its default speed is still slowed by its control:
        // 12 s and 6.9 s, against 14.4 s.
        assert_eq!(modelled_congestion(200.0, speeds(60, 50), 6.9), 16);
    }
}
