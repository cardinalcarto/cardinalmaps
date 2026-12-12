//! Auto costing with `valinor_control_delays` and a speed profile whose regions carry control
//! delays (see "Control delays" in [`crate::speed_profile`]), on every transition in the Andorra
//! fixture tiles: a region carrying exactly the compiled-in table costs every transition exactly
//! what no profile (or a profile without the section) costs; inside a region with its own table,
//! controlled transitions take the region's delays, in both modes and both search directions,
//! times any control scales; across the taper they take the default's and the region's blended
//! by the node's weight; and uncontrolled transitions are untouched.

use std::sync::Arc;

use serde_json::{Value, json};
use valhalla_graphtile::graph_tile::GraphTile;
use valhalla_graphtile::tile_provider::GraphTileProvider;
use valhalla_proto::Costing as CostingProto;
use valhalla_proto::costing::Type as CostingType;

use valinor_trace_report::{
    ClassGroup, Control, CurveRegion, HourOfWeek, Movement, Period, TileId,
};

use crate::control_delay::{
    self, CONTROL_DELAYS, ControlDelayMode, ControlDelays, ControlledMovement, DelaySlot,
};
use crate::control_scales::ControlScales;
use crate::control_scales_tests::{
    TIMES, Transition, build_id, costs, listed, provider, scales_json, transitions,
};
use crate::costing_options::parse_costing;
use crate::json::JsonValue;
use crate::speed_profile::{
    CONTROL_DELAY_GROUPS, CONTROL_DELAY_SLOTS, ControlMultipliers, Curve, FORMAT, Grid,
    PeriodValues, Row, Values,
};
use crate::{AnyCosting, SpeedProfile};

const MODES: [(&str, ControlDelayMode); 2] = [
    (
        r#"{"valinor_control_delays": "by_movement"}"#,
        ControlDelayMode::ByMovement,
    ),
    (
        r#"{"valinor_control_delays": "straight_through"}"#,
        ControlDelayMode::StraightThrough,
    ),
];

fn auto(
    json: &str,
    profile: Option<&Arc<SpeedProfile>>,
    scales: Option<&Arc<ControlScales>>,
) -> AnyCosting {
    let doc = JsonValue::parse(json.as_bytes()).expect("json");
    let mut proto = CostingProto::default();
    parse_costing(
        &doc,
        "",
        &mut proto,
        &mut Vec::new(),
        Some(CostingType::Auto),
    )
    .expect("options");
    AnyCosting::with_speed_profile(&proto, profile)
        .expect("costing")
        .with_control_scales(scales)
}

/// A table's delays as a file's `control_delays`, each mapped by `f`, written as the shortest
/// decimal of the `f32` (as a converter prints them).
fn delays_json(table: &ControlDelays, f: impl Fn(f32) -> f32) -> Value {
    let mut out = serde_json::Map::new();
    for (slot, s) in CONTROL_DELAY_SLOTS.iter().zip(&table.slots) {
        let v = [
            s.signal[0][0],
            s.signal[0][1],
            s.signal[0][2],
            s.signal[1][0],
            s.signal[1][1],
            s.signal[1][2],
            s.signal[2][0],
            s.signal[2][1],
            s.signal[2][2],
            s.stop_sign[0][0],
            s.stop_sign[0][1],
            s.stop_sign[1][0],
            s.stop_sign[1][1],
        ];
        let groups: serde_json::Map<String, Value> = CONTROL_DELAY_GROUPS
            .iter()
            .zip(v)
            .map(|(g, x)| {
                let x: f64 = f(x).to_string().parse().expect("a number");
                ((*g).to_owned(), json!(x))
            })
            .collect();
        out.insert((*slot).to_owned(), Value::Object(groups));
    }
    Value::Object(out)
}

/// A version 2 profile over a rectangle that keeps every row at its default, with `delays` as
/// its control delays (if any).
fn profile(bounds: [f64; 4], taper_m: f64, delays: Option<Value>) -> Arc<SpeedProfile> {
    let [west, south, east, north] = bounds;
    let mut region = json!({
        "name": "test",
        "area": {"type": "Polygon", "coordinates": [[
            [west, south], [east, south], [east, north], [west, north], [west, south]
        ]]},
        "taper_m": taper_m,
        "classes": {},
        "keep_default": Row::ALL.iter().map(|r| r.name()).collect::<Vec<_>>(),
    });
    if let Some(d) = delays {
        region["control_delays"] = d;
    }
    let v = json!({"format": FORMAT, "version": 2, "regions": [region]});
    Arc::new(SpeedProfile::from_json(&v.to_string()).expect("valid profile"))
}

/// All of Andorra, and more.
const ANDORRA: [f64; 4] = [0.0, 41.0, 3.0, 44.0];

/// A transition's node position (its approach's end node).
fn node_at(p: &impl GraphTileProvider, t: &Transition) -> (f64, f64) {
    let tile = p.get_handle_for_tile_containing(t.out_id).expect("tile");
    let node = tile.get_node(t.approach.end_node_id()).expect("node");
    let c = node.coordinate_f64(tile.header().sw_corner());
    (c.x, c.y)
}

/// The delay a mode charges a movement at a time from a table.
fn delay(
    table: &ControlDelays,
    mode: ControlDelayMode,
    at: Option<u32>,
    m: ControlledMovement,
) -> f32 {
    mode.delay(table, DelaySlot::of_seconds_of_week(at), m)
}

#[test]
fn the_compiled_table_in_a_file_costs_the_same_as_no_section() {
    let p = provider();
    let all = transitions(&p);
    let build = build_id(&p);
    let scales = Arc::new(
        ControlScales::from_json(&scales_json(&listed(&all, None), build)).expect("scales"),
    );
    let same = profile(ANDORRA, 15_000.0, Some(delays_json(&CONTROL_DELAYS, |x| x)));
    assert!(same.has_control_delays());
    let without = profile(ANDORRA, 15_000.0, None);
    let mut controlled = 0u32;
    for (json, _) in MODES
        .iter()
        .copied()
        .chain([("{}", ControlDelayMode::ByMovement)])
    {
        for s in [None, Some(&scales)] {
            let none = auto(json, None, s);
            let plain = auto(json, Some(&without), s);
            let with = auto(json, Some(&same), s);
            for t in &all {
                for at in TIMES {
                    let a = costs(&none, &p, t, at);
                    for c in [costs(&plain, &p, t, at), costs(&with, &p, t, at)] {
                        assert_eq!(
                            c.forward, a.forward,
                            "{} -> {} at {at:?}",
                            t.in_id, t.out_id
                        );
                        assert_eq!(
                            c.reverse, a.reverse,
                            "{} -> {} at {at:?}",
                            t.in_id, t.out_id
                        );
                    }
                }
                controlled += u32::from(t.classified.is_some());
            }
        }
    }
    assert!(
        controlled > 1000,
        "only {controlled} controlled transitions"
    );
}

#[test]
#[expect(
    clippy::many_single_char_names,
    reason = "costs and delays, short as in the other control-delay tests"
)]
fn a_region_s_own_table_replaces_the_default_in_both_modes_and_directions() {
    let tiles = provider();
    let all = transitions(&tiles);
    let build = build_id(&tiles);
    let scales = Arc::new(
        ControlScales::from_json(&scales_json(&listed(&all, None), build)).expect("scales"),
    );
    // Every delay doubled, plus a second: no cell keeps the default's value.
    let own = |x: f32| 2.0 * x + 1.0;
    let file = profile(ANDORRA, 0.0, Some(delays_json(&CONTROL_DELAYS, own)));
    let (region_table, w) = file.control_delays(1.5, 42.5).expect("inside");
    assert!((w - 1.0).abs() < f32::EPSILON);
    let mut checked = 0u32;
    for (json, mode) in MODES {
        for s in [None, Some(&scales)] {
            let default = auto(json, None, s);
            let regional = auto(json, Some(&file), s);
            for t in &all {
                for at in TIMES {
                    let (d, r) = (
                        costs(&default, &tiles, t, at),
                        costs(&regional, &tiles, t, at),
                    );
                    let Some(m) = t.classified else {
                        assert_eq!(r.forward, d.forward);
                        assert_eq!(r.reverse, d.reverse);
                        continue;
                    };
                    // With scales, both tables' delays are multiplied by the approach's scale.
                    let (dd, rd) = (
                        delay(&CONTROL_DELAYS, mode, at, m),
                        delay(region_table, mode, at, m),
                    );
                    let k = s.map_or(1.0, |s| s.scale(&t.approach, at));
                    let more = k * (rd - dd);
                    for (dir, a, b) in [
                        ("forward", d.forward, r.forward),
                        ("reverse", d.reverse, r.reverse),
                    ] {
                        assert!(
                            (b.secs - a.secs - more).abs() < 1e-3
                                && (b.cost - a.cost - more).abs() < 1e-3,
                            "{} -> {} ({dir}, {mode:?}, at {at:?}): {b:?} against {a:?}, {more} s more",
                            t.in_id,
                            t.out_id
                        );
                    }
                    checked += 1;
                }
            }
        }
    }
    assert!(checked > 1000, "only {checked} checked");
}

#[test]
fn across_the_taper_delays_blend_by_the_node_s_weight() {
    let tiles = provider();
    let all = transitions(&tiles);
    // A region over the fixture's eastern part, with a taper reaching most of the rest.
    let file = profile(
        [1.53, 41.0, 3.0, 44.0],
        2_000.0,
        Some(delays_json(&CONTROL_DELAYS, |x| 2.0 * x + 1.0)),
    );
    let (region_table, _) = file.control_delays(2.0, 42.5).expect("inside");
    let (mut inside, mut tapered, mut outside) = (0u32, 0u32, 0u32);
    for (json, mode) in MODES {
        let default = auto(json, None, None);
        let regional = auto(json, Some(&file), None);
        for t in all.iter().filter(|t| t.classified.is_some()) {
            let Some(m) = t.classified else { continue };
            let (lon, lat) = node_at(&tiles, t);
            let w = file.control_delays(lon, lat).map_or(0.0, |(_, w)| w);
            match w {
                1.0 => inside += 1,
                0.0 => outside += 1,
                _ => tapered += 1,
            }
            for at in TIMES {
                let (d, r) = (
                    costs(&default, &tiles, t, at),
                    costs(&regional, &tiles, t, at),
                );
                let (dd, rd) = (
                    delay(&CONTROL_DELAYS, mode, at, m),
                    delay(region_table, mode, at, m),
                );
                let more = w * (rd - dd);
                assert!(
                    (r.forward.secs - d.forward.secs - more).abs() < 1e-3
                        && (r.reverse.secs - d.reverse.secs - more).abs() < 1e-3,
                    "{} -> {} at {lon}, {lat} (weight {w}): {:?} against {:?}",
                    t.in_id,
                    t.out_id,
                    r.forward,
                    d.forward
                );
            }
        }
    }
    assert!(
        inside > 50 && tapered > 50 && outside > 50,
        "{inside} inside, {tapered} in the taper, {outside} outside"
    );
}

/// A version 4 grid with the same control multipliers on every tile around Andorra (by
/// period: 2 on weekday mornings, 3 on weekday afternoons, 0.5 at weekends) for every control
/// and movement but stop signs' right turns, and a curve elsewhere (a grid must have one).
fn multiplier_grid() -> Grid {
    let mut b = Grid::builder();
    let far = CurveRegion::containing(-122.3, 47.6).expect("region");
    b.insert_curve(
        far,
        ClassGroup::Local,
        Curve::new(&[0.0; 168]).expect("curve"),
    )
    .expect("new");
    for &class in ClassGroup::Local.classes() {
        let flat = PeriodValues {
            weekday_am: 0.0,
            weekday_pm: 0.0,
            weekend: 0.0,
        };
        b.insert_region_values(far, class, Values::new(1.0, flat).expect("valid"))
            .expect("new");
    }
    let multipliers = ControlMultipliers::new(PeriodValues {
        weekday_am: 2.0,
        weekday_pm: 3.0,
        weekend: 0.5,
    })
    .expect("valid");
    for row in 0..12 {
        for column in 0..12 {
            let tile =
                TileId::containing(0.5 + 0.25 * f64::from(column), 41.5 + 0.25 * f64::from(row))
                    .expect("tile");
            for control in Control::ALL {
                for movement in Movement::ALL {
                    if (control, movement) != (Control::StopSign, Movement::Right) {
                        b.insert_control_multipliers(tile, control, movement, multipliers)
                            .expect("new");
                    }
                }
            }
        }
    }
    b.build().expect("valid")
}

/// The multiplier [`multiplier_grid`] gives a time.
fn multiplier_at(at: Option<u32>) -> f32 {
    match at.map(|s| HourOfWeek::of_seconds_of_week(s).period()) {
        None => 2.5,
        Some(Period::WeekdayAm) => 2.0,
        Some(Period::WeekdayPm) => 3.0,
        Some(Period::Weekend) => 0.5,
    }
}

#[test]
#[expect(
    clippy::many_single_char_names,
    reason = "costs and delays, short as in the other control-delay tests"
)]
fn grid_multipliers_scale_the_compiled_table_and_replace_a_region_s() {
    let tiles = provider();
    let all = transitions(&tiles);
    let build = build_id(&tiles);
    let scales = Arc::new(
        ControlScales::from_json(&scales_json(&listed(&all, None), build)).expect("scales"),
    );
    let published = "2026-11-29".parse().expect("a date");
    let grid = Arc::new(SpeedProfile::from_grid(
        published,
        None,
        None,
        multiplier_grid(),
    ));
    // The same grid beside a region with a table of its own: the grid's multipliers apply to
    // the compiled-in table where they apply, and the region's table where they don't.
    let region = profile(
        ANDORRA,
        0.0,
        Some(delays_json(&CONTROL_DELAYS, |x| 2.0 * x + 1.0)),
    );
    let mut v: Value = serde_json::from_str(&grid.to_json().expect("writes")).expect("json");
    let regions: Value = serde_json::from_str(&region.to_json().expect("writes")).expect("json");
    v["regions"] = regions["regions"].clone();
    let both = Arc::new(SpeedProfile::from_json(&v.to_string()).expect("valid"));
    let (region_table, _) = region.control_delays(1.5, 42.5).expect("inside");
    let (mut multiplied, mut regional) = (0u32, 0u32);
    for (json, mode) in MODES {
        for s in [None, Some(&scales)] {
            let default = auto(json, None, s);
            let with_grid = auto(json, Some(&grid), s);
            let with_both = auto(json, Some(&both), s);
            for t in &all {
                for at in TIMES {
                    let d = costs(&default, &tiles, t, at);
                    let (g, b) = (
                        costs(&with_grid, &tiles, t, at),
                        costs(&with_both, &tiles, t, at),
                    );
                    let Some(m) = t.classified else {
                        for c in [&g, &b] {
                            assert_eq!(c.forward, d.forward);
                            assert_eq!(c.reverse, d.reverse);
                        }
                        continue;
                    };
                    // The movement whose multiplier applies: straight on for every movement in
                    // `straight_through`; stop signs' right turns have none.
                    let unmultiplied = m.control == control_delay::Control::StopSign
                        && m.movement == control_delay::Movement::Right
                        && mode == ControlDelayMode::ByMovement;
                    let dd = delay(&CONTROL_DELAYS, mode, at, m);
                    let rd = delay(region_table, mode, at, m);
                    let (gd, bd) = if unmultiplied {
                        regional += 1;
                        (dd, rd)
                    } else {
                        multiplied += 1;
                        let x = (dd * multiplier_at(at)).min(300.0);
                        (x, x)
                    };
                    let k = s.map_or(1.0, |s| s.scale(&t.approach, at));
                    for (what, c, extra) in [("grid", &g, gd), ("both", &b, bd)] {
                        let more = k * (extra - dd);
                        for (dir, a, x) in [
                            ("forward", d.forward, c.forward),
                            ("reverse", d.reverse, c.reverse),
                        ] {
                            assert!(
                                (x.secs - a.secs - more).abs() < 1e-3
                                    && (x.cost - a.cost - more).abs() < 1e-3,
                                "{what}: {} -> {} ({dir}, {mode:?}, at {at:?}): {x:?} against \
                                 {a:?}, {more} s more",
                                t.in_id,
                                t.out_id
                            );
                        }
                    }
                }
            }
        }
    }
    assert!(
        multiplied > 1000 && regional > 10,
        "{multiplied} multiplied, {regional} by the region's table"
    );
}
