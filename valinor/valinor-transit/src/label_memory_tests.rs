//! Label memory: searches over many stops hold memory only for what they reach, and giving
//! the memory back (on a version wrap, or past a router's cap) changes no answer.

use crate::raptor::SearchRun;
use crate::stop_table::RouteFilter;
use crate::testing::{Scenario, ScenarioTrip, SyntheticSearch, TestNet, t};
use crate::{Router, Time};

/// Stops in the network: far more than any search here reaches.
const STOPS: u32 = 200_000;

const MAX_TRIPS: u8 = 4;

/// A city of six stops and two lines, among [`STOPS`] stops no route serves.
///
/// Line one runs 0 → 1 → 2 → 3 at 100 and at 300; line two runs 3 → 4 → 5 at 260 and at 460.
/// The target is 30 seconds from stop 5.
fn city() -> TestNet {
    let (net, _) = Scenario::new(STOPS as usize)
        .route(
            &[0, 1, 2, 3],
            &[
                ScenarioTrip::simple(1, &[100, 120, 140, 160]),
                ScenarioTrip::simple(2, &[300, 320, 340, 360]),
            ],
        )
        .route(
            &[3, 4, 5],
            &[
                ScenarioTrip::simple(3, &[260, 280, 300]),
                ScenarioTrip::simple(4, &[460, 480, 500]),
            ],
        )
        .access(0, 10)
        .egress(5, 30)
        .without_oracle()
        .build();
    net
}

/// What a search found: each result with its journey.
fn answers(run: &SearchRun<'_, SyntheticSearch>) -> Vec<(u8, Time, String)> {
    run.results()
        .iter()
        .map(|r| (r.trips, r.time, format!("{:?}", run.journey(r.trips))))
        .collect()
}

fn forward(
    net: &TestNet,
    router: &mut Router<SyntheticSearch>,
    departure: i32,
) -> Vec<(u8, Time, String)> {
    let query = net.query(MAX_TRIPS, RouteFilter::ALL);
    answers(
        &router
            .forward(&query, t(departure), &|| false)
            .expect("search"),
    )
}

fn backward(
    net: &TestNet,
    router: &mut Router<SyntheticSearch>,
    arrival: i32,
) -> Vec<(u8, Time, String)> {
    let query = net.query(MAX_TRIPS, RouteFilter::ALL);
    answers(
        &router
            .backward(&query, t(arrival), &|| false)
            .expect("search"),
    )
}

fn profile(net: &TestNet, router: &mut Router<SyntheticSearch>) -> Vec<(Time, Time, u8)> {
    let query = net.query(MAX_TRIPS, RouteFilter::ALL);
    router
        .profile(&query, t(0), t(400), &|| false)
        .expect("profile")
        .entries
        .iter()
        .map(|e| (e.departure, e.arrival, e.trips))
        .collect()
}

/// Bytes the labels would hold if every cell were memory, as when they were filled.
fn span() -> usize {
    // Each direction: a hot record per stop, and a trip and a foot cell per stop and round.
    let cells = STOPS as usize * (usize::from(MAX_TRIPS) + 1);
    2 * (STOPS as usize * 16 + cells * (28 + 12))
}

#[test]
fn searches_over_many_stops_hold_only_the_pages_they_reach() {
    let net = city();
    let mut router = net.router();
    assert_eq!(
        forward(&net, &mut router, 0),
        forward(&net, &mut net.router(), 0)
    );
    assert!(
        !forward(&net, &mut router, 0).is_empty(),
        "the city is reachable"
    );
    assert!(!backward(&net, &mut router, 600).is_empty());
    assert!(!profile(&net, &mut router).is_empty());
    let held = router.label_bytes();
    // A few pages per array and direction, and the lists; the span is tens of megabytes.
    assert!(held < 512 * 1024, "{held} bytes held");
    assert!(span() > 100 * held, "{} bytes spanned", span());
}

#[test]
fn a_version_wrap_releases_the_labels_and_the_next_search_is_right() {
    let net = city();
    let mut router = net.router();
    let mut fresh = net.router();
    // At 0 the rider catches the 100 and arrives at 330; their labels hold that.
    let early = forward(&net, &mut router, 0);
    assert_eq!(early[0].1, t(330));
    // The next search's version wraps to that search's.
    router.forward.wind_to_wrap();
    // At 150 the 100 is gone: had the early labels stayed current, they'd shadow the 300.
    let late = forward(&net, &mut router, 150);
    assert_eq!(late, forward(&net, &mut fresh, 150));
    assert_eq!(late[0].1, t(530));
    assert_eq!(
        router.forward.paged_bytes(),
        fresh.forward.paged_bytes(),
        "the wrap gave back every page, and the late search wrote what a fresh one does"
    );
}

#[test]
fn labels_past_the_cap_are_released_and_later_searches_are_right() {
    let net = city();
    let mut capped = net.router();
    capped.set_max_label_bytes(0);
    let mut kept = net.router();
    for departure in [0, 150, 0, 310] {
        let want = forward(&net, &mut kept, departure);
        assert_eq!(
            forward(&net, &mut capped, departure),
            want,
            "forward at {departure}"
        );
        // Released before the search: it holds only what a fresh router would.
        let mut fresh = net.router();
        forward(&net, &mut fresh, departure);
        assert_eq!(
            capped.forward.bytes(),
            fresh.forward.bytes(),
            "at {departure}"
        );
        assert_eq!(
            backward(&net, &mut capped, 600),
            backward(&net, &mut kept, 600)
        );
    }
    assert_eq!(profile(&net, &mut capped), profile(&net, &mut kept));
}

#[test]
fn labels_under_the_cap_are_kept() {
    let net = city();
    let mut router = net.router();
    forward(&net, &mut router, 0);
    let held = router.label_bytes();
    forward(&net, &mut router, 150);
    assert!(router.label_bytes() >= held, "nothing was released");
}
