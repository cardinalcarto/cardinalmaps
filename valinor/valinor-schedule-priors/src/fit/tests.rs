//! Stage 4's tests, on synthetic patterns with planted curves and depths.

use super::*;
use crate::matching::CellRecord;
use crate::placement::StopMethod;
use crate::times::HourTimes;

/// A tile near Seattle, and its curve region.
fn tile() -> TileId {
    TileId::try_new(792_230).expect("tile")
}

/// A planted weekly curve from Sunday 00:00: a weekday double peak (08:00 and 17:00), a weekend
/// hump at 14:00, 0 from 21:00 to 06:00, each period's worst hour 1.
fn planted() -> [f64; HOURS] {
    let raw: [f64; HOURS] = core::array::from_fn(|t| {
        let (day, h) = (t / 24, f64::from(u8::try_from(t % 24).expect("an hour")));
        if !(6.0..21.0).contains(&h) {
            return 0.0;
        }
        if day == 0 || day == 6 {
            (-0.5 * ((h - 14.0) / 3.0).powi(2)).exp()
        } else {
            (-0.5 * ((h - 8.0) / 1.3).powi(2)).exp() + (-0.5 * ((h - 17.0) / 1.6).powi(2)).exp()
        }
    });
    let mut top = [0.0f64; PERIODS];
    for t in 0..HOURS {
        top[period_index(t)] = top[period_index(t)].max(raw[t]);
    }
    core::array::from_fn(|t| {
        let v = raw[t] / top[period_index(t)];
        if v < 0.02 { 0.0 } else { v }
    })
}

const DEPTHS: [f64; PERIODS] = [0.3, 0.5, 0.15];

fn placed(pattern: u32, cells: &[(u8, &str, f64)]) -> PlacedPattern {
    PlacedPattern {
        pattern,
        agency_id: String::new(),
        from_stop_id: String::new(),
        to_stop_id: String::new(),
        interior_stops: 4,
        shape_id: "s".to_owned(),
        trips: 1,
        weekly_runs: 0.0,
        weekly_km: 0.0,
        stop_method: StopMethod::ShapeDist,
        from_m: 0.0,
        to_m: 0.0,
        from_offset_m: None,
        to_offset_m: None,
        survey_metres: Some(3_000.0),
        light_seconds: None,
        matched_metres: 3_000.0,
        default_seconds: 300.0,
        no_priors_seconds: 0.0,
        cells: cells
            .iter()
            .map(|&(district, class, seconds)| CellRecord {
                tile: tile().into_inner(),
                district,
                class: class.to_owned(),
                seconds,
                metres: 0.0,
            })
            .collect(),
        no_priors: Vec::new(),
    }
}

/// A pattern's times following the model at the survey's hours (Monday 00:00 first), with
/// `baseline` seconds in light traffic (dwell taken out), 15 s of dwell at each of its 4 interior
/// stops, and service at each `(hour of the day, weekdays only)`.
fn times(baseline: f64, hours_of_day: &[u8], weekends: bool) -> PlacedTimes {
    let curve = planted();
    let dwell = 60.0;
    let mut hours = Vec::new();
    for day in 0..7u8 {
        if day >= 5 && !weekends {
            continue;
        }
        for &h in hours_of_day {
            let monday = day * 24 + h;
            let t = usize::from(sunday_hour(monday));
            let x = baseline * (1.0 + DEPTHS[period_index(t)] * curve[t]);
            #[expect(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                reason = "test"
            )]
            let seconds = (x + dwell).round() as u32;
            hours.push(HourTimes {
                hour: monday,
                seconds,
                seconds_without_dwell: f64::from(seconds) - dwell,
                trip_dates: 52 * 2,
            });
        }
    }
    let fastest = hours.iter().map(|h| h.seconds).min().unwrap_or(0);
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "test"
    )]
    let light = (baseline + dwell).round() as u32;
    let peak = hours.iter().map(|h| h.seconds).max();
    PlacedTimes {
        pattern: 0,
        shape_id: "s".to_owned(),
        interior_stops: 4,
        trips: 1,
        fastest_seconds: fastest,
        dwell_seconds: dwell,
        dwell_capped: false,
        light_seconds: hours_of_day.contains(&22).then_some(light),
        peak_seconds: peak,
        // The light time is the model's at 22:00, where the planted curve is 0.
        light_hours: if hours_of_day.contains(&22) {
            (0..7u8)
                .filter(|&day| day < 5 || weekends)
                .map(|day| (day * 24 + 22, 52 * 2))
                .collect()
        } else {
            Vec::new()
        },
        varies: Some(true),
        hours,
    }
}

fn options(evidence: EvidenceUnit) -> FitOptions {
    FitOptions {
        evidence,
        ..FitOptions::design(15.0)
    }
}

fn input<'a>(placed: &'a PlacedPattern, times: &'a PlacedTimes) -> PatternInput<'a> {
    PatternInput {
        feed: 0,
        feed_sha256: "feed",
        window_weeks: 52.0,
        placed,
        times,
    }
}

/// A placement prepared as one not held out.
fn prep(input: &PatternInput<'_>, options: &FitOptions) -> Result<Prepared, LeftOut> {
    prepare(input, false, options)
}

/// The hold-out key of a placement on one primary-road cell of [`tile`].
fn place(district: u8, interior_stops: u32) -> HoldoutKey<'static> {
    HoldoutKey::Place {
        tile: tile(),
        district: DistrictIndex::try_new(district).expect("district"),
        class: RoadClass::Primary,
        interior_stops,
    }
}

/// A district of [`tile`] where a primary-road pattern with 4 interior stops (as the test
/// patterns have) isn't held out.
fn kept_district() -> u8 {
    (0..16)
        .find(|&d| !place(d, 4).is_held_out())
        .expect("a district")
}

/// A number of interior stops, a district of [`tile`] where a primary-road pattern with them is
/// held out, and one where it isn't.
fn held_and_kept() -> (u32, u8, u8) {
    (0..100)
        .find_map(|stops| {
            let held = (0..16).find(|&d| place(d, stops).is_held_out())?;
            let kept = (0..16).find(|&d| !place(d, stops).is_held_out())?;
            Some((stops, held, kept))
        })
        .expect("a held-out place")
}

#[test]
fn hours_turn_to_sunday_first() {
    assert_eq!(sunday_hour(0), 24);
    assert_eq!(sunday_hour(6 * 24), 0);
    assert_eq!(sunday_hour(167), 23);
}

#[test]
fn the_motorway_rule_keeps_one_side_or_neither() {
    let t = times(600.0, &[8, 12, 22], false);
    // 92% motorway: counts, credited to its motorway cells alone.
    let p = placed(1, &[(3, "motorway", 92.0), (4, "primary", 8.0)]);
    let prepared = prep(&input(&p, &t), &options(EvidenceUnit::TripKm)).expect("counts");
    assert_eq!(prepared.group, ClassGroup::Motorway);
    assert_eq!(prepared.cells.len(), 1);
    assert!((prepared.cells[0].share - 1.0).abs() < 1e-12);
    // Half and half: left out.
    let p = placed(1, &[(3, "motorway", 50.0), (4, "primary", 50.0)]);
    let left = prep(&input(&p, &t), &options(EvidenceUnit::TripKm)).expect_err("left out");
    assert_eq!(left.reason, LeftOutReason::MixedMotorway);
    // A cell that doesn't read, with time on it: left out.
    let p = placed(
        1,
        &[
            (3, "trunk", 50.0),
            (4, "local", 10.0),
            (5, "residential", 25.0),
        ],
    );
    let left = prep(&input(&p, &t), &options(EvidenceUnit::TripKm));
    assert_eq!(left.expect_err("bad").reason, LeftOutReason::BadCell);
    // With no time on it, it is skipped before it is read. Trunk is arterial: no motorway time
    // at all.
    for cells in [
        &[
            (3, "trunk", 50.0),
            (4, "local", 0.0),
            (5, "residential", 25.0),
        ][..],
        &[(3, "trunk", 50.0), (5, "residential", 25.0)],
    ] {
        let p = placed(1, cells);
        let prepared = prep(&input(&p, &t), &options(EvidenceUnit::TripKm)).expect("counts");
        assert_eq!(prepared.group, ClassGroup::Arterial);
        let shares: Vec<f64> = prepared.cells.iter().map(|c| c.share).collect();
        assert_eq!(shares.len(), 2);
        assert!((shares[0] - 2.0 / 3.0).abs() < 1e-12 && (shares[1] - 1.0 / 3.0).abs() < 1e-12);
    }
    // No time on edges taking priors.
    let p = placed(1, &[]);
    let left = prep(&input(&p, &t), &options(EvidenceUnit::TripKm)).expect_err("left out");
    assert_eq!(left.reason, LeftOutReason::NoPriorTime);
}

#[test]
fn dwell_evidence_and_flat_patterns() {
    let all_day: Vec<u8> = (6..23).collect();
    let t = times(600.0, &all_day, true);
    let p = placed(2, &[(3, "primary", 100.0)]);
    let trip = prep(&input(&p, &t), &options(EvidenceUnit::TripKm)).expect("counts");
    assert!(trip.all_day);
    // 4 interior stops at 15 s: 60 s out of every hour and of the light time.
    assert!((trip.dwell - 60.0).abs() < 1e-12);
    assert!((trip.light.expect("a light time") - 600.0).abs() < 1e-9);
    // 2 trips a week at each hour, 3 km.
    assert!((trip.hours[0].evidence - 6.0).abs() < 1e-12);
    assert!((trip.weekly_trip_km - 6.0 * 17.0 * 7.0).abs() < 1e-9);
    let pattern = prep(&input(&p, &t), &options(EvidenceUnit::PatternKm)).expect("counts");
    let total: f64 = pattern.hours.iter().map(|h| h.evidence).sum();
    assert!((total - 3.0).abs() < 1e-9);
    let distinct = prep(&input(&p, &t), &options(EvidenceUnit::PatternTimes)).expect("counts");
    let total: f64 = distinct.hours.iter().map(|h| h.evidence).sum();
    let count = t
        .hours
        .iter()
        .map(|h| h.seconds)
        .collect::<BTreeSet<_>>()
        .len();
    #[expect(clippy::cast_precision_loss, reason = "test")]
    let want = 3.0 * count as f64;
    assert!((total - want).abs() < 1e-9);
    // 30 s a stop: 120 s out.
    let more = FitOptions {
        dwell_per_stop_s: 30.0,
        ..options(EvidenceUnit::TripKm)
    };
    let p30 = prep(&input(&p, &t), &more).expect("counts");
    assert!((p30.hours[0].seconds - (trip.hours[0].seconds - 60.0)).abs() < 1e-9);
    // A peak-only pattern doesn't run most of the day.
    let peak = times(600.0, &[6, 7, 8, 15, 16, 17], false);
    assert!(
        !prep(&input(&p, &peak), &options(EvidenceUnit::TripKm))
            .expect("counts")
            .all_day
    );
    // Flat patterns are left out only under the check's rule.
    let mut flat = t.clone();
    flat.varies = Some(false);
    assert!(prep(&input(&p, &flat), &options(EvidenceUnit::TripKm)).is_ok());
    let no_weight = FitOptions {
        flat: FlatRule::NoWeight,
        ..options(EvidenceUnit::TripKm)
    };
    let left = prep(&input(&p, &flat), &no_weight).expect_err("left out");
    assert_eq!(left.reason, LeftOutReason::Flat);
}

#[test]
fn holding_out_is_deterministic_and_one_in_ten() {
    let held = (0..10_000u32)
        .filter(|&pattern| {
            HoldoutKey::Pattern {
                feed_sha256: "abc",
                pattern,
            }
            .is_held_out()
        })
        .count();
    assert!((900..1_100).contains(&held), "{held}");
    let mut places = 0;
    let mut held = 0;
    for class in [
        RoadClass::Primary,
        RoadClass::Secondary,
        RoadClass::Residential,
    ] {
        for district in 0..16 {
            for interior_stops in 0..60 {
                let key = HoldoutKey::Place {
                    tile: tile(),
                    district: DistrictIndex::try_new(district).expect("district"),
                    class,
                    interior_stops,
                };
                places += 1;
                held += usize::from(key.is_held_out());
                assert_eq!(key.is_held_out(), key.clone().is_held_out());
            }
        }
    }
    assert!(
        (places / 13..places / 8).contains(&held),
        "{held} of {places}"
    );
}

#[test]
fn a_timetable_in_two_feeds_is_held_out_of_both() {
    // One stretch in an agency's own feed and in a national one: different feeds, survey numbers,
    // and shape ids, the same roads and stops. On a held-out place, both are held out.
    let (stops, held, kept) = held_and_kept();
    let mut own = placed(3, &[(held, "primary", 80.0), (0, "secondary", 20.0)]);
    let mut national = placed(917, &[(held, "primary", 81.0), (0, "secondary", 19.0)]);
    national.shape_id = "n".to_owned();
    own.interior_stops = stops;
    national.interior_stops = stops;
    let t = times(600.0, &[8, 12, 22], false);
    let inputs = [
        input(&own, &t),
        PatternInput {
            feed: 1,
            feed_sha256: "national",
            ..input(&national, &t)
        },
    ];
    let held = held_out_patterns(&inputs);
    assert_eq!(held, BTreeSet::from([(0, 3), (1, 917)]));
    // On a place that isn't held out, neither is.
    for p in [&mut own, &mut national] {
        p.cells.retain(|c| c.class == "primary");
        p.cells[0].district = kept;
    }
    let inputs = [
        input(&own, &t),
        PatternInput {
            feed: 1,
            feed_sha256: "national",
            ..input(&national, &t)
        },
    ];
    assert!(held_out_patterns(&inputs).is_empty());
}

#[test]
fn a_survey_patterns_shapes_are_held_out_together_by_its_busiest() {
    let (stops, held, kept) = held_and_kept();
    // Shape "s" runs most of the trips, on a held-out place; shape "t" a few, on a kept one.
    let mut busy = placed(4, &[(held, "primary", 100.0)]);
    let mut quiet = placed(4, &[(kept, "primary", 100.0)]);
    quiet.shape_id = "t".to_owned();
    busy.interior_stops = stops;
    quiet.interior_stops = stops;
    let busy_times = times(600.0, &[7, 8, 9, 12, 22], false);
    let quiet_times = times(600.0, &[8], false);
    for order in [[0, 1], [1, 0]] {
        let all = [input(&busy, &busy_times), input(&quiet, &quiet_times)];
        let inputs = order.map(|i| all[i]);
        assert_eq!(held_out_patterns(&inputs), BTreeSet::from([(0, 4)]));
        let out = fit(&inputs, &options(EvidenceUnit::PatternKm));
        // Both placements are held out (here as no_curve, there being no curve to fit).
        assert!(
            out.left_out.iter().all(|l| l.held_out),
            "{:?}",
            out.left_out
        );
        assert_eq!(out.left_out.len(), 2);
    }
    // A placement on no readable cell is held out by its feed and number.
    let nowhere = placed(4, &[]);
    assert_eq!(
        HoldoutKey::of(&input(&nowhere, &busy_times)),
        HoldoutKey::Pattern {
            feed_sha256: "feed",
            pattern: 4
        }
    );
}

/// Patterns spread over the 16 districts of one tile: `all_day` running 06:00–22:00 every day,
/// `peak_only` weekday mornings and afternoons, with baselines from 300 s to about 1,000 s.
/// Even patterns are on primary roads, odd ones on secondary roads.
fn planted_run(all_day: u32, peak_only: u32) -> (Vec<PlacedPattern>, Vec<PlacedTimes>) {
    let mut placed_list = Vec::new();
    let mut times_list = Vec::new();
    let day: Vec<u8> = (6..23).collect();
    for i in 0..all_day + peak_only {
        let baseline = 300.0 + 23.0 * f64::from(i % 31);
        let class = if i % 2 == 0 { "primary" } else { "secondary" };
        let district = u8::try_from((i / 2) % 16).expect("a district");
        placed_list.push(placed(i, &[(district, class, 100.0)]));
        times_list.push(if i < all_day {
            times(baseline, &day, true)
        } else {
            times(baseline, &[6, 7, 8, 15, 16, 17], false)
        });
    }
    (placed_list, times_list)
}

fn inputs<'a>(placed: &'a [PlacedPattern], times: &'a [PlacedTimes]) -> Vec<PatternInput<'a>> {
    placed.iter().zip(times).map(|(p, t)| input(p, t)).collect()
}

#[test]
fn a_planted_curve_and_depths_are_recovered() {
    let (placed_list, times_list) = planted_run(80, 30);
    for unit in EvidenceUnit::ALL {
        let out = fit(&inputs(&placed_list, &times_list), &options(unit));
        let region = tile().curve_region();
        let key = (region, ClassGroup::Arterial);
        let curve = &out.region_curves[&key];
        assert!(curve.own);
        let planted = planted();
        for (t, (fitted, planted)) in curve.curve.iter().zip(&planted).enumerate() {
            // Rounding to whole seconds blurs the shoulders a little.
            assert!(
                (fitted - planted).abs() < 0.06,
                "{unit:?} hour {t}: {fitted} vs {planted}"
            );
        }
        // Night hours have no service: 0.
        assert!(curve.zeroed_hours.contains(&3));
        // Every curve's periods have a worst hour of 1 (or nothing above 0).
        for c in out.group_curves.values().chain(out.region_curves.values()) {
            let mut top = [0.0f64; PERIODS];
            for (t, &v) in c.curve.iter().enumerate() {
                top[period_index(t)] = top[period_index(t)].max(v);
            }
            assert!(
                top.iter()
                    .all(|m| m.to_bits() == 0.0f64.to_bits() || m.to_bits() == 1.0f64.to_bits()),
                "{top:?}"
            );
        }
        assert!(out.covered.contains_key(&key), "{unit:?}");
        for (class, fitted) in [
            (
                RoadClass::Primary,
                out.fits.tiles[&(tile(), RoadClass::Primary)],
            ),
            (
                RoadClass::Secondary,
                out.fits.tiles[&(tile(), RoadClass::Secondary)],
            ),
            (
                RoadClass::Primary,
                out.fits.regions[&(region, RoadClass::Primary)],
            ),
        ] {
            assert!((fitted.level - 1.0).abs() < 1e-15, "{class:?}");
            for (p, (depth, planted)) in fitted.depths.iter().zip(DEPTHS).enumerate() {
                assert!(
                    (depth - planted).abs() < 0.03,
                    "{unit:?} {class:?} period {p}: {:?}",
                    fitted.depths
                );
            }
        }
        // Peak-only patterns got the baseline that fits them: their own.
        for (p, b) in &out.used {
            let i = p.pattern;
            let truth = 300.0 + 23.0 * f64::from(i % 31);
            assert!(
                (b - truth).abs() / truth < 0.02,
                "pattern {i}: {b} vs {truth}"
            );
        }
        assert!(!out.held_out.is_empty());
        assert_eq!(out.used.len() + out.held_out.len(), 110);
    }
}

#[test]
fn too_few_patterns_borrow_or_have_no_curve() {
    // 20 patterns running all day: no curve anywhere, every pattern left out.
    let (placed_list, times_list) = planted_run(20, 5);
    let out = fit(
        &inputs(&placed_list, &times_list),
        &options(EvidenceUnit::TripKm),
    );
    assert!(out.group_curves.is_empty());
    assert!(out.used.is_empty());
    assert!(
        out.left_out
            .iter()
            .all(|l| l.reason == LeftOutReason::NoCurve)
    );
    assert!(out.covered.is_empty());
}

#[test]
fn the_week_shape_error_tests_only_the_shape() {
    let (placed_list, times_list) = planted_run(1, 0);
    let p = prep(
        &input(&placed_list[0], &times_list[0]),
        &options(EvidenceUnit::TripKm),
    )
    .expect("counts");
    let curve = planted();
    let exact = week_shape_error(&p, |_, hour| {
        let t = usize::from(hour);
        // Twice the truth: the scale is the pattern's own, so only the shape counts.
        2.0 * (1.0 + DEPTHS[period_index(t)] * curve[t])
    });
    assert!(exact.relative_rms().expect("scored") < 0.005);
    let flat = week_shape_error(&p, |_, _| 1.0);
    assert!(flat.relative_rms().expect("scored") > 0.05);
}

#[test]
fn pattern_kilometres_are_the_default_unit() {
    assert_eq!(EvidenceUnit::default(), EvidenceUnit::PatternKm);
}

/// The survey patterns among `0..n` of a run that aren't held out.
fn kept(inputs: &[PatternInput<'_>], n: u32) -> usize {
    let held = held_out_patterns(inputs);
    (0..n).filter(|&i| !held.contains(&(0, i))).count()
}

#[test]
fn a_pattern_with_its_own_light_time_keeps_it_as_its_baseline() {
    let (mut placed_list, mut times_list) = planted_run(80, 30);
    // Flat at 495 s (435 s once 60 s of dwell is out), weekdays 09:00–14:00 and 22:00: a light
    // time of its own, but 7 weekday hours, so it doesn't run most of the day.
    let mut flat = times(435.0, &[9, 10, 11, 12, 13, 14, 22], false);
    let light = flat.light_seconds.expect("a light time");
    assert_eq!(light, 495);
    for h in &mut flat.hours {
        h.seconds = light;
        h.seconds_without_dwell = f64::from(light) - 60.0;
    }
    flat.fastest_seconds = light;
    flat.peak_seconds = None;
    flat.varies = Some(false);
    let number = 1_000;
    let district = kept_district();
    placed_list.push(placed(number, &[(district, "primary", 100.0)]));
    times_list.push(flat);
    let all_day = kept(&inputs(&placed_list, &times_list), 80);
    for unit in EvidenceUnit::ALL {
        let out = fit(&inputs(&placed_list, &times_list), &options(unit));
        let (p, b) = out
            .used
            .iter()
            .find(|(p, _)| p.pattern == number)
            .expect("used");
        assert!(!p.all_day);
        // Its own light time, not one fitted to the curve (which would sit below it, and
        // invent congestion its timetable doesn't have).
        assert!((b - 435.0).abs() < 1e-9, "{unit:?}: {b}");
        // The curve is still fitted from the patterns running most of the day alone.
        let curve = &out.region_curves[&(tile().curve_region(), ClassGroup::Arterial)];
        assert_eq!(curve.curve_patterns, all_day);
        // Peak-only patterns, which have no light time, still get a fitted baseline.
        assert!(out.used.iter().any(|(p, _)| p.light.is_none()));
    }
}

/// [`planted_run`]'s patterns, each placed on a second shape too: two placements of one survey
/// pattern.
fn on_two_shapes(
    (placed_list, times_list): (Vec<PlacedPattern>, Vec<PlacedTimes>),
) -> (Vec<PlacedPattern>, Vec<PlacedTimes>) {
    let mut placed_out = Vec::new();
    let mut times_out = Vec::new();
    for (p, t) in placed_list.into_iter().zip(times_list) {
        for shape in ["s", "t"] {
            let mut p = p.clone();
            p.shape_id = shape.to_owned();
            placed_out.push(p);
            let mut t = t.clone();
            t.shape_id = shape.to_owned();
            times_out.push(t);
        }
    }
    (placed_out, times_out)
}

#[test]
fn the_curve_minimum_counts_survey_patterns_not_placements() {
    // 20 survey patterns running all day, each on two shapes: 40 placements, 20 patterns, under
    // the 30 a curve needs.
    let (placed_list, times_list) = on_two_shapes(planted_run(20, 0));
    let out = fit(
        &inputs(&placed_list, &times_list),
        &options(EvidenceUnit::PatternKm),
    );
    assert!(out.group_curves.is_empty());
    assert!(out.used.is_empty());
    assert!(
        out.left_out
            .iter()
            .all(|l| l.reason == LeftOutReason::NoCurve)
    );
}

#[test]
fn the_region_minimum_counts_survey_patterns_that_give_observations() {
    // 40 survey patterns running all day, each on two shapes: the fitted ones are enough for a
    // curve (30), and twice as many placements as patterns, so over 50 placements but under 50
    // patterns.
    let (placed_list, times_list) = on_two_shapes(planted_run(40, 0));
    let kept = kept(&inputs(&placed_list, &times_list), 40);
    assert!((CURVE_MIN_PATTERNS..50).contains(&kept), "{kept}");
    assert!(2 * kept >= 50, "{kept}");
    let out = fit(
        &inputs(&placed_list, &times_list),
        &options(EvidenceUnit::PatternKm),
    );
    let region = tile().curve_region();
    let key = (region, ClassGroup::Arterial);
    let curve = &out.region_curves[&key];
    assert_eq!((curve.patterns, curve.placements), (kept, 2 * kept));
    assert_eq!(
        (curve.curve_patterns, curve.curve_placements),
        (kept, 2 * kept)
    );
    assert!(!out.covered.contains_key(&key));
    assert_eq!(out.used.len(), 2 * kept);
    // The report's counts behind each unit are survey patterns too, as the minimums count them.
    let behind = |class| out.region_evidence[&(region, class)].patterns;
    assert_eq!(
        behind(RoadClass::Primary) + behind(RoadClass::Secondary),
        kept
    );
    let tile_behind = |class| out.tile_evidence[&(tile(), class)].patterns;
    assert_eq!(
        tile_behind(RoadClass::Primary) + tile_behind(RoadClass::Secondary),
        kept
    );
}

#[test]
fn a_pattern_on_two_shapes_counts_as_much_as_on_one() {
    // The same survey patterns, on one shape and on two with the trips shared out: the same
    // evidence everywhere, and the same values, in the units counted by pattern.
    let (placed_one, mut times_one) = planted_run(80, 30);
    let (placed_two, mut times_two) = on_two_shapes(planted_run(80, 30));
    // Each shape runs half the trips.
    for t in &mut times_two {
        for h in &mut t.hours {
            h.trip_dates /= 2;
        }
    }
    // And one pattern runs Wednesday 23:00 too, on shape "s" alone, with as many trips either
    // way: that hour's whole part is the shape's.
    let held = held_out_patterns(&inputs(&placed_one, &times_one));
    let late = (0..80u32)
        .find(|&i| !held.contains(&(0, i)))
        .expect("a kept pattern");
    let late = usize::try_from(late).expect("an index");
    let extra = HourTimes {
        hour: 2 * 24 + 23,
        ..times_two[2 * late].hours[0]
    };
    times_two[2 * late].hours.push(extra);
    times_one[late].hours.push(extra);
    let region = tile().curve_region();
    for unit in [EvidenceUnit::PatternKm, EvidenceUnit::PatternTimes] {
        let a = fit(&inputs(&placed_one, &times_one), &options(unit));
        let b = fit(&inputs(&placed_two, &times_two), &options(unit));
        for class in [RoadClass::Primary, RoadClass::Secondary] {
            let (x, y) = (
                &a.region_evidence[&(region, class)],
                &b.region_evidence[&(region, class)],
            );
            assert!(
                (x.evidence - y.evidence).abs() < 1e-9 * x.evidence,
                "{unit:?} {class:?}: {} vs {}",
                x.evidence,
                y.evidence
            );
            assert_eq!(x.patterns, y.patterns);
            for (d, e) in a.fits.regions[&(region, class)]
                .depths
                .iter()
                .zip(b.fits.regions[&(region, class)].depths)
            {
                assert!((d - e).abs() < 1e-6, "{unit:?} {class:?}: {d} vs {e}");
            }
        }
        let key = (region, ClassGroup::Arterial);
        let (ca, cb) = (&a.region_curves[&key], &b.region_curves[&key]);
        assert!((ca.evidence - cb.evidence).abs() < 1e-9 * ca.evidence);
        // A survey pattern's placements' parts of its length add up to its length.
        let mut lengths: BTreeMap<u32, f64> = BTreeMap::new();
        for (p, _) in &b.used {
            *lengths.entry(p.pattern).or_default() += p.pattern_km;
        }
        assert!(
            lengths.values().all(|&km| (km - 3.0).abs() < 1e-9),
            "{lengths:?}"
        );
    }
}

#[test]
fn a_survey_patterns_evidence_is_split_by_trips_at_each_hour() {
    // One survey pattern on two shapes, on weekdays: "s" at 08:00 and 12:00 (3 and 1
    // trip-dates), "t" at 08:00 only (1). Ten hours of the week in all.
    let p = placed(7, &[(5, "primary", 100.0)]);
    let mut q = p.clone();
    q.shape_id = "t".to_owned();
    let mut s_times = times(600.0, &[8, 12], false);
    let mut t_times = times(600.0, &[8], false);
    for h in &mut s_times.hours {
        h.trip_dates = if h.hour % 24 == 8 { 3 } else { 1 };
    }
    for h in &mut t_times.hours {
        h.trip_dates = 1;
    }
    t_times.shape_id = "t".to_owned();
    let prepared_of = |unit| {
        let mut prepared = vec![
            prep(&input(&p, &s_times), &options(unit)).expect("counts"),
            prep(&input(&q, &t_times), &options(unit)).expect("counts"),
        ];
        split_survey_patterns(&mut prepared, unit);
        prepared
    };
    let prepared = prepared_of(EvidenceUnit::PatternKm);
    // 3 km over 10 hours of the week (two hours a weekday), 0.3 km an hour: at 08:00 shared
    // 3:1, at 12:00 all "s"'s.
    let at = |p: &Prepared, hour_of_day: u8| {
        p.hours
            .iter()
            .find(|h| h.hour == sunday_hour(hour_of_day))
            .map(|h| h.evidence)
    };
    assert!((at(&prepared[0], 8).expect("08:00") - 0.3 * 0.75).abs() < 1e-12);
    assert!((at(&prepared[1], 8).expect("08:00") - 0.3 * 0.25).abs() < 1e-12);
    assert!((at(&prepared[0], 12).expect("12:00") - 0.3).abs() < 1e-12);
    let total: f64 = prepared
        .iter()
        .flat_map(|p| &p.hours)
        .map(|h| h.evidence)
        .sum();
    assert!((total - 3.0).abs() < 1e-12, "{total}");
    let parts: f64 = prepared.iter().map(|p| p.pattern_km).sum();
    assert!((parts - 3.0).abs() < 1e-12, "{parts}");
    // Trip-kilometres aren't split (the shapes already share out the trips), but the parts of
    // the length are.
    let trip = prepared_of(EvidenceUnit::TripKm);
    let alone = prep(&input(&p, &s_times), &options(EvidenceUnit::TripKm)).expect("counts");
    assert_eq!(trip[0].hours, alone.hours);
    let parts: f64 = trip.iter().map(|p| p.pattern_km).sum();
    assert!((parts - 3.0).abs() < 1e-12, "{parts}");
}

#[test]
fn a_pattern_giving_no_observation_is_left_out() {
    let (mut placed_list, mut times_list) = planted_run(80, 30);
    // A pattern with a light time of its own (so a baseline) in a feed whose window is 0 weeks:
    // in trip-kilometres it has no evidence at any hour.
    let number = 3_000;
    let district = kept_district();
    placed_list.push(placed(number, &[(district, "primary", 100.0)]));
    times_list.push(times(500.0, &(6..23).collect::<Vec<_>>(), true));
    let mut all = inputs(&placed_list, &times_list);
    let last = all.last_mut().expect("the pattern");
    last.feed = 1;
    last.feed_sha256 = "empty-window";
    last.window_weeks = 0.0;
    let out = fit(&all, &options(EvidenceUnit::TripKm));
    assert!(out.used.iter().all(|(p, _)| p.pattern != number));
    let left = out
        .left_out
        .iter()
        .find(|l| l.pattern == number)
        .expect("left out");
    assert_eq!(left.reason, LeftOutReason::NoEvidence);
}

#[test]
fn a_period_whose_worst_hour_is_quiet_is_scaled_back_to_1() {
    let mut curve = planted();
    let before = curve;
    // Service everywhere but every weekday's 17:00, the afternoon's worst hour.
    let five = |t: usize| (1..=5).contains(&(t / 24)) && t % 24 == 17;
    let service: [f64; HOURS] = core::array::from_fn(|t| if five(t) { 0.0 } else { 10.0 });
    let (zeroed, top) = zero_quiet_hours(&mut curve, &service);
    assert_eq!(zeroed.len(), 5);
    let pm = period_index(3 * 24 + 17);
    // The afternoon's worst hour left was below 1; scaled back, it is 1.
    assert!(top[pm] < 1.0 && top[pm] > 0.5, "{top:?}");
    let mut worst = [0.0f64; PERIODS];
    for (t, &v) in curve.iter().enumerate() {
        worst[period_index(t)] = worst[period_index(t)].max(v);
    }
    assert_eq!(worst.map(f64::to_bits), [1.0f64.to_bits(); PERIODS]);
    for t in 0..HOURS {
        if five(t) {
            assert_eq!(curve[t].to_bits(), 0.0f64.to_bits());
        } else if period_index(t) == pm {
            assert!((curve[t] - before[t] / top[pm]).abs() < 1e-12);
        } else {
            // The other periods are untouched.
            assert_eq!(curve[t].to_bits(), before[t].to_bits());
        }
    }
    // A borrowed curve keeps depth × curve at the hours it keeps.
    let global = GroupCurve {
        curve: before.to_vec(),
        own: true,
        patterns: 0,
        curve_patterns: 0,
        placements: 0,
        curve_placements: 0,
        zeroed_hours: Vec::new(),
        depths: DEPTHS,
        evidence: 0.0,
    };
    let quiet = placed(1, &[(5, "primary", 100.0)]);
    let busy_hours: Vec<u8> = (0..24).filter(|&h| h != 17).collect();
    let t = times(600.0, &busy_hours, true);
    let p = prep(&input(&quiet, &t), &options(EvidenceUnit::PatternKm)).expect("counts");
    let region = borrowed(&global, &[&p]);
    let wednesday = 3 * 24 + 16;
    assert!(
        (region.depths[pm] * region.curve[wednesday] - DEPTHS[pm] * before[wednesday]).abs()
            < 1e-12
    );
    assert!((region.depths[pm] - DEPTHS[pm] * top[pm]).abs() < 1e-12);
}

#[test]
fn a_light_time_taken_in_congested_hours_can_be_divided_by_the_curve() {
    let (mut placed_list, mut times_list) = planted_run(80, 30);
    // A pattern on the model with a 600 s baseline, running weekdays 09:00–13:00 only: its light
    // time is its 09:00 time, where the planted curve is well above 0 (the morning peak's
    // shoulder).
    let mut midday = times(600.0, &[9, 10, 11, 12, 13], false);
    let at_nine = midday
        .hours
        .iter()
        .find(|h| h.hour == 9)
        .expect("Monday 09:00")
        .seconds;
    midday.light_seconds = Some(at_nine);
    midday.light_hours = (0..5u8).map(|day| (day * 24 + 9, 52 * 2)).collect();
    let number = 2_000;
    let district = kept_district();
    placed_list.push(placed(number, &[(district, "primary", 100.0)]));
    times_list.push(midday);
    let inputs = inputs(&placed_list, &times_list);
    let light = fit(
        &inputs,
        &FitOptions {
            baseline: BaselineRule::Light,
            ..options(EvidenceUnit::PatternKm)
        },
    );
    // The design's rule.
    let over = fit(&inputs, &options(EvidenceUnit::PatternKm));
    let baseline_of = |out: &FitOutput, n: u32| {
        out.used
            .iter()
            .find(|(p, _)| p.pattern == n)
            .map(|&(_, b)| b)
            .expect("used")
    };
    let key = (tile().curve_region(), ClassGroup::Arterial);
    // Pass 1 is the same either way: the same curve and pooled depths.
    assert_eq!(light.region_curves[&key], over.region_curves[&key]);
    // Used as it is, its light time holds the 09:00 congestion.
    let own = f64::from(at_nine) - 60.0;
    assert!((baseline_of(&light, number) - own).abs() < 1e-9);
    // Divided by 1 + D × curve at 09:00 (Sunday-first hours 33, 57, ...: weekday mornings).
    let region = &over.region_curves[&key];
    let t = usize::from(sunday_hour(9));
    let want = own / (1.0 + region.depths[period_index(t)] * region.curve[t]);
    assert!((baseline_of(&over, number) - want).abs() < 1e-9);
    // Which is about its planted 600 s, where its light time is far above it.
    assert!((want - 600.0).abs() / 600.0 < 0.03, "{want}");
    assert!(own > 600.0 * 1.15, "{own}");
    let p = &over
        .used
        .iter()
        .find(|(p, _)| p.pattern == number)
        .expect("used")
        .0;
    assert!(
        (light_curve_mean(p, &region.curve).expect("a light time") - region.curve[t]).abs() < 1e-12
    );
    // Patterns whose light time is at 22:00 (curve 0) keep it; patterns with none keep the
    // fitted baseline.
    for (p, b) in &over.used {
        if p.pattern != number {
            let default = light
                .used
                .iter()
                .find(|(q, _)| q.pattern == p.pattern)
                .map(|&(_, b)| b)
                .expect("used under the other rule too");
            assert!((b - default).abs() < 1e-9, "pattern {}", p.pattern);
        }
    }
}

#[test]
fn the_curve_k_sets_how_far_a_region_moves_from_the_run() {
    let (placed_list, times_list) = planted_run(80, 0);
    let prepared: Vec<Prepared> = inputs(&placed_list, &times_list)
        .iter()
        .map(|i| prep(i, &options(EvidenceUnit::PatternKm)).expect("counts"))
        .collect();
    let refs: Vec<&Prepared> = prepared.iter().collect();
    // A parent curve unlike the planted one (each period's worst hour 1, as curves are): weekday
    // peaks at 10:00 and 14:00, and a flat weekend.
    let parent: [f64; HOURS] = core::array::from_fn(|t| {
        let (day, h) = (t / 24, t % 24);
        match (day, h) {
            (1..=5, 10 | 14) | (0 | 6, 6..21) => 1.0,
            (1..=5, 9 | 11 | 13 | 15) => 0.5,
            _ => 0.0,
        }
    });
    let own = fit_group(&refs, None, 0.0).expect("a curve").curve;
    let none = fit_group(&refs, Some(&parent), 0.0).expect("a curve").curve;
    let all = fit_group(&refs, Some(&parent), 1e12)
        .expect("a curve")
        .curve;
    let near = |a: &[f64], b: &[f64]| a.iter().zip(b).all(|(x, y)| (x - y).abs() < 1e-6);
    // No borrowing: the region's own curve; borrowing without end: the parent's.
    assert!(near(&none, &own));
    assert!(near(&all, &parent));
    // The default sits between.
    let default = fit_group(&refs, Some(&parent), FIT_K_CURVE_HOUR_KM)
        .expect("a curve")
        .curve;
    assert!(!near(&default, &own) && !near(&default, &parent));
}
