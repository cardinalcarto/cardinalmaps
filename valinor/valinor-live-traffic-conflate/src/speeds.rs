//! From what stations say now to the speed record of each governed edge.
//!
//! This is the per-cycle part of conflation: arithmetic over the static match,
//! with no graph access.
//!
//! - A level means a share of the edge's free-flow speed
//!   ([`crate::settings::LevelFractions`]: provisional, uncalibrated),
//!   where free-flow is the tile's free-flow speed if it has one, else the edge's default
//!   speed, and never more than the default speed.
//! - A measured speed is used as it is, capped at the edge's default speed.
//! - A station with neither, or whose reading is stale, writes unknown.
//!
//! A traffic record divides an edge into at most three stretches.
//! Where station boundaries fall inside an edge, the record follows them;
//! where that would need more than three stretches,
//! the whole edge takes what governs its midpoint.
//! A router applies a record's overall speed to the whole edge,
//! so an edge of which stations govern less than
//! [`crate::settings::MatchSettings::min_edge_coverage`] gets no record at all.

use valhalla_graphtile::traffic_tile::{
    CongestionValue, MAX_TRAFFIC_SPEED_KPH, SpeedValue, TrafficSpeed, TrafficSpeedBuilder,
};
use valinor_live_traffic::{Document, FlowLevel};

use crate::settings::{Settings, congestion_of};
use crate::static_match::{EdgePlan, ShortcutPlan, StaticMatch};

/// The slowest speed a record can hold, in km/h.
/// Speeds are stored in steps of 2 km/h, and a stored zero means closed.
const MIN_SPEED_KPH: f64 = 2.0;

/// What a station says now.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum StationValue {
    /// Nothing usable: the station is silent, its reading is stale, or it isn't in the
    /// document.
    Silent,
    Level(FlowLevel),
    /// A measured speed, in km/h.
    Speed(f64),
}

/// How many stations said what, for logs and reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ValueCounts {
    pub level: usize,
    pub speed: usize,
    /// In the document with neither a level nor a speed.
    pub silent: usize,
    /// In the document with a reading older than the limit.
    pub stale: usize,
    /// In the static match but not in the document.
    pub missing: usize,
}

/// What each station of the static match says in a document, at `now` (Unix seconds).
///
/// A reading is stale when its `observed_at` is more than
/// [`crate::settings::Staleness::reading_max_age_s`] before `now`.
/// A reading without an `observed_at` is as old as the document's fetch.
/// The caller decides whether the document itself is fresh enough to use at all.
pub fn station_values(
    matched: &StaticMatch,
    document: &Document,
    now: i64,
    settings: &Settings,
) -> (Vec<StationValue>, ValueCounts) {
    let mut counts = ValueCounts::default();
    let by_id: std::collections::HashMap<&str, &valinor_live_traffic::PointReading> = document
        .readings
        .iter()
        .map(|reading| (reading.id.as_str(), reading))
        .collect();
    let values = matched
        .stations
        .iter()
        .map(|station| {
            let Some(reading) = by_id.get(station.id.as_str()) else {
                counts.missing += 1;
                return StationValue::Silent;
            };
            let observed_at = reading.observed_at.unwrap_or(document.fetched_at);
            if now.saturating_sub(observed_at) > settings.staleness.reading_max_age_s {
                counts.stale += 1;
                return StationValue::Silent;
            }
            match (reading.speed_kph, reading.level) {
                (Some(speed), _) if speed.is_finite() && speed >= 0.0 => {
                    counts.speed += 1;
                    StationValue::Speed(speed)
                }
                (_, Some(level)) => {
                    counts.level += 1;
                    StationValue::Level(level)
                }
                _ => {
                    counts.silent += 1;
                    StationValue::Silent
                }
            }
        })
        .collect();
    (values, counts)
}

/// Whether two neighboring stations agree: both say something,
/// and either the same level, or speeds within the tolerance.
/// A level and a speed never agree.
pub fn agree(a: StationValue, b: StationValue, speed_tolerance_kph: f64) -> bool {
    match (a, b) {
        (StationValue::Level(a), StationValue::Level(b)) => a == b,
        (StationValue::Speed(a), StationValue::Speed(b)) => (a - b).abs() <= speed_tolerance_kph,
        _ => false,
    }
}

/// The speed a station's value means on an edge, or `None` for unknown.
pub fn speed_on_edge(
    value: StationValue,
    plan: &EdgePlan,
    settings: &Settings,
) -> Option<SpeedValue> {
    live_on_edge(value, plan, settings).map(|(speed, _)| speed)
}

/// The speed a station's value means on an edge, and the congestion value that goes with it
/// ([`congestion_of`], from the speed before it is rounded), or `None` for unknown.
pub fn live_on_edge(
    value: StationValue,
    plan: &EdgePlan,
    settings: &Settings,
) -> Option<(SpeedValue, CongestionValue)> {
    let default_kph = f64::from(plan.speed_kph);
    if default_kph <= 0.0 {
        return None;
    }
    let kph = match value {
        StationValue::Silent => return None,
        StationValue::Level(level) => {
            let free_flow = plan
                .free_flow_kph
                .map_or(default_kph, |kph| f64::from(kph).min(default_kph));
            free_flow * settings.levels.of(level)
        }
        StationValue::Speed(kph) => kph,
    };
    let kph = kph
        .min(default_kph)
        .min(f64::from(MAX_TRAFFIC_SPEED_KPH))
        .max(MIN_SPEED_KPH);
    let congestion =
        CongestionValue::try_new(congestion_of(kph, f64::from(basis_kph(plan)))).ok()?;
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "clamped to 2..=252 above"
    )]
    let speed = SpeedValue::try_new(kph.round() as u8).ok()?;
    Some((speed, congestion))
}

/// How an edge's record came out, for counting.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum RecordKind {
    /// No record: unknown.
    Unknown,
    /// One level over all the governed length.
    Level(u8),
    /// A measured speed, or several different values along the edge.
    Other,
}

/// The record of an edge, and how it came out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EdgeRecord {
    pub speed: TrafficSpeed,
    pub kind: RecordKind,
    /// Meters of the edge with a speed.
    pub known_m: u32,
    /// Meters of the edge with a speed only because two neighbors agree.
    pub agreed_m: u32,
    /// Whether the record took the midpoint's value because it needed more than three
    /// stretches.
    pub simplified: bool,
    /// Milliseconds to cross the edge as the record tells it
    /// (a stretch without a speed at the edge's speed without live traffic).
    pub travel_ms: u64,
}

/// The speed taken for an edge where it has no live speed, in km/h: the basis of the level
/// fractions (its free-flow speed where the tile has one, never above its default speed).
pub fn basis_kph(plan: &EdgePlan) -> u8 {
    plan.free_flow_kph
        .map_or(plan.speed_kph, |kph| kph.min(plan.speed_kph))
}

/// Milliseconds to cross `meters` at `kph`.
pub fn crossing_ms(meters: u32, kph: u32) -> u64 {
    (u64::from(meters) * 3600)
        .checked_div(u64::from(kph))
        .unwrap_or(0)
}

/// The speed for a shortcut's record: its length over the time to cross the edges it
/// stands for, each at its live speed (`live_ms`: the milliseconds its record says it
/// takes to cross, see [`EdgeRecord::travel_ms`]) or else at its speed without live traffic.
///
/// `None` (unknown) if none of the edges has a live speed.
/// The speed is never above the shortcut's own default speed.
/// Its congestion value is [`congestion_of`] that speed against the shortcut's own speed
/// without live traffic.
pub fn shortcut_speed(
    plan: &ShortcutPlan,
    live_ms: impl Fn(u64) -> Option<u64>,
) -> Option<(SpeedValue, CongestionValue)> {
    let mut any_live = false;
    let mut total_ms: u64 = 0;
    for base in &plan.base {
        total_ms += if let Some(ms) = live_ms(base.edge) {
            any_live = true;
            ms
        } else {
            crossing_ms(base.length_m, u32::from(base.kph))
        };
    }
    if !any_live || total_ms == 0 {
        return None;
    }
    let kph = (u64::from(plan.length_m) * 3600 + total_ms / 2) / total_ms;
    let kph = kph
        .min(u64::from(plan.speed_kph))
        .min(u64::from(MAX_TRAFFIC_SPEED_KPH))
        .max(2);
    let speed = SpeedValue::try_new(u8::try_from(kph).ok()?).ok()?;
    // The same time as a speed before rounding. (Both numbers are far below 2^52.)
    #[expect(
        clippy::cast_precision_loss,
        reason = "meters and milliseconds of one shortcut"
    )]
    let exact_kph = (f64::from(plan.length_m) * 3600.0 / total_ms as f64)
        .min(f64::from(plan.speed_kph))
        .max(MIN_SPEED_KPH);
    let congestion =
        CongestionValue::try_new(congestion_of(exact_kph, f64::from(plan.basis_kph))).ok()?;
    Some((speed, congestion))
}

/// A level's place in [`RecordKind::Level`].
pub const fn level_index(level: FlowLevel) -> u8 {
    match level {
        FlowLevel::FreeFlow => 0,
        FlowLevel::Moderate => 1,
        FlowLevel::Heavy => 2,
        FlowLevel::StopAndGo => 3,
    }
}

/// A stretch of an edge, in whole meters from its start.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Stretch {
    from: u32,
    to: u32,
    speed: Option<SpeedValue>,
    /// The congestion value that goes with the speed.
    congestion: Option<CongestionValue>,
    value: StationValue,
    agreed: bool,
}

/// The record of one governed edge, given what every station says.
///
/// `values` is indexed like [`StaticMatch::stations`].
#[expect(
    clippy::too_many_lines,
    reason = "one edge, from its claims to its record"
)]
pub fn edge_record(plan: &EdgePlan, values: &[StationValue], settings: &Settings) -> EdgeRecord {
    let unknown = EdgeRecord {
        speed: TrafficSpeed::default(),
        kind: RecordKind::Unknown,
        known_m: 0,
        agreed_m: 0,
        simplified: false,
        travel_ms: 0,
    };
    let length = plan.length_m;
    if length == 0 {
        return unknown;
    }
    let value_of = |station: u32| {
        values
            .get(station as usize)
            .copied()
            .unwrap_or(StationValue::Silent)
    };
    let meters = |m: f64| -> u32 {
        #[expect(
            clippy::cast_possible_truncation,
            clippy::cast_sign_loss,
            reason = "clamped to the edge's length, a u32"
        )]
        let rounded = m.round().clamp(0.0, f64::from(length)) as u32;
        rounded
    };
    // The claims that count now, as stretches in whole meters.
    let mut claims: Vec<Stretch> = plan
        .claims
        .iter()
        .filter(|claim| {
            claim.partner.is_none_or(|partner| {
                agree(
                    value_of(claim.station),
                    value_of(partner),
                    settings.agreeing_speed_tolerance_kph,
                )
            })
        })
        .map(|claim| {
            let value = value_of(claim.station);
            let live = live_on_edge(value, plan, settings);
            Stretch {
                from: meters(claim.from_m),
                to: meters(claim.to_m),
                speed: live.map(|(speed, _)| speed),
                congestion: live.map(|(_, congestion)| congestion),
                value,
                agreed: claim.partner.is_some(),
            }
        })
        .filter(|stretch| stretch.to > stretch.from)
        .collect();
    claims.sort_by_key(|stretch| (stretch.from, stretch.to));

    // Cut the edge at every claim boundary; each piece takes the one claim that covers it.
    // (Claims don't overlap, except by rounding; a piece two claims cover with different
    // speeds is unknown.)
    let mut cuts: Vec<u32> = claims
        .iter()
        .flat_map(|stretch| [stretch.from, stretch.to])
        .chain([0, length])
        .collect();
    cuts.sort_unstable();
    cuts.dedup();
    let mut stretches: Vec<Stretch> = Vec::new();
    let mut known_m = 0;
    let mut agreed_m = 0;
    let mut kinds: Vec<StationValue> = Vec::new();
    for pair in cuts.windows(2) {
        let (from, to) = (pair[0], pair[1]);
        let mut covering = claims
            .iter()
            .filter(|stretch| stretch.from <= from && to <= stretch.to);
        let piece = match (covering.next(), covering.next()) {
            (Some(only), None) => Stretch { from, to, ..*only },
            (Some(a), Some(b)) if a.speed == b.speed => Stretch { from, to, ..*a },
            _ => Stretch {
                from,
                to,
                speed: None,
                congestion: None,
                value: StationValue::Silent,
                agreed: false,
            },
        };
        if piece.speed.is_some() {
            known_m += to - from;
            if piece.agreed {
                agreed_m += to - from;
            }
            if !kinds.contains(&piece.value) {
                kinds.push(piece.value);
            }
        }
        match stretches.last_mut() {
            Some(last) if last.speed == piece.speed => last.to = to,
            _ => stretches.push(piece),
        }
    }
    if f64::from(known_m) < settings.matching.min_edge_coverage * f64::from(length) || known_m == 0
    {
        return unknown;
    }
    let kind = match kinds.as_slice() {
        [StationValue::Level(level)] => RecordKind::Level(level_index(*level)),
        _ => RecordKind::Other,
    };

    let build = |stretches: &[Stretch]| {
        let mut builder = TrafficSpeedBuilder::with_edge_length(length);
        for stretch in stretches {
            let stretch_length = stretch.to - stretch.from;
            builder = match stretch.speed {
                Some(speed) => {
                    builder.with_speed_segment(speed, stretch.congestion, stretch_length)
                }
                None => builder.with_unknown_segment(stretch_length),
            }
            .ok()?;
        }
        builder.build().ok()
    };
    let (speed, simplified) = if stretches.len() <= 3 {
        (build(&stretches), None)
    } else {
        // Too many stretches for a record: the whole edge takes its midpoint's value.
        let midpoint = length / 2;
        let at_midpoint = stretches
            .iter()
            .find(|stretch| stretch.from <= midpoint && midpoint < stretch.to);
        (
            at_midpoint.and_then(|stretch| {
                stretch
                    .speed
                    .map(|speed| TrafficSpeed::single_speed(speed, stretch.congestion))
            }),
            at_midpoint.map(|stretch| stretch.value),
        )
    };
    // A simplified record is of its midpoint's kind, whatever else lay on the edge.
    let kind = match simplified {
        Some(StationValue::Level(level)) => RecordKind::Level(level_index(level)),
        Some(_) => RecordKind::Other,
        None => kind,
    };
    let simplified = stretches.len() > 3;
    // The time to cross the edge as the record tells it: each stretch at its stored speed,
    // and a stretch without one at the edge's speed without live traffic.
    let basis_kph = u32::from(basis_kph(plan));
    let travel_ms = if simplified {
        speed
            .and_then(|speed| speed.overall_speed())
            .map_or(0, |kph| crossing_ms(length, u32::from(kph)))
    } else {
        stretches
            .iter()
            .map(|stretch| {
                let kph = stretch.speed.map_or(basis_kph, |speed| {
                    u32::from(speed.into_encoded_value()) << 1
                });
                crossing_ms(stretch.to - stretch.from, kph)
            })
            .sum()
    };
    match speed {
        Some(speed) if speed.has_valid_speed() => EdgeRecord {
            speed,
            kind,
            known_m,
            agreed_m,
            simplified,
            travel_ms,
        },
        _ => unknown,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::static_match::{PlanClaim, ShortcutBase};
    use valhalla_graphtile::traffic_tile::{SegmentTrafficInfo, TrafficSegment};

    fn plan(length_m: u32, claims: &[(f64, f64, u32, Option<u32>)]) -> EdgePlan {
        EdgePlan {
            edge: 1,
            length_m,
            speed_kph: 100,
            free_flow_kph: None,
            chain: 0,
            claims: claims
                .iter()
                .map(|&(from_m, to_m, station, partner)| PlanClaim {
                    from_m,
                    to_m,
                    station,
                    partner,
                })
                .collect(),
        }
    }

    fn settings() -> Settings {
        Settings::default()
    }

    const FREE: StationValue = StationValue::Level(FlowLevel::FreeFlow);
    const MODERATE: StationValue = StationValue::Level(FlowLevel::Moderate);
    const HEAVY: StationValue = StationValue::Level(FlowLevel::Heavy);
    const STOP: StationValue = StationValue::Level(FlowLevel::StopAndGo);

    #[test]
    fn levels_are_shares_of_free_flow_capped_at_the_default_speed() {
        let speed = |value, default, free_flow| {
            let plan = EdgePlan {
                speed_kph: default,
                free_flow_kph: free_flow,
                ..plan(100, &[])
            };
            speed_on_edge(value, &plan, &settings()).map(SpeedValue::into_inner)
        };
        // No free-flow speed in the tile: the default speed stands in.
        assert_eq!(speed(FREE, 100, None), Some(100));
        assert_eq!(speed(MODERATE, 100, None), Some(75));
        assert_eq!(speed(HEAVY, 100, None), Some(50));
        assert_eq!(speed(STOP, 100, None), Some(20));
        // A free-flow speed below the default is the base.
        assert_eq!(speed(FREE, 100, Some(90)), Some(90));
        assert_eq!(speed(HEAVY, 100, Some(90)), Some(45));
        // A free-flow speed above the default never lifts a speed above the default.
        assert_eq!(speed(FREE, 100, Some(120)), Some(100));
        assert_eq!(speed(MODERATE, 100, Some(120)), Some(75));
        // Measured speeds are used as they are, capped at the default.
        assert_eq!(speed(StationValue::Speed(63.4), 100, None), Some(63));
        assert_eq!(speed(StationValue::Speed(130.0), 100, Some(120)), Some(100));
        // Never zero (which would mean closed), and never the reserved values.
        assert_eq!(speed(StationValue::Speed(0.0), 100, None), Some(2));
        assert_eq!(speed(STOP, 5, None), Some(2));
        assert_eq!(speed(FREE, 255, None), Some(252));
        // Nothing to say, or no speed to take a share of.
        assert_eq!(speed(StationValue::Silent, 100, None), None);
        assert_eq!(speed(FREE, 0, None), None);
    }

    #[test]
    fn every_speed_has_the_congestion_of_its_share_of_the_edges_own_speed() {
        let congestion = |value, default, free_flow| {
            let plan = EdgePlan {
                speed_kph: default,
                free_flow_kph: free_flow,
                ..plan(100, &[])
            };
            live_on_edge(value, &plan, &settings()).map(|(_, congestion)| congestion.into_inner())
        };
        // The four levels, whatever the edge's speed (97 km/h stores 73 and 19 for these two).
        for default in [40, 97, 113] {
            assert_eq!(congestion(FREE, default, None), Some(1));
            assert_eq!(congestion(MODERATE, default, None), Some(17));
            assert_eq!(congestion(HEAVY, default, None), Some(32));
            assert_eq!(congestion(STOP, default, None), Some(51));
        }
        // Against the lower of the free-flow and default speeds, as the fractions are.
        assert_eq!(congestion(HEAVY, 100, Some(90)), Some(32));
        assert_eq!(congestion(MODERATE, 100, Some(120)), Some(17));
        // A measured speed, by the same rule: 63.4 of 100 is 1 + round(62 × 0.366).
        assert_eq!(congestion(StationValue::Speed(63.4), 100, None), Some(24));
        assert_eq!(congestion(StationValue::Speed(130.0), 100, None), Some(1));
        assert_eq!(
            congestion(StationValue::Speed(45.0), 100, Some(90)),
            Some(32)
        );
        // A standstill is the most congestion there is short of a closure.
        assert_eq!(congestion(StationValue::Speed(0.0), 100, None), Some(62));
        // No speed, no congestion.
        assert_eq!(congestion(StationValue::Silent, 100, None), None);
    }

    #[test]
    fn custom_fractions_apply() {
        let mut settings = settings();
        settings.levels.heavy = 0.4;
        let speed = speed_on_edge(HEAVY, &plan(100, &[]), &settings);
        assert_eq!(speed.map(SpeedValue::into_inner), Some(40));
    }

    #[test]
    fn agreement() {
        assert!(agree(FREE, FREE, 10.0));
        assert!(!agree(FREE, MODERATE, 10.0));
        assert!(agree(
            StationValue::Speed(50.0),
            StationValue::Speed(60.0),
            10.0
        ));
        assert!(!agree(
            StationValue::Speed(50.0),
            StationValue::Speed(60.5),
            10.0
        ));
        assert!(!agree(FREE, StationValue::Speed(100.0), 10.0));
        assert!(!agree(FREE, StationValue::Silent, 10.0));
        assert!(!agree(StationValue::Silent, StationValue::Silent, 10.0));
    }

    #[test]
    fn one_station_over_the_whole_edge_is_a_single_speed() {
        let record = edge_record(
            &plan(1000, &[(0.0, 1000.0, 0, None)]),
            &[HEAVY],
            &settings(),
        );
        assert_eq!(record.speed.overall_speed(), Some(50));
        assert_eq!(record.kind, RecordKind::Level(2));
        assert_eq!(record.known_m, 1000);
        assert_eq!(
            record.speed.segment_info(TrafficSegment::First),
            SegmentTrafficInfo::Speed {
                speed_kph: 50,
                congestion: Some(32),
                breakpoint: 255
            }
        );
    }

    #[test]
    fn a_boundary_inside_an_edge_becomes_a_breakpoint() {
        let plan = plan(1000, &[(0.0, 400.0, 0, None), (400.0, 1000.0, 1, None)]);
        let record = edge_record(&plan, &[FREE, STOP], &settings());
        assert_eq!(
            record.speed.segment_info(TrafficSegment::First),
            SegmentTrafficInfo::Speed {
                speed_kph: 100,
                congestion: Some(1),
                breakpoint: 102
            }
        );
        assert_eq!(
            record.speed.segment_info(TrafficSegment::Second),
            SegmentTrafficInfo::Speed {
                speed_kph: 20,
                congestion: Some(51),
                breakpoint: 255
            }
        );
        // The overall speed is the average over the length: 0.4 * 100 + 0.6 * 20.
        assert_eq!(record.speed.overall_speed(), Some(52));
        assert_eq!(record.kind, RecordKind::Other);
        assert!(!record.simplified);
    }

    #[test]
    fn equal_neighbors_merge_and_a_silent_one_leaves_its_stretch_unknown() {
        let plan = plan(1000, &[(0.0, 400.0, 0, None), (400.0, 1000.0, 1, None)]);
        let record = edge_record(&plan, &[HEAVY, HEAVY], &settings());
        assert_eq!(
            record.speed,
            TrafficSpeed::single_speed(
                SpeedValue::try_new(50).unwrap(),
                CongestionValue::try_new(32).ok()
            )
        );
        assert_eq!(record.kind, RecordKind::Level(2));

        // The first station is silent: its 400 m are unknown, the rest (60%) is written.
        let record = edge_record(&plan, &[StationValue::Silent, HEAVY], &settings());
        assert_eq!(
            record.speed.segment_info(TrafficSegment::First),
            SegmentTrafficInfo::NoData { breakpoint: 102 }
        );
        assert_eq!(record.speed.overall_speed(), Some(50));
        assert_eq!(record.known_m, 600);

        // The second is silent: 40% is less than half of the edge, so no record at all.
        let record = edge_record(&plan, &[HEAVY, StationValue::Silent], &settings());
        assert_eq!(record.speed, TrafficSpeed::default());
        assert_eq!(record.kind, RecordKind::Unknown);
        assert!(!record.speed.has_valid_speed());

        // Both silent.
        let silent = [StationValue::Silent; 2];
        assert_eq!(
            edge_record(&plan, &silent, &settings()).kind,
            RecordKind::Unknown
        );
    }

    /// An 8 km edge between two stations at its ends: 1.5 km each for sure,
    /// and the middle 5 km only if they agree.
    fn long_gap() -> EdgePlan {
        plan(
            8000,
            &[
                (0.0, 1500.0, 0, None),
                (1500.0, 4000.0, 0, Some(1)),
                (4000.0, 6500.0, 1, Some(0)),
                (6500.0, 8000.0, 1, None),
            ],
        )
    }

    #[test]
    fn agreeing_neighbors_fill_the_gap() {
        let record = edge_record(&long_gap(), &[MODERATE, MODERATE], &settings());
        assert_eq!(
            record.speed,
            TrafficSpeed::single_speed(
                SpeedValue::try_new(75).unwrap(),
                CongestionValue::try_new(17).ok()
            )
        );
        assert_eq!(record.known_m, 8000);
        assert_eq!(record.agreed_m, 5000);
    }

    #[test]
    fn disagreeing_neighbors_leave_the_middle_unknown() {
        // 3 km of 8 km is governed: under half, so the edge gets no record.
        let record = edge_record(&long_gap(), &[MODERATE, HEAVY], &settings());
        assert_eq!(record.kind, RecordKind::Unknown);
        // With a lower coverage requirement, the record has its three stretches.
        let mut lenient = settings();
        lenient.matching.min_edge_coverage = 0.25;
        let record = edge_record(&long_gap(), &[MODERATE, HEAVY], &lenient);
        assert_eq!(record.known_m, 3000);
        assert_eq!(record.agreed_m, 0);
        assert_eq!(
            record.speed.segment_info(TrafficSegment::First),
            SegmentTrafficInfo::Speed {
                speed_kph: 74,
                congestion: Some(17),
                breakpoint: 47
            }
        );
        assert_eq!(
            record.speed.segment_info(TrafficSegment::Second),
            SegmentTrafficInfo::NoData { breakpoint: 207 }
        );
        assert_eq!(
            record.speed.segment_info(TrafficSegment::Third),
            SegmentTrafficInfo::Speed {
                speed_kph: 50,
                congestion: Some(32),
                breakpoint: 255
            }
        );
    }

    #[test]
    fn a_silent_or_stale_neighbor_fills_nothing() {
        let mut lenient = settings();
        lenient.matching.min_edge_coverage = 0.1;
        let record = edge_record(&long_gap(), &[MODERATE, StationValue::Silent], &lenient);
        assert_eq!(record.known_m, 1500);
        assert_eq!(record.agreed_m, 0);
    }

    #[test]
    fn speeds_agree_within_the_tolerance_only() {
        let within = [StationValue::Speed(80.0), StationValue::Speed(72.0)];
        let record = edge_record(&long_gap(), &within, &settings());
        assert_eq!(record.known_m, 8000);
        assert_eq!(record.agreed_m, 5000);
        // Each half keeps its own station's speed.
        assert_eq!(
            record.speed.segment_info(TrafficSegment::First),
            SegmentTrafficInfo::Speed {
                speed_kph: 80,
                congestion: Some(13),
                breakpoint: 127
            }
        );
        assert_eq!(
            record.speed.segment_info(TrafficSegment::Second),
            SegmentTrafficInfo::Speed {
                speed_kph: 72,
                congestion: Some(18),
                breakpoint: 255
            }
        );
        let outside = [StationValue::Speed(80.0), StationValue::Speed(69.0)];
        assert_eq!(
            edge_record(&long_gap(), &outside, &settings()).kind,
            RecordKind::Unknown
        );
        // A level and a speed never agree.
        let mixed = [MODERATE, StationValue::Speed(75.0)];
        assert_eq!(edge_record(&long_gap(), &mixed, &settings()).agreed_m, 0);
    }

    #[test]
    fn more_than_three_stretches_take_the_midpoint() {
        let plan = plan(
            4000,
            &[
                (0.0, 1000.0, 0, None),
                (1000.0, 2500.0, 1, None),
                (2500.0, 3000.0, 2, None),
                (3000.0, 4000.0, 3, None),
            ],
        );
        let record = edge_record(&plan, &[FREE, HEAVY, FREE, STOP], &settings());
        assert!(record.simplified);
        assert_eq!(
            record.speed,
            TrafficSpeed::single_speed(
                SpeedValue::try_new(50).unwrap(),
                CongestionValue::try_new(32).ok()
            )
        );
    }

    #[test]
    fn readings_go_stale_and_missing_stations_are_silent() {
        use crate::chain::tests::reading;
        use crate::static_match::{PlacedBy, StationRecord, StationStatus};
        use valinor_live_traffic::Direction;
        let station = |id: &str| StationRecord {
            id: id.to_owned(),
            road: None,
            direction: Direction::Northbound,
            milepost: None,
            lat: None,
            lon: None,
            description: None,
            chain: None,
            status: StationStatus::Matched {
                edge: 0,
                along_edge: 0.0,
                offset_m: 0.0,
                placed_by: PlacedBy::Anchor,
                piece: 0,
                along_m: 0.0,
            },
        };
        let matched = StaticMatch {
            key: String::new(),
            stations: [
                "fresh", "stale", "edge", "silent", "gone", "speed", "untimed",
            ]
            .map(station)
            .to_vec(),
            chains: Vec::new(),
            gaps: Vec::new(),
            edges: Vec::new(),
            conflicts: Vec::new(),
            shortcuts: Vec::new(),
            shortcuts_unrecovered: 0,
        };
        let now = 10_000;
        let mut document = Document::new("wsdot", "flow", now - 60);
        let mut add = |id: &str, observed_at: Option<i64>, level, speed_kph| {
            let mut reading = reading(id, "005", Direction::Northbound, 1.0, 47.0, -122.0);
            reading.observed_at = observed_at;
            reading.level = level;
            reading.speed_kph = speed_kph;
            document.readings.push(reading);
        };
        add("fresh", Some(now - 60), Some(FlowLevel::Heavy), None);
        add("stale", Some(now - 901), Some(FlowLevel::Heavy), None);
        add("edge", Some(now - 900), Some(FlowLevel::Moderate), None);
        add("silent", Some(now - 60), None, None);
        add("speed", Some(now - 60), Some(FlowLevel::Heavy), Some(88.0));
        add("untimed", None, Some(FlowLevel::FreeFlow), None);
        let (values, counts) = station_values(&matched, &document, now, &settings());
        assert_eq!(
            values,
            [
                HEAVY,
                StationValue::Silent,
                MODERATE,
                StationValue::Silent,
                StationValue::Silent,
                StationValue::Speed(88.0),
                FREE,
            ]
        );
        assert_eq!(
            counts,
            ValueCounts {
                level: 3,
                speed: 1,
                silent: 1,
                stale: 1,
                missing: 1
            }
        );
        // An untimed reading is as old as its document.
        document.fetched_at = now - 901;
        let (values, _) = station_values(&matched, &document, now, &settings());
        assert_eq!(values[6], StationValue::Silent);
    }

    fn shortcut(speed_kph: u8, base: &[(u64, u32, u8)]) -> ShortcutPlan {
        ShortcutPlan {
            shortcut: 99,
            length_m: base.iter().map(|&(_, length_m, _)| length_m).sum(),
            speed_kph,
            basis_kph: speed_kph,
            base: base
                .iter()
                .map(|&(edge, length_m, kph)| ShortcutBase {
                    edge,
                    length_m,
                    kph,
                })
                .collect(),
        }
    }

    #[test]
    fn a_shortcut_takes_the_harmonic_speed_of_its_edges() {
        // Three edges of 1 km at 100 km/h without live traffic: 36 s each.
        let plan = shortcut(100, &[(1, 1000, 100), (2, 1000, 100), (3, 1000, 100)]);
        // No edge has a live speed: unknown.
        assert_eq!(shortcut_speed(&plan, |_| None), None);
        // All three at 50 km/h (72 s each): 50 km/h, and half the shortcut's own speed.
        let all = shortcut_speed(&plan, |_| Some(72_000)).unwrap();
        assert_eq!(all.0.into_inner(), 50);
        assert_eq!(all.1.into_inner(), 32);
        // Only the middle edge is live, at 20 km/h (180 s): 3 km in 252 s is 42.9 km/h,
        // not the 73 km/h a plain average of speeds would give.
        let middle = shortcut_speed(&plan, |edge| (edge == 2).then_some(180_000)).unwrap();
        assert_eq!(middle.0.into_inner(), 43);
        // 1 + round(62 × (1 − 42.86 / 100)).
        assert_eq!(middle.1.into_inner(), 36);
        // All three at their own speed: no congestion, and not unknown.
        let free = shortcut_speed(&plan, |_| Some(36_000)).unwrap();
        assert_eq!((free.0.into_inner(), free.1.into_inner()), (100, 1));
    }

    #[test]
    fn a_shortcuts_congestion_is_against_its_own_speed_without_live_traffic() {
        // A default speed of 100 km/h and a free-flow speed of 80: the basis is 80.
        let mut plan = shortcut(100, &[(1, 1000, 80), (2, 1000, 80)]);
        plan.basis_kph = 80;
        // Both edges at 60 km/h (60 s each): three quarters of 80.
        let (speed, congestion) = shortcut_speed(&plan, |_| Some(60_000)).unwrap();
        assert_eq!((speed.into_inner(), congestion.into_inner()), (60, 17));
    }

    #[test]
    fn a_shortcut_is_never_faster_than_its_own_speed_or_slower_than_the_least() {
        // The edges are faster than the shortcut's own speed says.
        let plan = shortcut(80, &[(1, 1000, 100), (2, 1000, 100)]);
        let speed = shortcut_speed(&plan, |edge| (edge == 1).then_some(36_000)).unwrap();
        assert_eq!(speed.0.into_inner(), 80);
        assert_eq!(speed.1.into_inner(), 1);
        // A crawl is still a speed, not a closure (which a congestion of 63 would be).
        let crawl = shortcut_speed(&plan, |_| Some(100_000_000)).unwrap();
        assert_eq!(crawl.0.into_inner(), 2);
        assert_eq!(crawl.1.into_inner(), 61);
    }

    #[test]
    fn a_shortcut_over_a_partly_known_edge_takes_the_rest_at_the_edges_own_speed() {
        // A 1,000 m edge, heavy (50 km/h) over its first 600 m and unknown beyond.
        let edge = plan(1000, &[(0.0, 600.0, 0, None)]);
        let record = edge_record(&edge, &[StationValue::Level(FlowLevel::Heavy)], &settings());
        assert_eq!(record.kind, RecordKind::Level(2));
        // 600 m at 50 km/h is 43.2 s, and 400 m at 100 km/h is 14.4 s.
        assert_eq!(record.travel_ms, 57_600);
        // With a second edge of 1 km at 100 km/h (36 s): 2 km in 93.6 s is 76.9 km/h.
        let over = shortcut(100, &[(1, 1000, 100), (2, 1000, 100)]);
        let speed = shortcut_speed(&over, |id| (id == 1).then_some(record.travel_ms)).unwrap();
        assert_eq!(speed.0.into_inner(), 77);
        // An edge known over its whole length takes its one speed.
        let whole = plan(1000, &[(0.0, 1000.0, 0, None)]);
        let record = edge_record(
            &whole,
            &[StationValue::Level(FlowLevel::Heavy)],
            &settings(),
        );
        assert_eq!(record.travel_ms, 72_000);
    }
}
