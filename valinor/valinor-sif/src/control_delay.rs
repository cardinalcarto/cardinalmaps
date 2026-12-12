//! Intersection control delay by movement: a Valinor extension to auto costing
//! (not in mainline), behind the `valinor_control_delays` costing option.
//! The costing itself charges nothing unless the option says so; a router fills the option
//! in by movement for a request that names no mode (see "Extensions" in `docs/routing.md`).
//!
//! Mainline charges a flat [`TRAFFIC_LIGHT_PENALTY`](crate::TRAFFIC_LIGHT_PENALTY)
//! for passing a traffic signal, plus OSRM's turn-angle time, to the elapsed time only.
//! Measured delays are much larger and depend on what the car does at the light:
//! going straight on the main road costs a few seconds, a left from a side street half a minute.
//! Speed data can't hold that difference, because an edge's speed is the same
//! whichever way the car leaves it.
//!
//! So with the option on, a transition through a controlled node (a traffic signal at the node
//! or at the end of the approach edge, or a stop sign at the end of the approach edge)
//! takes its time from a [`ControlDelays`] table by:
//! - [`Control`]: a signal or a stop sign;
//! - [`Approach`]: whether a road bigger than the approach crosses it, and for signals,
//!   whether a secondary or bigger road crosses (big crossings have long signal cycles);
//! - [`Movement`]: straight, right, or left, from the node's headings alone,
//!   never from the tile's driving side;
//! - [`DelaySlot`]: the local time of day, when the route has a time.
//!
//! [`controlled_movement`] does the classifying.
//! It is public so that the tools that fit the table classify bus passages
//! exactly as costing classifies car transitions.
//!
//! The option has two modes ([`ControlDelayMode`]).
//! [`ControlDelayMode::ByMovement`] charges each movement its own fitted delay,
//! turns included, in place of the light penalty, the turn-angle time, and the turn costs.
//! But the table is fitted on buses, and a bus's turn is slower than a car's
//! (it swings wide and pulls away slowly), so the turn delays don't carry over to cars.
//! [`ControlDelayMode::StraightThrough`] keeps only what does:
//! every movement takes the straight-through delay for its control, approach, and slot,
//! in place of the light penalty, and keeps mainline's turn-angle time and turn costs on top.
//!
//! The table is [`CONTROL_DELAYS`], compiled in, so the option works everywhere with no
//! regional data. A speed profile's region may carry a table of its own
//! (see "Control delays" in [`crate::speed_profile`]), which nodes in the region take instead,
//! in both modes, so a refit needs no release.
//!
//! A delay charged here also shows in a leg's congestion, on the approach to the control
//! (see "Modelled congestion" in `docs/routing.md`).

use valhalla_graphtile::graph_tile::{DirectedEdge, GraphTile, NodeInfo, NodeTransition};
use valhalla_graphtile::tile_provider::{GraphTileProvider, GraphTileProviderError};
use valhalla_graphtile::{Access, RoadClass};

/// The traffic control at a node, as the approach sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Control {
    /// A traffic signal at the node, or at the end of the approach edge.
    Signal,
    /// A stop sign at the end of the approach edge (and no signal).
    StopSign,
}

/// How the approach road ranks among the roads at the intersection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Approach {
    /// No road crossing the approach is bigger than it (one of the same class is no bigger),
    /// and none crossing it is secondary or bigger: a main road across side streets.
    MajorAcrossMinor,
    /// No road crossing the approach is bigger than it, but one secondary or bigger crosses:
    /// two big roads.
    ///
    /// Only signals tell this apart from [`Approach::MajorAcrossMinor`];
    /// a stop sign's approach is always one of the other two.
    MajorAcrossMajor,
    /// Some road at the intersection, other than the approach road itself, is bigger.
    Minor,
}

/// What a car does at the node.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Movement {
    /// Within [`STRAIGHT_DEG`] of straight ahead.
    Straight,
    /// A turn clockwise (to the right as seen from above), up to [`REVERSE_DEG`].
    Right,
    /// A turn counterclockwise, up to [`REVERSE_DEG`].
    Left,
    /// A U-turn: more than [`REVERSE_DEG`] either way.
    Reverse,
}

/// A controlled transition, classified.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ControlledMovement {
    pub control: Control,
    pub approach: Approach,
    pub movement: Movement,
}

/// How auto costing charges a controlled transition with `valinor_control_delays` on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ControlDelayMode {
    /// The table's delay for the movement (straight, right, or left), in place of the light
    /// penalty, the turn-angle time, and the turn costs by turn type.
    /// U-turns keep their turn-angle time and costs, with a left's delay for the light penalty.
    ByMovement,
    /// The table's straight-through delay for the control and approach, whatever the movement,
    /// in place of the light penalty; the turn-angle time and turn costs stay as mainline's.
    StraightThrough,
}

impl ControlDelayMode {
    /// The delay this mode charges for a controlled movement in a slot.
    #[inline]
    pub const fn delay(self, table: &ControlDelays, slot: DelaySlot, m: ControlledMovement) -> f32 {
        match self {
            Self::ByMovement => table.get(slot, m),
            Self::StraightThrough => table.get(
                slot,
                ControlledMovement {
                    movement: Movement::Straight,
                    ..m
                },
            ),
        }
    }
}

/// Turns within this many degrees of straight ahead go straight on,
/// and roads within this many degrees of the approach road's line carry it on.
pub const STRAIGHT_DEG: u32 = 30;
/// Turns of more than this many degrees either way are U-turns.
pub const REVERSE_DEG: u32 = 150;

impl Movement {
    /// The movement for a turn of `degree` degrees clockwise (0 to 359) from straight ahead.
    ///
    /// Right is clockwise whichever side traffic drives on.
    #[inline]
    pub const fn of_turn_degree(degree: u32) -> Self {
        let degree = degree % 360;
        if degree <= STRAIGHT_DEG || degree >= 360 - STRAIGHT_DEG {
            Self::Straight
        } else if degree <= REVERSE_DEG {
            Self::Right
        } else if degree >= 360 - REVERSE_DEG {
            Self::Left
        } else {
            Self::Reverse
        }
    }
}

/// The clockwise turn, in degrees (0 to 359), from arriving over the edge with local index
/// `in_back_idx` (the way back out of the node) to leaving over `out_idx`.
///
/// `None` where the node keeps no heading for either (local indexes above 7).
#[inline]
pub fn turn_degree(node: &NodeInfo, in_back_idx: u8, out_idx: u8) -> Option<u32> {
    let in_heading = (u32::from(node.heading(in_back_idx)?) + 180) % 360;
    let out_heading = u32::from(node.heading(out_idx)?);
    Some((out_heading + 360 - in_heading) % 360)
}

/// The hierarchy level a road class is kept on in the standard tile hierarchy
/// (`valhalla_graphtile::tile_hierarchy::STANDARD_LEVELS`): 0 up to primary,
/// 1 for secondary and tertiary, and 2 for the rest.
#[inline]
const fn standard_level(class: RoadClass) -> u8 {
    match class {
        RoadClass::Motorway | RoadClass::Trunk | RoadClass::Primary => 0,
        RoadClass::Secondary | RoadClass::Tertiary => 1,
        RoadClass::Unclassified | RoadClass::Residential | RoadClass::ServiceOther => 2,
    }
}

/// The absolute difference between two headings, in degrees (0 to 180).
#[inline]
const fn heading_diff(a: u32, b: u32) -> u32 {
    let d = (a + 360 - b) % 360;
    if d > 180 { 360 - d } else { d }
}

/// Whether an edge is a drivable road (either way), not a shortcut.
#[inline]
fn drivable_road(e: &DirectedEdge) -> bool {
    !e.is_shortcut()
        && e.is_road()
        && (e.forward_access().contains(Access::Auto) || e.reverse_access().contains(Access::Auto))
}

/// Whether some road at the intersection, other than the approach road, is bigger than it.
///
/// `node` must come from `tile`, at hierarchy level `level`.
/// Roads on the node's own level are compared by class;
/// any road on a higher level (through an upward transition) is bigger than every road on this
/// one, so it counts when the approach is on this level or below.
/// The way back (`in_back_idx`) and edges within [`STRAIGHT_DEG`] of straight ahead
/// (the approach road going on) don't count.
///
/// An upward transition can't be told apart from the approach road itself going on as a bigger
/// class without reading another tile; that rare case reads as a minor approach.
fn bigger_road_crosses<T: GraphTile>(
    tile: &T,
    node: &NodeInfo,
    level: u8,
    approach_class: RoadClass,
    in_back_idx: u8,
) -> bool {
    let ahead = node
        .heading(in_back_idx)
        .map(|b| (u32::from(b) + 180) % 360);
    let crosses = |e: &DirectedEdge| {
        if e.local_edge_index() == in_back_idx || !drivable_road(e) {
            return false;
        }
        // Without headings, an edge can't be placed, so it counts as crossing.
        match (node.heading(e.local_edge_index()), ahead) {
            (Some(h), Some(ahead)) => heading_diff(u32::from(h), ahead) > STRAIGHT_DEG,
            _ => true,
        }
    };
    let same_level = tile
        .get_outbound_edges_from_node(node)
        .iter()
        .any(|e| e.classification() < approach_class && crosses(e));
    same_level
        || (standard_level(approach_class) >= level
            && tile.get_transitions(node).iter().any(NodeTransition::is_up))
}

/// Whether a secondary or bigger road crosses the approach at `node` (from `tile`):
/// a drivable road edge leaving the node on its own level or, through its transitions,
/// on another, other than the way back (`in_back_idx`)
/// and edges within [`STRAIGHT_DEG`] of the approach road's line either way.
///
/// This is `valinor-traffic`'s `crosses_major`, which the separated speed model uses.
///
/// A level whose tile isn't in the tile set (the edge of a regional extract, such as a
/// phone's download) has no roads to cross: the graph ends there, as it does for path search.
/// So next to a missing tile, a signal's approach may read as crossing only minor roads
/// where the whole tile set would say a major one crosses.
///
/// # Errors
///
/// Fails if a tile on another level is there but can't be read.
///
/// # Performance
///
/// Reads another tile for each transition, unless the node's own level settles it.
fn secondary_or_bigger_crosses<T: GraphTile, P: GraphTileProvider>(
    provider: &P,
    tile: &T,
    node: &NodeInfo,
    in_back_idx: u8,
) -> Result<bool, GraphTileProviderError> {
    let Some(back) = node.heading(in_back_idx).map(u32::from) else {
        return Ok(false);
    };
    let ahead = (back + 180) % 360;
    let major = |e: &DirectedEdge, heading: Option<u16>| {
        heading.is_some_and(|h| {
            let h = u32::from(h);
            drivable_road(e)
                && heading_diff(h, ahead) > STRAIGHT_DEG
                && heading_diff(h, back) > STRAIGHT_DEG
                && e.classification() <= RoadClass::Secondary
        })
    };
    let own = tile.get_outbound_edges_from_node(node).iter().any(|e| {
        e.local_edge_index() != in_back_idx && major(e, node.heading(e.local_edge_index()))
    });
    if own {
        return Ok(true);
    }
    for t in tile.get_transitions(node) {
        let other = t.corresponding_end_node_id();
        let found = provider.with_tile_containing(other, |other_tile| {
            other_tile.get_node(other).is_ok_and(|other_node| {
                other_tile
                    .get_outbound_edges_from_node(other_node)
                    .iter()
                    .any(|e| major(e, other_node.heading(e.local_edge_index())))
            })
        });
        match found {
            Ok(true) => return Ok(true),
            Ok(false) => {}
            // The tile set ends here: no road on that level is there to cross.
            Err(error) if error.is_not_available() => {}
            Err(error) => return Err(error),
        }
    }
    Ok(false)
}

/// Classifies the transition from `approach` (an edge ending at `node`) onto the edge with local
/// index `out_idx`, or `None` if the node isn't controlled for the approach.
///
/// `node` must be `approach`'s end node (on the approach's level), from `tile`;
/// `provider` reads the same intersection on other levels.
/// A node is controlled by a signal at the node or on the approach edge,
/// or by a stop sign on the approach edge; a signal wins over a stop sign.
///
/// # Errors
///
/// Fails if a tile on another level is there but can't be read
/// (one missing from the tile set has no roads; see [`secondary_or_bigger_crosses`]).
///
/// # Performance
///
/// Uncontrolled nodes return after reading three flags.
/// Controlled ones scan the node's edges, and for signals on a major approach,
/// those of the same intersection on other levels.
pub fn controlled_movement<T: GraphTile, P: GraphTileProvider>(
    provider: &P,
    tile: &T,
    node: &NodeInfo,
    approach: &DirectedEdge,
    out_idx: u8,
) -> Result<Option<ControlledMovement>, GraphTileProviderError> {
    let control = if node.is_traffic_signal() || approach.has_traffic_signal() {
        Control::Signal
    } else if approach.has_stop_sign() {
        Control::StopSign
    } else {
        return Ok(None);
    };
    let in_back_idx = approach.opposing_local_index();
    let level = approach.end_node_id().level();
    let approach_kind =
        if bigger_road_crosses(tile, node, level, approach.classification(), in_back_idx) {
            Approach::Minor
        } else if control == Control::Signal
            && secondary_or_bigger_crosses(provider, tile, node, in_back_idx)?
        {
            Approach::MajorAcrossMajor
        } else {
            Approach::MajorAcrossMinor
        };
    // A node without headings for the two edges: straight on is the likeliest.
    let movement = turn_degree(node, in_back_idx, out_idx)
        .map_or(Movement::Straight, Movement::of_turn_degree);
    Ok(Some(ControlledMovement {
        control,
        approach: approach_kind,
        movement,
    }))
}

/// A part of the day with its own delays, by local hour (the same on every day of the week).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum DelaySlot {
    /// 22:00 to 06:00.
    Night,
    /// 06:00 to 10:00.
    AmPeak,
    /// 10:00 to 15:00.
    Midday,
    /// 15:00 to 19:00.
    PmPeak,
    /// 19:00 to 22:00.
    Evening,
    /// No time given: an average over the day.
    Untimed,
}

impl DelaySlot {
    /// How many slots there are, [`DelaySlot::Untimed`] included.
    pub const COUNT: usize = 6;

    /// The slot for a local time of week, in seconds from Sunday 00:00 (as predicted speeds
    /// take it), or [`DelaySlot::Untimed`] without one.
    #[inline]
    pub const fn of_seconds_of_week(seconds_of_week: Option<u32>) -> Self {
        let Some(s) = seconds_of_week else {
            return Self::Untimed;
        };
        match (s % 86_400) / 3_600 {
            6..=9 => Self::AmPeak,
            10..=14 => Self::Midday,
            15..=18 => Self::PmPeak,
            19..=21 => Self::Evening,
            _ => Self::Night,
        }
    }
}

/// One slot's delays, in seconds.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SlotDelays {
    /// At signals, by approach (major across minor, major across major, minor)
    /// and movement (straight, right, left).
    pub signal: [[f32; 3]; 3],
    /// At stop signs, by approach (major, minor) and movement (straight, turn).
    pub stop_sign: [[f32; 2]; 2],
}

/// Control delays by slot (see [`SlotDelays`]); a U-turn takes a left's delay.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ControlDelays {
    /// Indexed by [`DelaySlot`].
    pub slots: [SlotDelays; DelaySlot::COUNT],
}

impl ControlDelays {
    /// The delay for a controlled movement in a slot.
    #[inline]
    pub const fn get(&self, slot: DelaySlot, m: ControlledMovement) -> f32 {
        let s = &self.slots[slot as usize];
        match m.control {
            Control::Signal => {
                let a = match m.approach {
                    Approach::MajorAcrossMinor => 0,
                    Approach::MajorAcrossMajor => 1,
                    Approach::Minor => 2,
                };
                let v = match m.movement {
                    Movement::Straight => 0,
                    Movement::Right => 1,
                    Movement::Left | Movement::Reverse => 2,
                };
                s.signal[a][v]
            }
            Control::StopSign => {
                let a = match m.approach {
                    Approach::MajorAcrossMinor | Approach::MajorAcrossMajor => 0,
                    Approach::Minor => 1,
                };
                let v = match m.movement {
                    Movement::Straight => 0,
                    Movement::Right | Movement::Left | Movement::Reverse => 1,
                };
                s.stop_sign[a][v]
            }
        }
    }
}

/// The delays auto costing uses with `valinor_control_delays`
/// (all of them by movement, the straight-through ones only in
/// [`ControlDelayMode::StraightThrough`]), wherever no speed profile region carries its own.
///
/// They are the fit's `control_delays_F_d.csv` (from `control_cv.py`, on the tiles before the
/// right-hand-drive rebuild) rounded to 0.1 s. The refit on the rebuilt tiles
/// (`control_delays_F_d_rhd.csv`) moves eight cells by up to 0.12 s; the compiled table was
/// kept. A file's region can carry either (`valinor-traffic speed-profile --control-delays`).
///
/// Fitted on King County Metro buses (Seattle area, September to November 2026,
/// dwell at stops taken out), weekday hours only, and applied to every day:
/// a weighted least-squares regression of bus seconds over 200 m stretches on each stretch's
/// controls as [`controlled_movement`] classifies them, with a running-time factor per road
/// class and hour and bus-stop terms per road class (`valinor-traffic control-facts`, and
/// `control_cv.py` in the gtfsrt-traffic notes). Delays are shared by every road class.
/// Straight-through delay comes from straight passes; turns carry their own.
/// [`DelaySlot::Untimed`] is the other slots weighted by their passages.
///
/// These are bus delays: buses accelerate slowly and turn wide,
/// so turns in particular run long for a car; [`ControlDelayMode::StraightThrough`] leaves
/// the turn delays out.
pub static CONTROL_DELAYS: ControlDelays = ControlDelays {
    slots: [
        // Night.
        SlotDelays {
            signal: [[6.9, 8.0, 15.5], [12.7, 15.1, 23.4], [14.6, 13.4, 23.1]],
            stop_sign: [[7.7, 14.7], [5.8, 11.8]],
        },
        // AmPeak.
        SlotDelays {
            signal: [[6.8, 9.9, 20.8], [14.3, 17.9, 33.4], [18.9, 20.0, 33.0]],
            stop_sign: [[7.0, 17.1], [7.4, 12.2]],
        },
        // Midday.
        SlotDelays {
            signal: [[7.8, 11.4, 21.7], [15.5, 19.3, 32.8], [18.5, 19.4, 32.4]],
            stop_sign: [[7.3, 17.9], [6.7, 13.1]],
        },
        // PmPeak.
        SlotDelays {
            signal: [[8.9, 11.2, 26.9], [17.6, 22.3, 40.4], [22.4, 25.4, 39.2]],
            stop_sign: [[9.1, 17.3], [8.7, 16.8]],
        },
        // Evening.
        SlotDelays {
            signal: [[7.3, 9.0, 20.1], [14.3, 18.3, 28.4], [16.1, 17.9, 28.1]],
            stop_sign: [[8.2, 15.4], [6.5, 14.6]],
        },
        // Untimed.
        SlotDelays {
            signal: [[7.7, 10.3, 21.9], [15.2, 19.1, 33.2], [18.8, 20.2, 32.6]],
            stop_sign: [[7.8, 16.9], [7.3, 13.8]],
        },
    ],
};

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn movements_by_degree() {
        assert_eq!(Movement::of_turn_degree(0), Movement::Straight);
        assert_eq!(Movement::of_turn_degree(30), Movement::Straight);
        assert_eq!(Movement::of_turn_degree(31), Movement::Right);
        assert_eq!(Movement::of_turn_degree(90), Movement::Right);
        assert_eq!(Movement::of_turn_degree(150), Movement::Right);
        assert_eq!(Movement::of_turn_degree(151), Movement::Reverse);
        assert_eq!(Movement::of_turn_degree(180), Movement::Reverse);
        assert_eq!(Movement::of_turn_degree(209), Movement::Reverse);
        assert_eq!(Movement::of_turn_degree(210), Movement::Left);
        assert_eq!(Movement::of_turn_degree(270), Movement::Left);
        assert_eq!(Movement::of_turn_degree(329), Movement::Left);
        assert_eq!(Movement::of_turn_degree(330), Movement::Straight);
        assert_eq!(Movement::of_turn_degree(359), Movement::Straight);
        assert_eq!(Movement::of_turn_degree(360 + 90), Movement::Right);
    }

    #[test]
    #[expect(
        clippy::float_cmp,
        reason = "values are copied through the table, not computed"
    )]
    fn straight_through_mode_charges_every_movement_the_straight_delay() {
        let slot = DelaySlot::PmPeak;
        let s = &CONTROL_DELAYS.slots[slot as usize];
        for (approach, a) in [
            (Approach::MajorAcrossMinor, 0),
            (Approach::MajorAcrossMajor, 1),
            (Approach::Minor, 2),
        ] {
            for movement in [
                Movement::Straight,
                Movement::Right,
                Movement::Left,
                Movement::Reverse,
            ] {
                let signal = ControlledMovement {
                    control: Control::Signal,
                    approach,
                    movement,
                };
                let st = ControlDelayMode::StraightThrough.delay(&CONTROL_DELAYS, slot, signal);
                assert_eq!(st, s.signal[a][0], "{signal:?}");
                let by = ControlDelayMode::ByMovement.delay(&CONTROL_DELAYS, slot, signal);
                assert_eq!(by, CONTROL_DELAYS.get(slot, signal), "{signal:?}");
                let stop = ControlledMovement {
                    control: Control::StopSign,
                    ..signal
                };
                let st = ControlDelayMode::StraightThrough.delay(&CONTROL_DELAYS, slot, stop);
                assert_eq!(st, s.stop_sign[usize::from(a == 2)][0], "{stop:?}");
            }
        }
        // The table's turns cost more than going straight, so the modes do differ.
        let left = ControlledMovement {
            control: Control::Signal,
            approach: Approach::Minor,
            movement: Movement::Left,
        };
        assert!(
            ControlDelayMode::ByMovement.delay(&CONTROL_DELAYS, slot, left)
                > ControlDelayMode::StraightThrough.delay(&CONTROL_DELAYS, slot, left)
        );
    }

    #[test]
    fn heading_differences_wrap() {
        assert_eq!(heading_diff(10, 350), 20);
        assert_eq!(heading_diff(350, 10), 20);
        assert_eq!(heading_diff(0, 180), 180);
        assert_eq!(heading_diff(90, 90), 0);
    }

    #[test]
    fn slots_by_local_hour() {
        let at = |day: u32, hour: u32| Some(day * 86_400 + hour * 3_600 + 59);
        assert_eq!(DelaySlot::of_seconds_of_week(None), DelaySlot::Untimed);
        assert_eq!(DelaySlot::of_seconds_of_week(at(2, 0)), DelaySlot::Night);
        assert_eq!(DelaySlot::of_seconds_of_week(at(2, 5)), DelaySlot::Night);
        assert_eq!(DelaySlot::of_seconds_of_week(at(2, 6)), DelaySlot::AmPeak);
        assert_eq!(DelaySlot::of_seconds_of_week(at(2, 9)), DelaySlot::AmPeak);
        assert_eq!(DelaySlot::of_seconds_of_week(at(2, 10)), DelaySlot::Midday);
        assert_eq!(DelaySlot::of_seconds_of_week(at(2, 15)), DelaySlot::PmPeak);
        assert_eq!(DelaySlot::of_seconds_of_week(at(2, 19)), DelaySlot::Evening);
        assert_eq!(DelaySlot::of_seconds_of_week(at(6, 22)), DelaySlot::Night);
        assert_eq!(DelaySlot::of_seconds_of_week(at(0, 23)), DelaySlot::Night);
    }

    #[test]
    fn standard_levels_match_the_hierarchy() {
        for level in valhalla_graphtile::tile_hierarchy::STANDARD_LEVELS.iter() {
            assert_eq!(standard_level(level.minimum_road_class), level.level);
        }
        assert_eq!(standard_level(RoadClass::Secondary), 1);
        assert_eq!(standard_level(RoadClass::Unclassified), 2);
    }

    #[test]
    #[expect(
        clippy::float_cmp,
        reason = "values are copied through the table, not computed"
    )]
    fn table_lookup_indexes_each_dimension() {
        let mut t = ControlDelays {
            slots: [SlotDelays {
                signal: [[0.0; 3]; 3],
                stop_sign: [[0.0; 2]; 2],
            }; DelaySlot::COUNT],
        };
        t.slots[DelaySlot::PmPeak as usize].signal[1][2] = 7.0;
        t.slots[DelaySlot::PmPeak as usize].stop_sign[1][1] = 3.0;
        let signal = |approach, movement| ControlledMovement {
            control: Control::Signal,
            approach,
            movement,
        };
        let m = signal(Approach::MajorAcrossMajor, Movement::Left);
        assert_eq!(t.get(DelaySlot::PmPeak, m), 7.0);
        let u = signal(Approach::MajorAcrossMajor, Movement::Reverse);
        assert_eq!(
            t.get(DelaySlot::PmPeak, u),
            7.0,
            "U-turns take the left's delay"
        );
        assert_eq!(t.get(DelaySlot::AmPeak, m), 0.0);
        assert_eq!(
            t.get(DelaySlot::PmPeak, signal(Approach::Minor, Movement::Left)),
            0.0
        );
        let stop = |movement| ControlledMovement {
            control: Control::StopSign,
            approach: Approach::Minor,
            movement,
        };
        assert_eq!(t.get(DelaySlot::PmPeak, stop(Movement::Right)), 3.0);
        assert_eq!(t.get(DelaySlot::PmPeak, stop(Movement::Left)), 3.0);
        assert_eq!(t.get(DelaySlot::PmPeak, stop(Movement::Straight)), 0.0);
    }
}
