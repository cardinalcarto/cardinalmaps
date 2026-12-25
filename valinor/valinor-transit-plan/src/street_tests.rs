//! Real walking on the repository's Andorra tile fixture, with a synthetic feed.

use core::cell::Cell;
use std::path::PathBuf;
use std::sync::Arc;

use insta::assert_json_snapshot;
use valinor_gtfs::{
    FeedId, FeedInput, InMemorySource, LatLon, LoadedTimetable, TimetableSet, compile,
};
use valinor_gtfs_rt::FeedKind;
use valinor_gtfs_rt::proto;
use valinor_gtfs_rt::proto::alert::Effect;

use crate::error::PlanError;
use crate::nearby::NearbyRequest;
use crate::plan::{PlanStage, TransitRequest, TravelMode};
use crate::response::{JourneyLeg, PlanResponse};
use crate::state::FeedUpdate;
use crate::street::{OpenPlannerError, StreetConfig, StreetPlanner};
use crate::testing::{alert_entity, encoded_feed, micro, polyline6, route_stop_selector};

const FEED: &str = "andorra";

/// 2026-06-15T00:00:00+02:00, a Monday in Andorra.
const MIDNIGHT: i64 = 1_781_474_400;

fn at(hours: i64, minutes: i64) -> i64 {
    MIDNIGHT + hours * 3600 + minutes * 60
}

fn tiles() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../valhalla-graphtile/fixtures/andorra-tiles.tar")
}

fn timetable() -> LoadedTimetable {
    timetable_with("", "")
}

/// [`timetable`], with these rows added to `trips.txt` and `stop_times.txt`.
fn timetable_with(trips: &str, stop_times: &str) -> LoadedTimetable {
    let source = InMemorySource::new()
        .with(
            "agency.txt",
            "agency_name,agency_timezone,agency_url\nAndorra Bus,Europe/Andorra,https://b.test\n",
        )
        .with(
            "routes.txt",
            "route_id,route_short_name,route_long_name,route_type\n\
             L1,1,Centre,3\nL2,2,Encamp,3\n",
        )
        .with(
            "stops.txt",
            "stop_id,stop_name,stop_lat,stop_lon\n\
             A,Plaça,42.5078,1.5211\n\
             B,Meritxell,42.5095,1.5345\n\
             C,Caldea,42.5111,1.5382\n\
             D,Encamp,42.5355,1.5830\n",
        )
        .with(
            "calendar.txt",
            "service_id,monday,tuesday,wednesday,thursday,friday,saturday,sunday,start_date,end_date\n\
             WK,1,1,1,1,1,0,0,20260601,20260630\n",
        )
        .with(
            "trips.txt",
            &format!(
                "route_id,service_id,trip_id,bikes_allowed\nL1,WK,T1,1\nL2,WK,T2,1\n{trips}"
            ),
        )
        .with(
            "stop_times.txt",
            &format!(
                "trip_id,arrival_time,departure_time,stop_id,stop_sequence\n\
             T1,09:00:00,09:00:00,A,1\n\
             T1,09:08:00,09:08:00,B,2\n\
             T2,09:20:00,09:20:00,C,1\n\
             T2,09:25:00,09:25:00,D,2\n\
             {stop_times}"
            ),
        );
    let compiled = compile(vec![FeedInput {
        id: FeedId::try_new(FEED.to_owned()).expect("valid id"),
        source: Box::new(source),
    }])
    .expect("compiles");
    LoadedTimetable::from_bytes(compiled.bytes).expect("loads")
}

fn planner() -> StreetPlanner {
    StreetPlanner::open_with_built_transfers(
        TimetableSet::single(timetable()).expect("set"),
        &[tiles()],
        StreetConfig::default(),
    )
    .expect("opens")
}

fn request(mode: TravelMode) -> TransitRequest {
    let mut request = TransitRequest::new(
        LatLon {
            lat: 42.5078,
            lon: 1.5205,
        },
        LatLon {
            lat: 42.5350,
            lon: 1.5825,
        },
        at(8, 55),
        at(8, 54),
    );
    request.mode = mode;
    // So that reaching the second line takes the first, and a walk between them.
    request.options.max_walk_seconds = 600;
    request
}

fn plan(planner: &StreetPlanner, request: &TransitRequest) -> PlanResponse {
    planner.plan(request, "en-US", &|| false).expect("plans")
}

#[test]
fn browsing_all_service_keeps_wheelchair_street_times() {
    let planner = planner();
    let trip = request(TravelMode::Wheelchair);
    let nearby = |mode, include_inaccessible| {
        let query = NearbyRequest {
            mode,
            include_inaccessible,
            ..NearbyRequest::new(trip.origin, trip.departure, trip.now)
        };
        let response = planner.nearby(&query, &|| false).expect("nearby");
        response
            .routes
            .iter()
            .find(|r| r.route.route_id == "L1")
            .expect("first bus")
            .pages[0]
            .walk_seconds
    };
    let seconds = nearby(TravelMode::Wheelchair, true);
    assert_eq!(seconds, nearby(TravelMode::Wheelchair, false));
    assert_ne!(seconds, nearby(TravelMode::Walking, false));
}

#[test]
fn real_streets_expand_every_walking_leg() {
    let planner = planner();
    let response = plan(&planner, &request(TravelMode::Walking));
    assert_eq!(response.journeys.len(), 1);
    let journey = &response.journeys[0];
    assert_eq!(journey.trips, 2);
    let mut walks = 0;
    for leg in &journey.legs {
        let walk = match leg {
            JourneyLeg::Access(leg) | JourneyLeg::Egress(leg) => leg.walk.as_ref(),
            JourneyLeg::Transfer(leg) => leg.walk.as_ref(),
            JourneyLeg::Transit(_) => continue,
        }
        .expect("every walking leg has a path");
        walks += 1;
        assert!(!walk.shape.is_empty());
        assert!(walk.distance_meters > 0.0);
        assert!(walk.maneuvers.iter().all(|m| !m.instruction.is_empty()));
    }
    assert_eq!(walks, 3, "access, transfer, and egress");
    assert_json_snapshot!("real_streets_walking", &response);
}

/// The first walk starts, and the last ends, where the origin and destination meet the street,
/// as a walk at a stop does at the stop's snapped point: Thor draws a leg from its locations'
/// points, and the places themselves, off the street, drew a straight line through the block.
#[test]
fn walks_start_and_end_on_the_street() {
    let planner = planner();
    let request = request(TravelMode::Walking);
    let response = plan(&planner, &request);
    let legs = &response.journeys[0].legs;
    let shape = |leg: &JourneyLeg| match leg {
        JourneyLeg::Access(leg) | JourneyLeg::Egress(leg) => {
            polyline6(&leg.walk.as_ref().expect("a path").shape)
        }
        _ => panic!("not a walk to or from a stop: {leg:?}"),
    };
    let access = shape(&legs[0]);
    let egress = shape(legs.last().expect("legs"));
    for (what, place, end) in [
        ("access", request.origin, access[0]),
        (
            "egress",
            request.destination,
            *egress.last().expect("points"),
        ),
    ] {
        let on_street: Vec<_> = planner
            .correlated_points(TravelMode::Walking, place)
            .into_iter()
            .map(|(lon, lat)| micro(lat, lon))
            .collect();
        assert!(
            on_street.contains(&end),
            "the {what} walk ends at {end:?}, not where Loki put its place: {on_street:?}"
        );
    }
    // Both places are off the street, so the old drawing would show here.
    let origin = micro(request.origin.lat, request.origin.lon);
    let destination = micro(request.destination.lat, request.destination.lon);
    assert!(
        !access.contains(&origin),
        "the access walk goes to the origin itself"
    );
    assert!(
        !egress.contains(&destination),
        "the egress walk goes to the destination itself"
    );
}

#[test]
fn a_transfer_shared_by_journeys_is_drawn_once() {
    let planner = StreetPlanner::open_with_built_transfers(
        TimetableSet::single(timetable_with(
            "L1,WK,T1b,1\nL2,WK,T2b,1\n",
            "T1b,09:10:00,09:10:00,A,1\n\
             T1b,09:18:00,09:18:00,B,2\n\
             T2b,09:30:00,09:30:00,C,1\n\
             T2b,09:35:00,09:35:00,D,2\n",
        ))
        .expect("set"),
        &[tiles()],
        StreetConfig::default(),
    )
    .expect("opens");
    let draws = Cell::new(0);
    let response = planner
        .plan_probed(
            &request(TravelMode::Walking),
            "en-US",
            &|| false,
            &|stage| {
                draws.set(draws.get() + u32::from(stage == PlanStage::DrawTransfer));
            },
        )
        .expect("plans");
    let walks: Vec<_> = response
        .journeys
        .iter()
        .flat_map(|journey| &journey.legs)
        .filter_map(|leg| match leg {
            JourneyLeg::Transfer(leg) => leg.walk.as_ref(),
            _ => None,
        })
        .collect();
    assert_eq!(response.journeys.len(), 2);
    assert_eq!(walks.len(), 2, "each journey has its transfer's path");
    assert_eq!(walks[0], walks[1]);
    assert_eq!(draws.get(), 1);
}

#[test]
fn cycling_legs_use_bicycle_directions() {
    let planner = planner();
    let response = plan(&planner, &request(TravelMode::Cycling));
    let leg = response.journeys[0]
        .legs
        .iter()
        .find_map(|leg| match leg {
            JourneyLeg::Access(leg) => leg.walk.as_ref(),
            _ => None,
        })
        .expect("an access path");
    assert!(
        leg.maneuvers
            .iter()
            .any(|m| m.instruction.starts_with("Bike")),
        "{leg:?}"
    );
    assert!(matches!(
        &response.journeys[0].legs[0],
        JourneyLeg::Access(leg) if leg.mode == "cycling"
    ));
}

#[test]
fn a_moved_stop_marks_the_walk_to_it() {
    let planner = planner();
    let alerts = encoded_feed(
        at(8, 50),
        vec![alert_entity(
            "moved",
            Effect::StopMoved,
            vec![route_stop_selector("L1", "A")],
        )],
    );
    planner
        .state()
        .ingest(FeedUpdate {
            feed: FEED,
            kind: FeedKind::Alerts,
            bytes: Some(&alerts),
            received_at: at(8, 50),
            stale_after: None,
        })
        .expect("known feed");
    let response = plan(&planner, &request(TravelMode::Walking));
    let JourneyLeg::Access(access) = &response.journeys[0].legs[0] else {
        panic!("the first leg is the walk to the stop");
    };
    assert_eq!(access.stop_moved.len(), 1);
    let notice = &access.stop_moved[0];
    assert_eq!((notice.walk_end, notice.stop_id.as_str()), ("end", "A"));
    assert_eq!(notice.header[0].text, "Stop relocated");
}

#[test]
fn an_added_stop_is_snapped_with_its_overlay() {
    let planner = planner();
    let mut entity = crate::testing::entity("stop-new");
    entity.stop = Some(proto::Stop {
        stop_id: Some("NEW".to_owned()),
        stop_lat: Some(42.5085),
        stop_lon: Some(1.5255),
        ..proto::Stop::default()
    });
    let bytes = encoded_feed(at(8, 50), vec![entity]);
    planner
        .state()
        .ingest(FeedUpdate {
            feed: FEED,
            kind: FeedKind::TripUpdates,
            bytes: Some(&bytes),
            received_at: at(8, 50),
            stale_after: None,
        })
        .expect("known feed");
    let snapshot = planner.state().pin(at(8, 51)).expect("pin");
    let new_stop = snapshot.new_stops().first().expect("the new stop").stop;
    let snaps = snapshot.snaps().expect("snaps");
    assert!(
        snaps
            .for_mode(TravelMode::Walking)
            .point(new_stop)
            .is_some()
    );
    assert!(
        snaps
            .for_mode(TravelMode::Cycling)
            .point(new_stop)
            .is_some()
    );
}

/// A trip added by real-time data from a new stop near Plaça to Meritxell, and the new stop.
fn added_trip_from_a_new_stop() -> Vec<u8> {
    let mut stop = crate::testing::entity("stop-new");
    stop.stop = Some(proto::Stop {
        stop_id: Some("NEW".to_owned()),
        stop_lat: Some(42.5085),
        stop_lon: Some(1.5255),
        ..proto::Stop::default()
    });
    let time = |stop: &str, unix: i64| {
        let event = proto::trip_update::StopTimeEvent {
            time: Some(unix),
            ..proto::trip_update::StopTimeEvent::default()
        };
        proto::trip_update::StopTimeUpdate {
            stop_id: Some(stop.to_owned()),
            arrival: Some(event),
            departure: Some(event),
            ..proto::trip_update::StopTimeUpdate::default()
        }
    };
    let mut trip = crate::testing::descriptor("X1", "20260615", None);
    trip.route_id = Some("L1".to_owned());
    trip.set_schedule_relationship(proto::trip_descriptor::ScheduleRelationship::New);
    let mut added = crate::testing::entity("tu-x1");
    added.trip_update = Some(proto::TripUpdate {
        trip,
        stop_time_update: vec![time("NEW", at(9, 1)), time("B", at(9, 6))],
        ..proto::TripUpdate::default()
    });
    encoded_feed(at(8, 50), vec![stop, added])
}

/// A push with new stops binds them in a side table: the base stops' bindings stay the
/// planner's, pointer for pointer, and plans board at the new stop.
#[test]
fn new_stops_are_bound_beside_the_base_bindings() {
    let planner = planner();
    let request = TransitRequest::new(
        LatLon {
            lat: 42.5085,
            lon: 1.5255,
        },
        LatLon {
            lat: 42.5095,
            lon: 1.5345,
        },
        at(8, 58),
        at(8, 54),
    );
    let before = plan(&planner, &request);
    let base = planner.shared_bindings(TravelMode::Walking);

    let bytes = added_trip_from_a_new_stop();
    planner
        .state()
        .ingest(FeedUpdate {
            feed: FEED,
            kind: FeedKind::TripUpdates,
            bytes: Some(&bytes),
            received_at: at(8, 50),
            stale_after: None,
        })
        .expect("known feed");
    let snapshot = planner.state().pin(at(8, 54)).expect("pin");
    let new_stop = snapshot.new_stops().first().expect("the new stop").stop;
    let snaps = snapshot.snaps().expect("snaps");
    for mode in [TravelMode::Walking, TravelMode::Cycling] {
        let side = snaps.new_stop_bindings(mode).expect("a side table");
        assert_eq!(side.attached_stops(), 1, "{mode:?}: only the new stop");
        assert!(side.snaps().point(new_stop).is_some());
    }

    let after = plan(&planner, &request);
    assert_ne!(after, before);
    let boards_new = after.journeys.iter().any(|journey| {
        journey.legs.iter().any(|leg| match leg {
            JourneyLeg::Transit(ride) => ride
                .stops
                .first()
                .is_some_and(|visit| visit.stop.stop_id == "NEW"),
            _ => false,
        })
    });
    assert!(boards_new, "a journey boards at the new stop: {after:?}");
    assert!(
        Arc::ptr_eq(&planner.shared_bindings(TravelMode::Walking), &base),
        "the base bindings weren't rebuilt"
    );
    for worker in planner.idle_workers() {
        assert!(worker.shared[0], "workers kept the planner's base bindings");
    }
}

#[test]
fn json_requests_round_trip_and_report_errors() {
    let planner = planner();
    let body = format!(
        r#"{{"origin":{{"lat":42.5078,"lon":1.5205}},"destination":{{"lat":42.535,"lon":1.5825}},"departure":{},"max_walk_seconds":600}}"#,
        at(8, 55)
    );
    let answer = planner.plan_json(body.as_bytes(), at(8, 54), &|| false);
    assert_eq!(answer.status, 200);
    let value: serde_json::Value = serde_json::from_slice(&answer.body).expect("json");
    assert_eq!(value["journeys"][0]["trips"], 2);

    let bad = planner.plan_json(b"{not json", at(8, 54), &|| false);
    assert_eq!(bad.status, 400);
    assert!(String::from_utf8_lossy(&bad.body).contains("invalid_request"));

    let far = br#"{"origin":{"lat":10.0,"lon":10.0},"destination":{"lat":42.5,"lon":1.5}}"#;
    let answer = planner.plan_json(far, at(8, 54), &|| false);
    assert_eq!(answer.status, 400);
    assert!(String::from_utf8_lossy(&answer.body).contains("no_street_nearby"));

    let unknown = br#"{"origin":{"lat":42.5,"lon":1.5},"destination":{"lat":42.5,"lon":1.5},"mode":"flying"}"#;
    assert_eq!(planner.plan_json(unknown, at(8, 54), &|| false).status, 400);

    let over_limit = br#"{"origin":{"lat":42.5078,"lon":1.5205},"destination":{"lat":42.535,"lon":1.5825},"max_walk_seconds":3601}"#;
    let answer = planner.plan_json(over_limit, at(8, 54), &|| false);
    assert_eq!(answer.status, 400);
    assert!(String::from_utf8_lossy(&answer.body).contains("service limit"));

    let vehicle = planner.vehicle_json(FEED, "nope", at(8, 54));
    assert_eq!(vehicle.status, 200);
    assert!(String::from_utf8_lossy(&vehicle.body).contains("built_at"));
}

#[test]
fn a_modes_tables_share_one_copy_of_their_stop_attachments() {
    let planner = planner();
    for mode in [TravelMode::Walking, TravelMode::Cycling] {
        plan(&planner, &request(mode));
    }
    let idle = planner.idle_workers();
    assert_eq!(idle.len(), 1, "plans one at a time share a worker");
    let [walking, cycling, wheelchair] = idle[0].attachments;
    // Access, egress, and the drawn transfer's table, all on one copy.
    assert_eq!(walking, (3, 1));
    assert_eq!(
        idle[0].shared,
        [true, true, true],
        "and it is the planner's"
    );
    // Cycling draws no transfer here; access and egress share.
    assert_eq!(cycling.1, 1);
    assert!(cycling.0 >= 2);
    assert_eq!(wheelchair, (0, 0), "wheelchair wasn't planned");
}

/// Window files are named by their build's manifest ID: a timetable built in memory has none,
/// so two of them would share each other's windows.
#[test]
fn a_timetable_built_in_memory_refuses_a_window_cache() {
    let config = StreetConfig {
        window_cache: Some(std::env::temp_dir()),
        ..StreetConfig::default()
    };
    let error = StreetPlanner::open_with_built_transfers(
        TimetableSet::single(timetable()).expect("set"),
        &[tiles()],
        config,
    )
    .expect_err("refused");
    assert!(
        matches!(error, OpenPlannerError::WindowCacheNeedsManifest),
        "{error:?}"
    );
    assert!(
        error
            .to_string()
            .contains("only for a loaded build with a manifest"),
        "{error}"
    );
}

#[test]
fn a_worker_fills_the_same_access_and_egress_tables_query_after_query() {
    let planner = planner_keeping(usize::MAX);
    let walking = request(TravelMode::Walking);
    let want = plan(&planner, &walking);
    let idle = planner.idle_workers();
    let (count, bytes) = idle[0].spare_tables[0];
    assert_eq!(count, 2, "the plan gave its access and egress tables back");
    assert!(
        bytes > 0,
        "and they hold the pages of the stops they reached"
    );
    // What the worker keeps counts the tables it keeps.
    let held = idle[0].retained_bytes;
    assert!(held > bytes);

    // Planned again on those tables, and from the other end, which writes other stops.
    let mut back = walking;
    std::mem::swap(&mut back.origin, &mut back.destination);
    let fresh_back = plan(&planner_keeping(usize::MAX), &back);
    assert_eq!(
        plan(&planner, &back),
        fresh_back,
        "no stop of the last query left over"
    );
    assert_eq!(plan(&planner, &walking), want);
    let idle = planner.idle_workers();
    assert_eq!(idle[0].spare_tables[0].0, 2, "reused, not added to");
    assert_eq!(idle[0].spare_tables[1..], [(0, 0), (0, 0)]);

    // Over its limit, the worker releases its storage: the tables give their pages back,
    // and plans on them are the same.
    let tight = planner_keeping(held - 1);
    assert_eq!(plan(&tight, &walking), want);
    let idle = tight.idle_workers();
    assert_eq!(idle.len(), 1, "kept, released");
    let (count, released) = idle[0].spare_tables[0];
    assert_eq!(count, 2);
    assert!(released < bytes, "released to {released} bytes of {bytes}");
    assert_eq!(plan(&tight, &walking), want);
}

/// A cancelled query gives its access and egress tables back as a finished one does.
#[test]
fn an_interrupted_query_leaves_the_spare_tables_in_place() {
    let planner = planner_keeping(usize::MAX);
    let walking = request(TravelMode::Walking);
    let interrupted = planner.plan(&walking, "en-US", &|| true);
    assert!(
        matches!(interrupted, Err(PlanError::Interrupted)),
        "{interrupted:?}"
    );
    let spares = |planner: &StreetPlanner| planner.idle_workers()[0].spare_tables[0].0;
    assert_eq!(spares(&planner), 2, "the plan's access and egress tables");

    let nearby = NearbyRequest::new(walking.origin, walking.departure, walking.now);
    let interrupted = planner.nearby(&nearby, &|| true);
    assert!(
        matches!(interrupted, Err(PlanError::Interrupted)),
        "{interrupted:?}"
    );
    assert_eq!(
        spares(&planner),
        2,
        "nearby's access table, taken and given back"
    );

    let want = plan(&planner_keeping(usize::MAX), &walking);
    assert_eq!(plan(&planner, &walking), want, "the tables fill again");
    assert_eq!(spares(&planner), 2);
}

#[test]
fn every_worker_shares_the_planners_stop_bindings() {
    let planner = planner();
    let request = request(TravelMode::Walking);
    let want = plan(&planner, &request);
    planner.plan_on_workers(&request, 3);
    let idle = planner.idle_workers();
    assert_eq!(
        idle.len(),
        3,
        "three workers planned at once, and all are kept"
    );
    for worker in &idle {
        let [walking, cycling, wheelchair] = worker.attachments;
        assert_eq!(
            walking,
            (3, 1),
            "access, egress, and the drawn transfer, on one copy"
        );
        assert!(
            worker.shared[0],
            "the copy is the planner's, not built in the plan"
        );
        assert_eq!((cycling, wheelchair), ((0, 0), (0, 0)));
    }
    assert_eq!(
        plan(&planner, &request),
        want,
        "plans on kept workers are the same"
    );
}

#[test]
fn a_workers_retained_bytes_leave_out_the_shared_bindings() {
    // Room only for what a worker's own searches keep: with the bindings counted, it would go.
    let roomy = planner_keeping(usize::MAX);
    plan(&roomy, &request(TravelMode::Walking));
    let held = roomy.idle_workers()[0].retained_bytes;

    let tight = planner_keeping(held);
    plan(&tight, &request(TravelMode::Walking));
    let idle = tight.idle_workers();
    assert_eq!(idle.len(), 1, "the worker survives its query");
    assert_eq!(idle[0].retained_bytes, held);
    assert!(idle[0].shared[0]);
    assert!(
        idle[0].shared_bytes > 0,
        "counted, the bindings would put it over"
    );
}

/// A planner over [`timetable`] with this limit on what an idle worker keeps,
/// whose Thor workspace keeps nothing (so the limit is about the other searches).
fn planner_keeping(max_retained_worker_bytes: usize) -> StreetPlanner {
    let mut config = StreetConfig::default();
    config.limits.max_retained_worker_bytes = max_retained_worker_bytes;
    config.retention = valinor_thor::Retention {
        bidirectional_labels: 0,
        unidirectional_labels: 0,
    };
    StreetPlanner::open_with_built_transfers(
        TimetableSet::single(timetable()).expect("set"),
        &[tiles()],
        config,
    )
    .expect("opens")
}

#[test]
fn a_worker_over_its_limit_gives_back_search_storage_and_plans_the_same() {
    let modes = [
        TravelMode::Walking,
        TravelMode::Cycling,
        TravelMode::Wheelchair,
    ];
    // Plenty of room: the worker keeps everything its searches grew to.
    let roomy = planner_keeping(usize::MAX);
    let mut kept = Vec::new();
    let mut held = 0;
    for mode in modes {
        kept.push(plan(&roomy, &request(mode)));
        let idle = roomy.idle_workers();
        assert_eq!(idle.len(), 1);
        assert!(idle[0].retained_bytes > held, "each mode adds its storage");
        held = idle[0].retained_bytes;
    }

    // Too little room for that, but enough for what the searches keep without their storage.
    let tight = planner_keeping(held / 2);
    for (mode, want) in modes.into_iter().zip(&kept) {
        assert_eq!(&plan(&tight, &request(mode)), want, "{mode:?}");
        let idle = tight.idle_workers();
        assert_eq!(idle.len(), 1, "the worker is kept, not dropped");
        assert!(idle[0].retained_bytes <= held / 2);
    }
    // Planned again, on the released storage: the same answers.
    for (mode, want) in modes.into_iter().zip(&kept) {
        assert_eq!(&plan(&tight, &request(mode)), want, "{mode:?} again");
    }

    // No room at all: the worker goes, and plans are still the same.
    let none = planner_keeping(0);
    for (mode, want) in modes.into_iter().zip(&kept) {
        assert_eq!(&plan(&none, &request(mode)), want, "{mode:?}");
        assert!(none.idle_workers().is_empty());
    }
}
