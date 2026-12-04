//! Transfer tables on real tiles: what they hold, and how a search reads them.

#![allow(clippy::all, clippy::pedantic)]

use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::Arc;

use valinor_router::tiles::TileSets;
use valinor_sif::AnyCosting;
use valinor_transit::{
    Clock, Direction, PairRule, Seconds, StopId, TransferArrival, TransferOutcome, TransferPair,
    TransferPairs, TransferRequest, TransferSearch, TransferSeed, TransferSink, WalkRules,
};

use super::review_tests::snaps_of;
use super::tile_tests::{costing_named, random_stops};
use crate::attachments::StopAttachments;
use crate::snap::StopSnaps;
use crate::table::{AccessSide, StopTables, TableRequest};
use crate::transfers::{Hop, TableTransfers, TableWalk, TransferTable, sorted_walks_from};

const TILES: [u64; 5] = [762_485, 762_486, 763_925, 763_926, 763_927];
const RADIUS: u32 = 900;

fn andorra() -> TileSets {
    let tiles = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../valhalla-graphtile/fixtures/andorra-tiles");
    TileSets::open(&[tiles]).expect("tiles")
}

fn threads(count: usize) -> NonZeroUsize {
    NonZeroUsize::new(count).expect("nonzero")
}

fn built(
    provider: &&TileSets,
    costing: &AnyCosting,
    snaps: &Arc<StopSnaps>,
    count: usize,
) -> TransferTable {
    TransferTable::build(provider, costing, snaps, RADIUS, threads(count), &|| false)
        .expect("build")
        .expect("not interrupted")
}

#[derive(Default)]
struct Sink(Vec<TransferArrival<TableWalk>>);

impl TransferSink<TableWalk> for Sink {
    fn reach(&mut self, arrival: TransferArrival<TableWalk>) {
        self.0.push(arrival);
    }
}

fn search(
    transfers: &mut TableTransfers,
    direction: Direction,
    seeds: &[TransferSeed],
    bound: i32,
) -> HashMap<u32, TransferArrival<TableWalk>> {
    let mut sink = Sink::default();
    transfers.begin_run(direction);
    let outcome = transfers
        .search(
            &TransferRequest {
                direction,
                seeds,
                upper_bound: Clock::new(bound),
                change_margin: TransferRequest::REPORT_ALL,
                rules: WalkRules::none(),
                interrupt: &|| false,
            },
            &mut sink,
        )
        .expect("search");
    assert_eq!(outcome, TransferOutcome::Completed);
    let mut best: HashMap<u32, TransferArrival<TableWalk>> = HashMap::new();
    for arrival in sink.0 {
        let keep = best
            .get(&arrival.stop.into_inner())
            .is_none_or(|known| arrival.clock < known.clock);
        if keep {
            best.insert(arrival.stop.into_inner(), arrival);
        }
    }
    best
}

fn seed(stop: u32, clock: i32) -> TransferSeed {
    TransferSeed {
        stop: StopId::new(stop),
        clock: Clock::new(clock),
    }
}

fn pairs(table: &TransferTable) -> Vec<(u32, u32, u32)> {
    let mut all = Vec::new();
    for from in 0..table.stop_count() as u32 {
        for (to, seconds) in table.walks_from(StopId::new(from)) {
            all.push((from, to.into_inner(), seconds));
        }
    }
    all
}

/// Entries are the seconds of Sif's preferred route, and that route can be rebuilt for a result.
#[test]
fn entries_are_the_sif_route_and_rebuild_to_the_same_leg() {
    let sets = andorra();
    let provider = &sets;
    for name in ["pedestrian", "bicycle"] {
        let costing = costing_named(name);
        let points = random_stops(&provider, &TILES, 120, 11);
        let snaps = snaps_of(&provider, &points);
        let table = built(&provider, &costing, &snaps, 1);
        let walks = pairs(&table);
        assert!(walks.len() > 100, "{name}: only {} walks", walks.len());
        assert_eq!(
            pairs(&built(&provider, &costing, &snaps, 3)),
            walks,
            "{name}"
        );

        let mut tables = StopTables::new(provider, costing.clone());
        tables.bind(Arc::clone(&snaps)).expect("bind");
        for &(from, to, seconds) in walks.iter().step_by(7) {
            assert_ne!(from, to, "{name}: a walk from a stop to itself");
            assert!(seconds <= RADIUS, "{name}: past the bound");
            let seeds = tables.stop_seeds(StopId::new(from)).expect("seeds");
            let found = tables
                .compute(
                    snaps.stop_count(),
                    &TableRequest {
                        side: AccessSide::Access,
                        seeds: &seeds,
                        max_seconds: RADIUS,
                        interrupt: &|| false,
                    },
                )
                .expect("compute")
                .expect("not interrupted");
            assert_eq!(
                found.cost(StopId::new(to)).map(|c| c.into_inner()),
                Some(seconds),
                "{name}: {from} to {to} rebuilt with a different time"
            );
            let leg = tables.leg(StopId::new(to)).expect("leg");
            assert_eq!(leg.secs.round() as u32, seconds, "{name}: leg seconds");
        }
    }
}

/// Forward and backward searches read one number per directed pair, and direction matters.
#[test]
fn forward_and_backward_agree_on_every_directed_pair() {
    let sets = andorra();
    let provider = &sets;
    let costing = costing_named("pedestrian");
    let points = random_stops(&provider, &TILES, 120, 13);
    let snaps = snaps_of(&provider, &points);
    let table = Arc::new(built(&provider, &costing, &snaps, 2));
    let mut transfers = TableTransfers::new(Arc::clone(&table));
    let mut asymmetric = 0;
    for from in 0..table.stop_count() as u32 {
        let forward = search(
            &mut transfers,
            Direction::Forward,
            &[seed(from, 100)],
            1 << 29,
        );
        for (&to, arrival) in &forward {
            let seconds = arrival.clock.seconds() - 100;
            assert_eq!(arrival.parent.from, StopId::new(from));
            assert_eq!(arrival.parent.to, StopId::new(to));
            let backward = search(
                &mut transfers,
                Direction::Backward,
                &[seed(to, -50)],
                1 << 29,
            );
            let mirrored = backward.get(&from).expect("the backward search finds it");
            assert_eq!(mirrored.clock.seconds() + 50, seconds, "{from} to {to}");
            assert_eq!(mirrored.parent.from, StopId::new(from), "real travel order");
            assert_eq!(mirrored.parent.to, StopId::new(to), "real travel order");
            if table.seconds(StopId::new(to), StopId::new(from)) != Some(seconds as u32) {
                asymmetric += 1;
            }
        }
    }
    assert!(asymmetric > 0, "no directed pair differs from its opposite");
}

#[test]
fn a_search_keeps_to_its_bound_and_limit_and_never_walks_to_a_seed_from_itself() {
    let sets = andorra();
    let provider = &sets;
    let costing = costing_named("pedestrian");
    let points = random_stops(&provider, &TILES, 120, 17);
    let snaps = snaps_of(&provider, &points);
    let table = Arc::new(built(&provider, &costing, &snaps, 1));
    let mut transfers = TableTransfers::new(table);

    let all = search(&mut transfers, Direction::Forward, &[seed(5, 0)], 1 << 29);
    assert!(!all.contains_key(&5), "a seed reached from itself");
    let farthest = all
        .values()
        .map(|a| a.clock.seconds())
        .max()
        .expect("some walk");

    let bounded = search(&mut transfers, Direction::Forward, &[seed(5, 0)], farthest);
    assert!(bounded.values().all(|a| a.clock.seconds() < farthest));
    assert!(
        bounded.len() < all.len(),
        "the exclusive bound removed nothing"
    );

    transfers.set_walk_limit(Some(farthest as u32 - 1));
    let limited = search(&mut transfers, Direction::Forward, &[seed(5, 0)], 1 << 29);
    assert_eq!(limited.len(), bounded.len());
    transfers.set_walk_limit(None);

    // Two seeds: each is still reached from the other, even if it arrives later than its clock.
    let (a, b) = all.iter().next().map(|(&b, _)| (5, b)).expect("a neighbor");
    let both = search(
        &mut transfers,
        Direction::Forward,
        &[seed(a, 0), seed(b, 0)],
        1 << 29,
    );
    assert!(both.contains_key(&a) || table_has_no_walk(&transfers, b, a));
    assert!(both.contains_key(&b));
}

fn table_has_no_walk(transfers: &TableTransfers, from: u32, to: u32) -> bool {
    transfers
        .table()
        .seconds(StopId::new(from), StopId::new(to))
        .is_none()
}

/// The walks of a full build, with each base stop's walk into a new stop replaced by what
/// that new stop's backward search finds, as `with_new_stops` gives them.
fn expected_with_new_stops(
    provider: &&TileSets,
    costing: &AnyCosting,
    all: &Arc<StopSnaps>,
    full: &TransferTable,
    new_stops: &[StopId],
) -> Vec<(u32, u32, u32)> {
    let is_new = |stop: u32| new_stops.iter().any(|new| new.into_inner() == stop);
    let mut tables = StopTables::new(*provider, costing.clone());
    tables.bind(Arc::clone(all)).expect("bind");
    let mut walks: Vec<(u32, u32, u32)> = pairs(full)
        .into_iter()
        .filter(|&(from, to, _)| is_new(from) || !is_new(to))
        .collect();
    for &stop in new_stops {
        let seeds = tables.stop_seeds(stop).expect("seeds");
        if seeds.is_empty() {
            continue;
        }
        assert!(
            tables
                .search(&TableRequest {
                    side: AccessSide::Egress,
                    seeds: &seeds,
                    max_seconds: RADIUS,
                    interrupt: &|| false,
                })
                .expect("search")
        );
        for hop in sorted_walks_from(&tables, stop) {
            if !is_new(hop.stop) {
                walks.push((hop.stop, stop.into_inner(), hop.seconds));
            }
        }
    }
    walks.sort_unstable();
    walks
}

/// Adding stops to a base table gives the walks of a full build, with walks into a new stop
/// from that new stop's backward search.
#[test]
fn adding_stops_matches_building_with_them() {
    let sets = andorra();
    let provider = &sets;
    let costing = costing_named("pedestrian");
    let points = random_stops(&provider, &TILES, 90, 19);
    let all = snaps_of(&provider, &points);
    let base = snaps_of(&provider, &points[..80]);
    let full = built(&provider, &costing, &all, 1);
    let new_stops: Vec<StopId> = (80..90).map(StopId::new).collect();
    let expected = expected_with_new_stops(&provider, &costing, &all, &full, &new_stops);
    let grown = built(&provider, &costing, &base, 1)
        .with_new_stops(&provider, &costing, &all, &new_stops, &|| false)
        .expect("grow")
        .expect("not interrupted");
    let sorted = |table: &TransferTable| {
        let mut walks = pairs(table);
        walks.sort_unstable();
        walks
    };
    assert_eq!(sorted(&grown), expected);
    assert_eq!(grown.stop_count(), 90);

    // The same, adding to a table that is memory-mapped.
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("table.bin");
    let key = [3; 32];
    let mut bytes = Vec::new();
    built(&provider, &costing, &base, 1)
        .write_flat(&mut bytes, &key)
        .expect("write");
    std::fs::write(&path, &bytes).expect("write");
    // SAFETY: this test owns the file and doesn't change it while mapped.
    let mapped = unsafe { TransferTable::map_flat(&path, &key) }.expect("maps");
    let grown_mapped = mapped
        .with_new_stops(&provider, &costing, &all, &new_stops, &|| false)
        .expect("grow")
        .expect("not interrupted");
    assert_eq!(grown_mapped, grown);
    assert_eq!(sorted(&grown_mapped), expected);
    assert_eq!(
        mapped.bytes(),
        0,
        "the mapped table's walks aren't on the heap"
    );
    assert!(grown_mapped.bytes() < full.bytes());
}

/// A walk into a new stop records that it came from a backward search,
/// and drawing it that way gives the walk's seconds; every other walk is forward.
#[test]
fn a_walk_into_a_new_stop_is_found_and_drawn_backward() {
    let sets = andorra();
    let provider = &sets;
    for name in ["pedestrian", "bicycle"] {
        let costing = costing_named(name);
        let points = random_stops(&provider, &TILES, 90, 41);
        let all = snaps_of(&provider, &points);
        let base = snaps_of(&provider, &points[..80]);
        let new_stops: Vec<StopId> = (80..90).map(StopId::new).collect();
        let grown = Arc::new(
            built(&provider, &costing, &base, 1)
                .with_new_stops(&provider, &costing, &all, &new_stops, &|| false)
                .expect("grow")
                .expect("not interrupted"),
        );
        let mut draw = StopTables::new(provider, costing.clone());
        draw.bind(Arc::clone(&all)).expect("bind");
        let mut drawn_backward = 0;
        let mut transfers = TableTransfers::new(Arc::clone(&grown));
        for from in 0..80_u32 {
            let reached = search(
                &mut transfers,
                Direction::Forward,
                &[seed(from, 0)],
                i32::MAX,
            );
            for (to, arrival) in reached {
                let walk = arrival.parent;
                assert_eq!(walk.from.into_inner(), from);
                if to < 80 {
                    assert_eq!(walk.search, AccessSide::Access, "{name}: {from}->{to}");
                    continue;
                }
                assert_eq!(walk.search, AccessSide::Egress, "{name}: {from}->{to}");
                let seeds = draw.stop_seeds(walk.to).expect("seeds");
                assert!(
                    draw.search_to_stop(
                        &TableRequest {
                            side: AccessSide::Egress,
                            seeds: &seeds,
                            max_seconds: RADIUS,
                            interrupt: &|| false,
                        },
                        walk.from,
                    )
                    .expect("draw")
                );
                let leg = draw.leg(walk.from).expect("drawn");
                assert_eq!(
                    leg.secs.round() as u32,
                    walk.seconds,
                    "{name}: {from}->{to}"
                );
                drawn_backward += 1;
            }
        }
        assert!(drawn_backward > 0, "{name}: no walk came into a new stop");
    }
}

/// A search at a limit reports exactly what a wider search reports with cost and seconds within
/// that limit's bound: a bound drops only routes too costly, and never changes the cheapest.
#[test]
fn a_tables_entries_are_a_wider_searchs_within_its_bound() {
    let sets = andorra();
    let provider = &sets;
    let mut limited_out = 0;
    for (name, mode) in [
        ("pedestrian", valinor_sif::TravelMode::Pedestrian),
        ("bicycle", valinor_sif::TravelMode::Bicycle),
    ] {
        let costing = costing_named(name);
        let points = random_stops(&provider, &TILES, 90, 43);
        let snaps = snaps_of(&provider, &points);
        let mut wide = StopTables::new(provider, costing.clone());
        wide.bind(Arc::clone(&snaps)).expect("bind");
        let mut narrow = StopTables::new(provider, costing.clone());
        narrow.bind(Arc::clone(&snaps)).expect("bind");
        let cost_of = |leg: &crate::table::AccessLeg| -> f32 {
            leg.edges
                .iter()
                .map(|e| e.transition.cost + e.traversal.cost)
                .sum()
        };
        for side in [AccessSide::Access, AccessSide::Egress] {
            for origin in (0..90_u32).step_by(7) {
                let stop = StopId::new(origin);
                let seeds = wide.stop_seeds(stop).expect("seeds");
                if seeds.is_empty() {
                    continue;
                }
                let run = |tables: &mut StopTables<&TileSets, AnyCosting>, limit: u32| {
                    assert!(
                        tables
                            .search(&TableRequest {
                                side,
                                seeds: &seeds,
                                max_seconds: limit,
                                interrupt: &|| false,
                            })
                            .expect("search")
                    );
                };
                run(&mut wide, 7200);
                let full: HashMap<StopId, (f32, f32)> = wide
                    .reached_stops()
                    .map(|(to, _)| {
                        let leg = wide.leg(to).expect("leg");
                        (to, (leg.secs, cost_of(&leg)))
                    })
                    .collect();
                for limit in [30_u32, 60, 120, 240, 480, 900, 1800, 3600] {
                    run(&mut narrow, limit);
                    let bound = limit as f32 * crate::table::cost_factor(mode, 0);
                    let got: HashMap<StopId, (f32, f32)> = narrow
                        .reached_stops()
                        .map(|(to, _)| {
                            let leg = narrow.leg(to).expect("leg");
                            (to, (leg.secs, cost_of(&leg)))
                        })
                        .collect();
                    for (to, &(secs, cost)) in &full {
                        // Float noise of the sum at the edge of the bound or limit can go either way.
                        if (cost - bound).abs() < 0.05 || (secs - limit as f32).abs() < 0.05 {
                            continue;
                        }
                        let should = cost <= bound && secs <= limit as f32;
                        assert_eq!(
                            got.contains_key(to),
                            should,
                            "{name} {side:?} from {origin} to {to:?} at {limit}: {secs}s, cost {cost}"
                        );
                        if should {
                            let (s, c) = got[to];
                            assert!(
                                (c - cost).abs() < 0.05 && (s - secs).abs() < 2.0,
                                "{name} {side:?} from {origin} to {to:?} at {limit}: \
                                 {s}s/{c} against {secs}s/{cost}"
                            );
                        } else {
                            limited_out += 1;
                        }
                    }
                }
            }
        }
    }
    assert!(
        limited_out > 0,
        "no limit changed anything, so this tested nothing"
    );
}

/// A search stopped at its target gives the target what the full search would.
#[test]
fn a_search_to_a_stop_finds_the_full_searchs_route() {
    let sets = andorra();
    let provider = &sets;
    for name in ["pedestrian", "bicycle"] {
        let costing = costing_named(name);
        let points = random_stops(&provider, &TILES, 90, 47);
        let snaps = snaps_of(&provider, &points);
        let mut full = StopTables::new(provider, costing.clone());
        full.bind(Arc::clone(&snaps)).expect("bind");
        let mut draw = StopTables::new(provider, costing.clone());
        draw.bind(Arc::clone(&snaps)).expect("bind");
        let mut checked = 0;
        for side in [AccessSide::Access, AccessSide::Egress] {
            for origin in (0..90_u32).step_by(3) {
                let seeds = full.stop_seeds(StopId::new(origin)).expect("seeds");
                if seeds.is_empty() {
                    continue;
                }
                let request = TableRequest {
                    side,
                    seeds: &seeds,
                    max_seconds: RADIUS,
                    interrupt: &|| false,
                };
                assert!(full.search(&request).expect("search"));
                let reached: Vec<StopId> = full.reached_stops().map(|(to, _)| to).collect();
                for to in reached {
                    assert!(draw.search_to_stop(&request, to).expect("draw"));
                    let drawn = draw.leg(to).expect("drawn");
                    let tabled = full.leg(to).expect("tabled");
                    assert_eq!(
                        drawn.edges, tabled.edges,
                        "{name} {side:?} {origin}->{to:?}"
                    );
                    checked += 1;
                }
            }
        }
        assert!(checked > 50, "{name}: only {checked} draws");
    }
}

#[test]
fn an_interrupted_build_stops() {
    let sets = andorra();
    let provider = &sets;
    let costing = costing_named("pedestrian");
    let points = random_stops(&provider, &TILES, 20, 23);
    let snaps = snaps_of(&provider, &points);
    let outcome = TransferTable::build(&provider, &costing, &snaps, RADIUS, threads(1), &|| true)
        .expect("build");
    assert!(outcome.is_none());
}

/// The allocation-free read finds what the table does, stop by stop, in either direction.
#[test]
fn reading_what_a_search_reached_matches_the_full_table() {
    let sets = andorra();
    let provider = &sets;
    let costing = costing_named("pedestrian");
    let points = random_stops(&provider, &TILES, 120, 29);
    let snaps = snaps_of(&provider, &points);
    let mut tables = StopTables::new(provider, costing.clone());
    tables.bind(Arc::clone(&snaps)).expect("bind");
    for from in 0..snaps.stop_count() as u32 {
        let seeds = tables.stop_seeds(StopId::new(from)).expect("seeds");
        if seeds.is_empty() {
            continue;
        }
        for side in [AccessSide::Access, AccessSide::Egress] {
            let request = TableRequest {
                side,
                seeds: &seeds,
                max_seconds: RADIUS,
                interrupt: &|| false,
            };
            let table = tables
                .compute(snaps.stop_count(), &request)
                .expect("compute")
                .expect("not interrupted");
            let expected: Vec<(u32, u32)> = (0..snaps.stop_count() as u32)
                .filter_map(|to| {
                    table
                        .cost(StopId::new(to))
                        .map(|cost| (to, cost.into_inner()))
                })
                .collect();
            assert!(tables.search(&request).expect("search"));
            let mut reached: Vec<(u32, u32)> = tables
                .reached_stops()
                .map(|(stop, cost)| (stop.into_inner(), cost.into_inner()))
                .collect();
            reached.sort_unstable();
            assert_eq!(reached, expected, "stop {from}, {side:?}");
        }
    }
}

/// Shared attachments and forgetting tiles between searches change no walk.
#[test]
fn shared_attachments_and_forgotten_tiles_change_no_walk() {
    let sets = andorra();
    let provider = &sets;
    for name in ["pedestrian", "bicycle"] {
        let costing = costing_named(name);
        let points = random_stops(&provider, &TILES, 120, 31);
        let snaps = snaps_of(&provider, &points);
        let expected = pairs(&built(&provider, &costing, &snaps, 2));
        let attachments = Arc::new(
            StopAttachments::new(provider, costing.clone(), Arc::clone(&snaps)).expect("attach"),
        );
        let mut tables = StopTables::new(provider, costing.clone());
        tables.bind_shared(Arc::clone(&attachments));
        let mut found = Vec::new();
        for from in 0..snaps.stop_count() as u32 {
            // A build forgets tiles between batches, so check every search survives it.
            tables.forget_tiles();
            let from_id = StopId::new(from);
            let seeds = tables.stop_seeds(from_id).expect("seeds");
            if seeds.is_empty() {
                continue;
            }
            let ran = tables
                .search(&TableRequest {
                    side: AccessSide::Access,
                    seeds: &seeds,
                    max_seconds: RADIUS,
                    interrupt: &|| false,
                })
                .expect("search");
            assert!(ran);
            for Hop { stop, seconds } in sorted_walks_from(&tables, from_id) {
                found.push((from, stop, seconds));
            }
        }
        assert_eq!(found, expected, "{name}");
    }
}

/// A table loaded from sorted walks is the built table, in every field.
#[test]
fn a_table_from_sorted_walks_equals_the_built_table() {
    let sets = andorra();
    let provider = &sets;
    let costing = costing_named("pedestrian");
    let points = random_stops(&provider, &TILES, 90, 37);
    let snaps = snaps_of(&provider, &points);
    let built = built(&provider, &costing, &snaps, 2);
    let walks: Vec<(u32, Hop)> = pairs(&built)
        .into_iter()
        .map(|(from, stop, seconds)| (from, Hop { stop, seconds }))
        .collect();
    let loaded =
        TransferTable::from_sorted_walks(built.stop_count(), RADIUS, &walks).expect("load");
    assert_eq!(loaded, built);
}

#[test]
fn sorted_walks_refuse_bad_input() {
    let hop = |stop, seconds| Hop { stop, seconds };
    for walks in [
        vec![(0, hop(1, 10)), (0, hop(1, 12))],
        vec![(1, hop(1, 10))],
        vec![(1, hop(0, 10)), (0, hop(1, 10))],
        vec![(0, hop(9, 10))],
        vec![(0, hop(1, 901))],
    ] {
        assert!(TransferTable::from_sorted_walks(3, 900, &walks).is_err());
    }
}

/// A flat file gives the same table back, through a mapping, and refuses to be misused.
#[test]
fn a_table_round_trips_through_a_flat_file() {
    use crate::flat_table::{FLAT_TABLE_MAGIC, FlatTableError};
    use crate::transfers::Hop as TransferHop;

    let walks: Vec<(u32, TransferHop)> = vec![
        (
            0,
            TransferHop {
                stop: 1,
                seconds: 10,
            },
        ),
        (
            0,
            TransferHop {
                stop: 2,
                seconds: 20,
            },
        ),
        (
            2,
            TransferHop {
                stop: 0,
                seconds: 30,
            },
        ),
    ];
    let table = TransferTable::from_sorted_walks(4, 900, &walks).expect("valid");
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("table.bin");
    let key = [7; 32];
    let mut bytes = Vec::new();
    table.write_flat(&mut bytes, &key).expect("write");
    std::fs::write(&path, &bytes).expect("write");

    // SAFETY: this test owns the file and doesn't change it while mapped.
    let mapped = unsafe { TransferTable::map_flat(&path, &key) }.expect("maps");
    assert_eq!(mapped, table);
    assert_eq!(mapped.max_seconds(), 900);
    assert_eq!(mapped.walk_count(), 3);
    assert_eq!(mapped.bytes(), 0, "a mapped table holds no heap");
    assert_eq!(mapped.seconds(StopId::new(2), StopId::new(0)), Some(30));

    // SAFETY: as above.
    let error = unsafe { TransferTable::map_flat(&path, &[9; 32]) }.expect_err("wrong key");
    assert!(matches!(error, FlatTableError::KeyMismatch));

    // A file of the wrong length is refused, at every length.
    for length in [0, 7, 40, bytes.len() - 1, bytes.len() + 1] {
        let mut shortened = bytes.clone();
        shortened.resize(length, 0);
        std::fs::write(&path, &shortened).expect("write");
        // SAFETY: as above.
        assert!(unsafe { TransferTable::map_flat(&path, &key) }.is_err());
    }

    // Offsets that leave the file or go backward are refused.
    let mut broken = bytes.clone();
    let offset_at = 8 + 32 + 16;
    broken[offset_at..offset_at + 4].copy_from_slice(&1_000_000_u32.to_le_bytes());
    std::fs::write(&path, &broken).expect("write");
    // SAFETY: as above.
    assert!(matches!(
        unsafe { TransferTable::map_flat(&path, &key) },
        Err(FlatTableError::Invalid(_))
    ));

    // Walks past the table are unused by the search's bounds checks.
    let mut broken = bytes.clone();
    let stops_at = 8 + 32 + 16 + 5 * 4;
    broken[stops_at..stops_at + 4].copy_from_slice(&u32::MAX.to_le_bytes());
    assert_eq!(broken[..8], FLAT_TABLE_MAGIC);
    std::fs::write(&path, &broken).expect("write");
    // SAFETY: as above.
    let mapped = unsafe { TransferTable::map_flat(&path, &key) }.expect("maps");
    let mut transfers = TableTransfers::new(Arc::new(mapped));
    let mut sink = CollectingSink::default();
    transfers
        .search(
            &TransferRequest {
                direction: Direction::Forward,
                seeds: &[TransferSeed {
                    stop: StopId::new(0),
                    clock: Clock::new(0),
                }],
                upper_bound: Clock::new(10_000),
                change_margin: TransferRequest::REPORT_ALL,
                rules: WalkRules::none(),
                interrupt: &|| false,
            },
            &mut sink,
        )
        .expect("searches");
}

/// A table mapped from an open file is that file's, whatever its path names afterward.
#[test]
fn a_table_mapped_from_an_open_file_outlives_its_path() {
    use crate::flat_table::FlatTableError;
    use crate::transfers::Hop as TransferHop;

    let walks = [(
        0,
        TransferHop {
            stop: 1,
            seconds: 40,
        },
    )];
    let table = TransferTable::from_sorted_walks(2, 900, &walks).expect("valid");
    let other = TransferTable::from_sorted_walks(2, 900, &[]).expect("valid");
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("table.bin");
    let key = [5; 32];
    let mut bytes = Vec::new();
    table.write_flat(&mut bytes, &key).expect("write");
    std::fs::write(&path, &bytes).expect("write");
    let file = std::fs::File::open(&path).expect("open");

    // The path is replaced by another table, then removed, before the open file is mapped.
    let mut replacement = Vec::new();
    other.write_flat(&mut replacement, &key).expect("write");
    let next = dir.path().join("next.bin");
    std::fs::write(&next, &replacement).expect("write");
    std::fs::rename(&next, &path).expect("rename");
    std::fs::remove_file(&path).expect("remove");

    // SAFETY: neither file is modified; one is replaced by renaming, and then unlinked.
    let mapped = unsafe { TransferTable::map_flat_file(&file, &key) }.expect("maps");
    assert_eq!(mapped, table);
    assert_eq!(mapped.seconds(StopId::new(0), StopId::new(1)), Some(40));
    // SAFETY: as above.
    let error = unsafe { TransferTable::map_flat_file(&file, &[6; 32]) }.expect_err("wrong key");
    assert!(matches!(error, FlatTableError::KeyMismatch));
}

/// A search reads a table's real seconds and applies the rules when it uses each walk,
/// the same forward and backward.
#[test]
fn a_table_search_applies_transfer_times_and_rules_when_it_reads_a_walk() {
    let table = Arc::new(
        TransferTable::from_sorted_walks(
            3,
            900,
            &[
                (
                    0,
                    Hop {
                        stop: 1,
                        seconds: 30,
                    },
                ),
                (
                    0,
                    Hop {
                        stop: 2,
                        seconds: 40,
                    },
                ),
                (
                    1,
                    Hop {
                        stop: 0,
                        seconds: 25,
                    },
                ),
            ],
        )
        .expect("table"),
    );
    let mut transfers = TableTransfers::new(table);
    let times = [90, 10, 10];
    let pairs = TransferPairs::new(
        3,
        &[TransferPair {
            from: StopId::new(0),
            to: StopId::new(2),
            rule: PairRule::Floor(Seconds::try_new(150).expect("in range")),
        }],
    )
    .expect("pairs");
    let search = |transfers: &mut TableTransfers, direction, stop: u32| {
        let mut sink = Sink::default();
        transfers.begin_run(direction);
        transfers
            .search(
                &TransferRequest {
                    direction,
                    seeds: &[seed(stop, 1_000)],
                    upper_bound: Clock::new(10_000),
                    change_margin: TransferRequest::REPORT_ALL,
                    rules: WalkRules {
                        times: &times,
                        max_time: 90,
                        pairs: &pairs,
                    },
                    interrupt: &|| false,
                },
                &mut sink,
            )
            .expect("search");
        let mut reached: Vec<(u32, i32, u32)> = sink
            .0
            .iter()
            .map(|arrival| {
                (
                    arrival.stop.into_inner(),
                    arrival.clock.seconds(),
                    arrival.parent.seconds,
                )
            })
            .collect();
        reached.sort_unstable();
        reached
    };
    // The cost is the longest of the walk and both transfer times, and the rule between 0 and 2;
    // the walk's own seconds stay as they are.
    assert_eq!(
        search(&mut transfers, Direction::Forward, 0),
        vec![(1, 1_090, 30), (2, 1_150, 40)]
    );
    assert_eq!(
        search(&mut transfers, Direction::Backward, 2),
        vec![(0, 1_150, 40)],
        "the same cost walking into stop 2 backward"
    );
    assert_eq!(
        search(&mut transfers, Direction::Forward, 1),
        vec![(0, 1_090, 25)],
        "a rule only binds its own pair"
    );
}

#[derive(Default)]
struct CollectingSink(Vec<StopId>);

impl TransferSink<TableWalk> for CollectingSink {
    fn reach(&mut self, arrival: TransferArrival<TableWalk>) {
        self.0.push(arrival.stop);
    }
}

/// Attachments written to a file and mapped are the attachments built in memory: the same
/// entries on every edge, and the same walks, with nothing on the heap.
#[test]
fn mapped_attachments_equal_built_ones() {
    use crate::attachments::{AttachmentsFileError, SIDE_ALONG};

    let sets = andorra();
    let provider = &sets;
    let costing = costing_named("pedestrian");
    let points = random_stops(&provider, &TILES, 120, 41);
    let snaps = snaps_of(&provider, &points);
    let built =
        StopAttachments::new(provider, costing.clone(), Arc::clone(&snaps)).expect("attach");
    let entries = built.all_entries();
    assert!(built.attached_stops() > 100, "most random stops snap");
    // Every attached stop is on its own edge, and on the opposing edge from the other end.
    for stop in 0..snaps.stop_count() as u32 {
        let Some(point) = snaps.point(StopId::new(stop)) else {
            continue;
        };
        let (_, on_edge) = entries
            .iter()
            .find(|(edge, _)| *edge == point.edge)
            .expect("the stop's edge is attached");
        assert!(
            on_edge.iter().any(|e| e.stop == stop
                && e.side == SIDE_ALONG
                && e.percent == point.percent_along)
        );
    }

    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("bindings.bin");
    let key = [7; 32];
    let mut bytes = Vec::new();
    built.write_flat(&mut bytes, &key).expect("write");
    std::fs::write(&path, &bytes).expect("save");
    // SAFETY: the test's own file, not modified while mapped.
    let mapped =
        unsafe { StopAttachments::map_flat(&path, &key, Arc::clone(&snaps)) }.expect("maps");
    assert_eq!(mapped.all_entries(), entries);
    assert_eq!(mapped.attached_stops(), built.attached_stops());
    assert_eq!(mapped.bytes(), 0, "a mapped file is page cache, not heap");

    let walks = |attachments: StopAttachments| {
        let mut tables = StopTables::new(provider, costing.clone());
        tables.bind_shared(Arc::new(attachments));
        let mut found = Vec::new();
        for from in 0..snaps.stop_count() as u32 {
            let seeds = tables.stop_seeds(StopId::new(from)).expect("seeds");
            let request = TableRequest {
                side: AccessSide::Access,
                seeds: &seeds,
                max_seconds: RADIUS,
                interrupt: &|| false,
            };
            assert!(tables.search(&request).expect("search"));
            found.extend(
                sorted_walks_from(&tables, StopId::new(from))
                    .into_iter()
                    .map(|Hop { stop, seconds }| (from, stop, seconds)),
            );
        }
        found
    };
    assert_eq!(walks(mapped), walks(built));

    // SAFETY: as above, for each of these.
    let wrong_key = unsafe { StopAttachments::map_flat(&path, &[8; 32], Arc::clone(&snaps)) };
    assert!(matches!(wrong_key, Err(AttachmentsFileError::KeyMismatch)));
    let fewer = Arc::new(StopSnaps::new(snaps.build_id(), snaps.stop_count() - 1));
    let other = unsafe { StopAttachments::map_flat(&path, &key, fewer) };
    assert!(matches!(other, Err(AttachmentsFileError::OtherSnaps(_))));
    std::fs::write(&path, &bytes[..bytes.len() - 1]).expect("truncate");
    let short = unsafe { StopAttachments::map_flat(&path, &key, Arc::clone(&snaps)) };
    assert!(matches!(short, Err(AttachmentsFileError::Invalid(_))));
}

/// A bindings file whose offsets or attached stop count don't fit its entries is refused,
/// rather than read as fewer entries or waited on for stops it doesn't have.
#[test]
fn a_damaged_bindings_file_is_refused() {
    use crate::attachments::AttachmentsFileError;

    let sets = andorra();
    let provider = &sets;
    let costing = costing_named("pedestrian");
    let points = random_stops(&provider, &TILES, 60, 43);
    let snaps = snaps_of(&provider, &points);
    let built = StopAttachments::new(provider, costing, Arc::clone(&snaps)).expect("attach");
    let key = [7; 32];
    let mut bytes = Vec::new();
    built.write_flat(&mut bytes, &key).expect("write");

    // The header: magic, key, then six `u32`s, the last three the section counts.
    let read = |at: usize| u32::from_le_bytes(bytes[at..at + 4].try_into().expect("four"));
    let attached_at = 8 + 32 + 8;
    let (tiles, edges, entries) = (read(52) as usize, read(56) as usize, read(60) as usize);
    assert!(
        edges >= 3 && entries > edges,
        "{tiles} tiles, {edges} edges, {entries} entries"
    );
    let tile_ends = 64 + 8 * tiles;
    let edge_ends = tile_ends + 4 * (tiles + 1) + 4 * edges;
    let stops = edge_ends + 4 * (edges + 1);
    let dir = tempfile::tempdir().expect("temp");
    let path = dir.path().join("bindings.bin");
    let open = |damage: &dyn Fn(&mut Vec<u8>)| {
        let mut damaged = bytes.clone();
        damage(&mut damaged);
        std::fs::write(&path, &damaged).expect("save");
        // SAFETY: the test's own file, not modified while mapped.
        unsafe { StopAttachments::map_flat(&path, &key, Arc::clone(&snaps)) }
    };
    let set = |bytes: &mut Vec<u8>, at: usize, value: u32| {
        bytes[at..at + 4].copy_from_slice(&value.to_le_bytes());
    };
    assert!(open(&|_| {}).is_ok(), "the undamaged file maps");

    let offsets = "an offset array doesn't run from zero up to its section's length";
    let damages: [(&str, &dyn Fn(&mut Vec<u8>), &str); 6] = [
        (
            "tile offsets that don't start at zero",
            &|b| set(b, tile_ends, 1),
            offsets,
        ),
        (
            "edge offsets that don't start at zero",
            &|b| set(b, edge_ends, 1),
            offsets,
        ),
        (
            "edge offsets that decrease",
            &|b| set(b, edge_ends + 4, u32::try_from(entries).expect("small")),
            offsets,
        ),
        (
            "an edge offset past the entries",
            &|b| set(b, edge_ends + 4, u32::try_from(entries + 1).expect("small")),
            offsets,
        ),
        (
            "more attached stops than the entries have",
            &|b| set(b, attached_at, read(attached_at) + 1),
            "the attached stops differ from the stops of the entries",
        ),
        (
            "an entry past the snaps' stops",
            &|b| set(b, stops, u32::try_from(snaps.stop_count()).expect("small")),
            "an entry names a stop past the snaps' stops",
        ),
    ];
    for (what, damage, why) in damages {
        match open(damage) {
            Err(AttachmentsFileError::Invalid(reason)) => assert_eq!(reason, why, "{what}"),
            other => panic!("{what}: {other:?}"),
        }
    }
    let fewer = open(&|b| set(b, attached_at, read(attached_at) - 1));
    assert!(
        matches!(fewer, Err(AttachmentsFileError::Invalid(_))),
        "fewer attached stops than the entries have: {fewer:?}"
    );
}

/// New stops searched over the base stops' shared bindings and a side table of only the new
/// stops find what binding every stop anew does, and copying the snaps for them leaves the base
/// snaps shared.
#[test]
fn new_stops_in_a_side_table_match_binding_every_stop() {
    use crate::snap::{SnapQuality, SnappedStop};

    let sets = andorra();
    let provider = &sets;
    let costing = costing_named("pedestrian");
    let points = random_stops(&provider, &TILES, 90, 23);
    let all = snaps_of(&provider, &points);
    let base = snaps_of(&provider, &points[..80]);
    let new_stops: Vec<StopId> = (80..90).map(StopId::new).collect();
    // An overlay's copy: the base snaps, shared, and the new stops inserted past them.
    let mut overlay = (*base).clone();
    for &stop in &new_stops {
        let point = all.point(stop);
        overlay
            .insert(
                stop,
                SnappedStop {
                    result: point.ok_or(crate::snap::SnapFailure::NothingNearby),
                    quality: SnapQuality::Connected,
                    build_id: point.map(|_| all.build_id()),
                },
            )
            .expect("same build");
    }
    assert_eq!(overlay.stop_count(), 90);
    assert_eq!(base.stop_count(), 80, "the base is unchanged");
    let overlay = Arc::new(overlay);

    let table = built(&provider, &costing, &base, 1);
    let rebound = table
        .with_new_stops(&provider, &costing, &overlay, &new_stops, &|| false)
        .expect("grow")
        .expect("not interrupted");
    let bindings =
        Arc::new(StopAttachments::new(provider, costing.clone(), Arc::clone(&base)).expect("bind"));
    let side = Arc::new(
        StopAttachments::for_new_stops(provider, costing.clone(), Arc::clone(&overlay), 80)
            .expect("bind new"),
    );
    let attached_new = (80..90)
        .filter(|&stop| overlay.point(StopId::new(stop)).is_some())
        .count();
    assert_eq!(side.attached_stops(), attached_new, "only the new stops");
    let bound = table
        .with_new_stops_bound(&provider, &costing, &bindings, &side, &new_stops, &|| false)
        .expect("grow")
        .expect("not interrupted");
    assert_eq!(bound, rebound);
    assert!(
        pairs(&bound).len() > pairs(&table).len(),
        "walks were added"
    );

    // A search bound the same way reaches what one bound to every stop does.
    let mut shared = StopTables::new(provider, costing.clone());
    shared.bind_shared(Arc::clone(&bindings));
    shared.bind_new_stops(Some(Arc::clone(&side)));
    let mut whole = StopTables::new(provider, costing.clone());
    whole.bind(Arc::clone(&overlay)).expect("bind");
    for from in [3_u32, 81, 85] {
        let walks = |tables: &mut StopTables<&TileSets, AnyCosting>| {
            let seeds = tables.stop_seeds(StopId::new(from)).expect("seeds");
            assert!(
                tables
                    .search(&TableRequest {
                        side: AccessSide::Egress,
                        seeds: &seeds,
                        max_seconds: RADIUS,
                        interrupt: &|| false,
                    })
                    .expect("search")
            );
            sorted_walks_from(tables, StopId::new(from))
        };
        assert_eq!(walks(&mut shared), walks(&mut whole), "from {from}");
    }
    // Taking the new stops away again leaves the base stops.
    shared.bind_new_stops(None);
    assert!(
        shared
            .stop_seeds(StopId::new(85))
            .expect("seeds")
            .is_empty()
    );
}
