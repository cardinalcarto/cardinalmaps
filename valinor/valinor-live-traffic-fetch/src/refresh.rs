//! One refresh of one feed: fetch its inputs, parse them, publish the document.
//!
//! A refresh either publishes a whole new document or leaves the last one in place:
//! a failed download, a response the provider module rejects, and a failed upload
//! all end the refresh with nothing written, and the published document ages until
//! its readers stop trusting it.
//!
//! # Slow inputs
//!
//! An input with a [`FeedInput::refresh`] (ODOT's detector inventory) is kept in memory and
//! fetched again only when it is that old.
//! In a feed with such an input, every response is checked on its own as it arrives
//! ([`Provider::check`]), so a failure can be put down to the input at fault.
//! A panic in the provider module counts as a response it rejected.
//!
//! - When fetching the slow input again fails, or the response fails its check, the copy in
//!   hand is used instead, and the input is retried with the same backoff as a failing feed:
//!   a day-old inventory is nearly always still right, and far better than no readings.
//!   With no copy in hand, the refresh fails.
//! - When another input fails to download or fails its check, the refresh fails there, and
//!   nothing after it is fetched. A slow input already fetched is unjudged: with no copy in
//!   hand it becomes the copy; a copy in hand stays, and the input isn't asked for again for
//!   another refresh interval. Either way the feed's retries don't download it again.
//! - Otherwise every input passed its check, and the feed is parsed. When it parses with the
//!   new response, that becomes the copy in hand. When it parses only with the copy in hand,
//!   or with neither (the inputs don't fit together, so the new one may be what is wrong),
//!   the response is set aside and the input retried with backoff.
//!
//! So only a response that passed its check is ever kept, and a response displaces a copy
//! in hand only when the feed parses with it.

use core::fmt;
use core::time::Duration;
use std::panic::{self, AssertUnwindSafe};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use tracing::warn;
use valinor_live_traffic::{
    Feed, FeedInput, InputBody, ParseError, Parsed, Provider, Tally, document_key,
};

use crate::schedule::{RETRY_MAX, retry_delay};
use crate::sink::Sink;
use crate::upstream::{FetchError, Upstream};

/// The time, monotonic and by the calendar.
pub trait Clock: Send + Sync {
    fn now(&self) -> Instant;
    /// Unix seconds.
    fn unix(&self) -> i64;
}

/// The machine's clock.
pub struct SystemClock;

impl Clock for SystemClock {
    fn now(&self) -> Instant {
        Instant::now()
    }

    fn unix(&self) -> i64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .ok()
            .and_then(|since| i64::try_from(since.as_secs()).ok())
            // A clock before 1970 is broken; readers will reject the document as stale.
            .unwrap_or(0)
    }
}

/// The step a refresh failed at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Stage {
    Request,
    Download,
    Parse,
    Serialize,
    Upload,
    /// The refresh panicked outside the provider module (a panic in which counts as a response
    /// it rejected): a bug, which the feed treats as one more failed refresh.
    Panic,
}

impl fmt::Display for Stage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Request => "request",
            Self::Download => "download",
            Self::Parse => "parse",
            Self::Serialize => "serialize",
            Self::Upload => "upload",
            Self::Panic => "panic",
        })
    }
}

/// A refresh that published nothing. Safe to log: it holds no URL and no credential.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Failure {
    pub stage: Stage,
    /// The input at fault, for a failure to download one, or a response that fails its check.
    pub input: Option<&'static str>,
    pub reason: String,
    pub http_status: Option<u16>,
    /// Whether the provider refused or throttled the request (403 or 429).
    pub refused: bool,
}

/// A refresh that published a document.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refreshed {
    /// The document's `fetched_at`.
    pub fetched_at: i64,
    /// Bytes downloaded in this refresh.
    pub bytes_in: usize,
    /// The size of the published document.
    pub bytes_out: usize,
    pub readings: usize,
    pub corridors: usize,
    pub events: usize,
    pub dropped: Tally,
    pub skipped: Tally,
    /// Inputs taken from memory instead of fetched.
    pub inputs_reused: usize,
    pub download: Duration,
    pub parse: Duration,
    pub upload: Duration,
}

struct Kept {
    body: Vec<u8>,
    fetched_at: i64,
    fetched: Instant,
}

#[derive(Default)]
struct InputState {
    /// The copy in hand of an input with a refresh (see the module docs).
    kept: Option<Kept>,
    failures: u32,
    /// When an input that is old enough to refetch may be asked for again: after a refetch
    /// that failed or was set aside (with backoff), or an unjudged one (a refresh interval
    /// later).
    retry_at: Option<Instant>,
}

impl InputState {
    fn failed(&mut self, now: Instant, refused: bool) {
        self.failures = self.failures.saturating_add(1);
        let delay = if refused {
            RETRY_MAX
        } else {
            retry_delay(self.failures)
        };
        self.retry_at = Some(now + delay);
    }

    /// Makes `response` the copy in hand.
    fn keep(&mut self, response: Kept) {
        *self = Self {
            kept: Some(response),
            ..Self::default()
        };
    }
}

/// What a feed's refreshes carry from one to the next.
pub struct FeedState {
    inputs: Vec<InputState>,
}

impl FeedState {
    pub fn new(feed: &Feed) -> Self {
        Self {
            inputs: feed.inputs.iter().map(|_| InputState::default()).collect(),
        }
    }
}

/// Everything a refresh works with, shared by all feeds.
pub struct Context<'a> {
    pub upstream: &'a dyn Upstream,
    pub sink: &'a dyn Sink,
    pub clock: &'a dyn Clock,
    /// The key prefix documents are published under, without a trailing slash.
    pub prefix: &'a str,
}

impl Context<'_> {
    /// The full key of a key relative to the prefix.
    pub fn key(&self, relative: &str) -> String {
        if self.prefix.is_empty() {
            relative.to_owned()
        } else {
            format!("{}/{relative}", self.prefix)
        }
    }
}

fn slow(input: &FeedInput) -> bool {
    !input.refresh.is_zero()
}

impl Failure {
    fn at(stage: Stage, reason: String) -> Self {
        Self {
            stage,
            input: None,
            reason,
            http_status: None,
            refused: false,
        }
    }
}

/// Calls the provider module, with a panic (a bug in it) made an error: to the fetcher it is
/// a response the provider couldn't take, so a copy in hand can still serve.
/// Catching it is safe because parsing is pure (see the `providers` module): the provider
/// holds nothing a panic could leave half-changed, and the call touches no fetcher state.
/// The panic's message isn't in the error, as [`Failure`] holds no URL or credential and
/// a message could hold anything: the panic hook has already written it to stderr.
fn guarded<T>(call: impl FnOnce() -> Result<T, ParseError>) -> Result<T, String> {
    match panic::catch_unwind(AssertUnwindSafe(call)) {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(_) => Err(
            "the provider module panicked (a bug); its message is the panic logged before this"
                .to_owned(),
        ),
    }
}

/// What a feed's fetching came to.
struct Fetched {
    /// One entry per input fetched, in the feed's order, up to the one that failed:
    /// `None` where the copy in hand serves.
    fresh: Vec<Option<Kept>>,
    bytes_in: usize,
    /// The failure that ended the fetching: an input that failed to download or failed its
    /// check, with no copy in hand to stand in.
    failure: Option<Failure>,
}

/// Fetches the inputs that are due, and checks each response on its own in a feed with
/// a slow input. Stops at an input that fails with no copy in hand to stand in.
fn fetch_inputs(
    provider: &dyn Provider,
    feed: &Feed,
    state: &mut FeedState,
    context: &Context<'_>,
) -> Fetched {
    let started = context.clock.now();
    // A feed of one input is judged by parsing it; checking it too would only parse it twice.
    let check = feed.inputs.iter().any(slow);
    let mut fetched = Fetched {
        fresh: Vec::with_capacity(feed.inputs.len()),
        bytes_in: 0,
        failure: None,
    };
    for (input, input_state) in feed.inputs.iter().zip(&mut state.inputs) {
        let reuse = input_state.kept.as_ref().is_some_and(|kept| {
            started.saturating_duration_since(kept.fetched) < input.refresh
                || input_state.retry_at.is_some_and(|at| started < at)
        });
        if reuse {
            fetched.fresh.push(None);
            continue;
        }
        let response = provider
            .request(feed.name, input.name)
            .map_err(|error| Failure {
                input: Some(input.name),
                ..Failure::at(Stage::Request, error.to_string())
            })
            .and_then(|request| {
                context
                    .upstream
                    .get(&request)
                    .map_err(|error| download_failure(input.name, error))
            })
            .map(|body| Kept {
                body,
                fetched_at: context.clock.unix(),
                fetched: context.clock.now(),
            });
        if let Ok(response) = &response {
            fetched.bytes_in += response.body.len();
        }
        let checked = response.and_then(|response| {
            if !check {
                return Ok(response);
            }
            let body = InputBody {
                name: input.name,
                body: &response.body,
                fetched_at: response.fetched_at,
            };
            match guarded(|| provider.check(feed.name, body)) {
                Ok(()) => Ok(response),
                Err(reason) => Err(Failure {
                    input: Some(input.name),
                    ..Failure::at(Stage::Parse, reason)
                }),
            }
        });
        match checked {
            Ok(response) => fetched.fresh.push(Some(response)),
            Err(failure) if input_state.kept.is_some() => {
                input_state.failed(context.clock.now(), failure.refused);
                warn!(
                    provider = provider.name(),
                    feed = feed.name,
                    input = input.name,
                    stage = %failure.stage,
                    reason = failure.reason,
                    failures = input_state.failures,
                    "input not refreshed; using the copy in hand"
                );
                fetched.fresh.push(None);
            }
            Err(failure) => {
                fetched.failure = Some(failure);
                break;
            }
        }
    }
    fetched
}

/// What a refresh came to for its fresh slow inputs, each of which passed its check.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Verdict {
    /// The feed parsed with them: they become the copies in hand.
    Parsed,
    /// The feed parsed only with the copies in hand, or with neither: they are set aside,
    /// and their inputs retried with backoff.
    SetAside,
    /// Another input failed before the feed could be parsed, so nothing is known against them.
    Unjudged,
}

/// Parses the feed from its fresh inputs and the copies in hand, all of which are present.
fn parse_inputs(
    provider: &dyn Provider,
    feed: &Feed,
    state: &FeedState,
    fresh: &[Option<Kept>],
) -> (Result<Parsed, Failure>, Verdict) {
    let parse = |use_fresh_slow: bool| {
        let bodies: Option<Vec<InputBody<'_>>> = feed
            .inputs
            .iter()
            .zip(fresh)
            .zip(&state.inputs)
            .map(|((input, fresh), input_state)| {
                let kept = if slow(input) && !use_fresh_slow {
                    input_state.kept.as_ref()
                } else {
                    fresh.as_ref().or(input_state.kept.as_ref())
                }?;
                Some(InputBody {
                    name: input.name,
                    body: &kept.body,
                    fetched_at: kept.fetched_at,
                })
            })
            .collect();
        bodies.map(|bodies| guarded(|| provider.parse(feed.name, &bodies)))
    };
    let fresh_slow = feed
        .inputs
        .iter()
        .zip(fresh)
        .any(|(input, fresh)| slow(input) && fresh.is_some());
    match parse(true) {
        Some(Ok(parsed)) => (Ok(parsed), Verdict::Parsed),
        Some(Err(reason)) => {
            // A newly fetched slow input may be what is wrong: try the copies in hand.
            if fresh_slow && let Some(Ok(parsed)) = parse(false) {
                warn!(
                    provider = provider.name(),
                    feed = feed.name,
                    reason,
                    "refreshed inputs did not parse; using the copies in hand"
                );
                (Ok(parsed), Verdict::SetAside)
            } else {
                (Err(Failure::at(Stage::Parse, reason)), Verdict::SetAside)
            }
        }
        // Every input is either fresh or in hand, so this is a bug if it ever happens.
        None => (
            Err(Failure::at(Stage::Parse, "an input is missing".to_owned())),
            Verdict::SetAside,
        ),
    }
}

/// Refreshes `feed` of `provider` once.
///
/// # Errors
///
/// If no document was published; the one published before is untouched.
pub fn refresh(
    provider: &dyn Provider,
    feed: &Feed,
    state: &mut FeedState,
    context: &Context<'_>,
) -> Result<Refreshed, Failure> {
    let started = context.clock.now();
    let Fetched {
        fresh,
        bytes_in,
        failure,
    } = fetch_inputs(provider, feed, state, context);
    let downloaded = context.clock.now();

    let (parsed, verdict) = match failure {
        Some(failure) => (Err(failure), Verdict::Unjudged),
        None => parse_inputs(provider, feed, state, &fresh),
    };
    let inputs_reused = feed
        .inputs
        .iter()
        .zip(&fresh)
        .filter(|(input, fresh)| fresh.is_none() || (verdict == Verdict::SetAside && slow(input)))
        .count();
    // What becomes of the fresh slow inputs (see the module docs).
    for ((input, fresh), input_state) in feed.inputs.iter().zip(fresh).zip(&mut state.inputs) {
        let Some(response) = fresh.filter(|_| slow(input)) else {
            continue;
        };
        match verdict {
            Verdict::Parsed => input_state.keep(response),
            Verdict::SetAside => input_state.failed(downloaded, false),
            Verdict::Unjudged if input_state.kept.is_none() => input_state.keep(response),
            Verdict::Unjudged => {
                input_state.failures = 0;
                input_state.retry_at = Some(downloaded + input.refresh);
            }
        }
    }
    let parsed = parsed?;
    let parsed_at = context.clock.now();

    let Parsed {
        document,
        dropped,
        skipped,
    } = parsed;
    let body = serde_json::to_vec(&document)
        .map_err(|error| Failure::at(Stage::Serialize, error.to_string()))?;
    let key = context.key(&document_key(provider.name(), feed.name));
    context
        .sink
        .put(&key, &body, document.fetched_at)
        .map_err(|error| Failure {
            http_status: error.status(),
            ..Failure::at(Stage::Upload, error.to_string())
        })?;
    let uploaded = context.clock.now();

    Ok(Refreshed {
        fetched_at: document.fetched_at,
        bytes_in,
        bytes_out: body.len(),
        readings: document.readings.len(),
        corridors: document.corridors.len(),
        events: document.events.len(),
        dropped,
        skipped,
        inputs_reused,
        download: downloaded.saturating_duration_since(started),
        parse: parsed_at.saturating_duration_since(downloaded),
        upload: uploaded.saturating_duration_since(parsed_at),
    })
}

fn download_failure(input: &'static str, error: FetchError) -> Failure {
    Failure {
        input: Some(input),
        http_status: error.status(),
        refused: error.refused(),
        ..Failure::at(Stage::Download, error.to_string())
    }
}

#[cfg(test)]
pub mod testing {
    use std::collections::{BTreeMap, VecDeque};
    use std::sync::{Mutex, MutexGuard, PoisonError};

    use valinor_live_traffic::Request;

    use super::*;

    fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
        mutex.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// A clock that moves only when told to.
    pub struct FakeClock {
        start: Instant,
        elapsed: Mutex<Duration>,
    }

    impl FakeClock {
        pub const UNIX_START: i64 = 1_800_000_000;

        pub fn new() -> Self {
            Self {
                start: Instant::now(),
                elapsed: Mutex::new(Duration::ZERO),
            }
        }

        pub fn advance(&self, by: Duration) {
            *lock(&self.elapsed) += by;
        }
    }

    impl Clock for FakeClock {
        fn now(&self) -> Instant {
            self.start + *lock(&self.elapsed)
        }

        fn unix(&self) -> i64 {
            Self::UNIX_START + i64::try_from(lock(&self.elapsed).as_secs()).expect("a short test")
        }
    }

    type Responses = VecDeque<Result<Vec<u8>, FetchError>>;

    /// Canned responses by URL: a queue each, the last of which repeats.
    #[derive(Default)]
    pub struct FakeUpstream {
        responses: Mutex<BTreeMap<String, Responses>>,
        requests: Mutex<Vec<String>>,
    }

    impl FakeUpstream {
        pub fn respond(&self, url_end: &str, response: Result<&[u8], FetchError>) {
            lock(&self.responses)
                .entry(url_end.to_owned())
                .or_default()
                .push_back(response.map(<[u8]>::to_vec));
        }

        /// How many requests were made to URLs ending in `url_end`.
        pub fn requests(&self, url_end: &str) -> usize {
            lock(&self.requests)
                .iter()
                .filter(|url| url.ends_with(url_end))
                .count()
        }
    }

    impl Upstream for FakeUpstream {
        fn get(&self, request: &Request) -> Result<Vec<u8>, FetchError> {
            lock(&self.requests).push(request.url.clone());
            let mut responses = lock(&self.responses);
            let (_, queue) = responses
                .iter_mut()
                .find(|(url_end, _)| request.url.ends_with(url_end.as_str()))
                .expect("a canned response for the request");
            if queue.len() > 1 {
                queue.pop_front().expect("a response")
            } else {
                queue.front().cloned().expect("a response")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};
    use valinor_live_traffic::Document;
    use valinor_live_traffic::providers::odot::Odot;
    use valinor_live_traffic::providers::wsdot::Wsdot;

    use super::testing::{FakeClock, FakeUpstream};
    use super::*;
    use crate::sink::testing::Memory;

    const ALERTS_URL: &str = "GetAlertsAsJson?AccessCode=code";
    const FLOW_URL: &str = "GetTrafficFlowsAsJson?AccessCode=code";
    const ROADWAY_URL: &str = "/TrafficDetector/Roadway";
    const INVENTORY_URL: &str = "/TrafficDetector/Inventory";

    struct Fixture {
        upstream: FakeUpstream,
        sink: Memory,
        clock: FakeClock,
    }

    impl Fixture {
        fn new() -> Self {
            Self {
                upstream: FakeUpstream::default(),
                sink: Memory::default(),
                clock: FakeClock::new(),
            }
        }

        fn context(&self) -> Context<'_> {
            Context {
                upstream: &self.upstream,
                sink: &self.sink,
                clock: &self.clock,
                prefix: "live-traffic",
            }
        }

        fn document(&self, key: &str) -> (Document, i64) {
            let (body, fetched_at) = self.sink.object(key).expect("a published document");
            (Document::from_json(&body).expect("a document"), fetched_at)
        }
    }

    fn feed(provider: &dyn Provider, name: &str) -> &'static Feed {
        provider
            .feeds()
            .iter()
            .find(|feed| feed.name == name)
            .expect("the feed")
    }

    fn alerts(ids: &[i64]) -> Vec<u8> {
        let alerts: Vec<Value> = ids
            .iter()
            .map(|id| {
                json!({"AlertID": id, "EventCategory": "Construction", "EventStatus": "Open",
                    "StartRoadwayLocation": {"Direction": "N", "Latitude": 47.5,
                        "Longitude": -122.25, "MilePost": 1.0, "RoadName": "900"}})
            })
            .collect();
        Value::Array(alerts).to_string().into_bytes()
    }

    fn inventory(stations: &[i64]) -> Vec<u8> {
        let list: Vec<Value> = stations
            .iter()
            .map(|id| {
                json!({"location": {"highway-name": "OR-900", "latitude": 45.5,
                        "longitude": -122.5, "milepoint": 3.5, "highway-direction": "N"},
                    "detector-station": {"station-id": id}})
            })
            .collect();
        json!({"traffic-detector-list": list})
            .to_string()
            .into_bytes()
    }

    fn roadway(stations: &[i64]) -> Vec<u8> {
        let items: Vec<Value> = stations
            .iter()
            .map(|station| {
                json!({"detector-list": {"detector-data-detail": {
                    "station-id": station, "detector-id": station * 10, "lane": 1,
                    "detection-time-stamp": "2027-01-15T00:00:20-08:00", "vehicle-count": 5,
                    "vehicle-occupancy": 5, "detector-reliability": 100, "vehicle-speed": 60}}})
            })
            .collect();
        json!({"detector-data-items": items})
            .to_string()
            .into_bytes()
    }

    #[test]
    fn a_refresh_publishes_the_document_under_the_prefix() {
        let fixture = Fixture::new();
        let wsdot = Wsdot::new("code".to_owned());
        let feed = feed(&wsdot, "alerts");
        let mut state = FeedState::new(feed);
        let body = alerts(&[1, 2, 2]);
        fixture.upstream.respond(ALERTS_URL, Ok(&body));
        fixture.clock.advance(Duration::from_secs(5));

        let refreshed = refresh(&wsdot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.sink.keys(), vec!["live-traffic/wsdot/alerts.json"]);
        let (document, stored_fetched_at) = fixture.document("live-traffic/wsdot/alerts.json");
        assert_eq!(document.provider, "wsdot");
        assert_eq!(document.feed, "alerts");
        assert_eq!(document.fetched_at, FakeClock::UNIX_START + 5);
        // The object's metadata and the document agree on when it was fetched.
        assert_eq!(stored_fetched_at, document.fetched_at);
        assert_eq!(document.events.len(), 2);

        assert_eq!(refreshed.fetched_at, document.fetched_at);
        assert_eq!(refreshed.bytes_in, body.len());
        assert_eq!(
            refreshed.bytes_out,
            fixture
                .sink
                .object("live-traffic/wsdot/alerts.json")
                .expect("an object")
                .0
                .len()
        );
        assert_eq!(
            (refreshed.readings, refreshed.corridors, refreshed.events),
            (0, 0, 2)
        );
        assert_eq!(refreshed.dropped.to_string(), "duplicate_id:1");
        assert!(refreshed.skipped.is_empty());
        assert_eq!(refreshed.inputs_reused, 0);
    }

    #[test]
    fn an_empty_prefix_publishes_at_the_root() {
        let fixture = Fixture::new();
        let context = Context {
            prefix: "",
            ..fixture.context()
        };
        assert_eq!(context.key("wsdot/flow.json"), "wsdot/flow.json");
        assert_eq!(
            fixture.context().key("manifest.json"),
            "live-traffic/manifest.json"
        );
    }

    #[test]
    fn a_failed_download_leaves_the_last_document_in_place() {
        let fixture = Fixture::new();
        let wsdot = Wsdot::new("code".to_owned());
        let feed = feed(&wsdot, "alerts");
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(ALERTS_URL, Ok(&alerts(&[1])));
        fixture
            .upstream
            .respond(ALERTS_URL, Err(FetchError::Status(503)));
        fixture
            .upstream
            .respond(ALERTS_URL, Err(FetchError::Status(429)));
        fixture
            .upstream
            .respond(ALERTS_URL, Err(FetchError::Transport("timeout")));
        refresh(&wsdot, feed, &mut state, &fixture.context()).expect("published");
        let before = fixture.sink.object("live-traffic/wsdot/alerts.json");

        let failure = refresh(&wsdot, feed, &mut state, &fixture.context()).expect_err("failed");
        assert_eq!(
            failure,
            Failure {
                stage: Stage::Download,
                input: Some("data"),
                reason: "get a response: HTTP 503".to_owned(),
                http_status: Some(503),
                refused: false,
            }
        );
        let failure = refresh(&wsdot, feed, &mut state, &fixture.context()).expect_err("failed");
        assert_eq!((failure.http_status, failure.refused), (Some(429), true));
        let failure = refresh(&wsdot, feed, &mut state, &fixture.context()).expect_err("failed");
        assert_eq!(
            (failure.stage, failure.http_status),
            (Stage::Download, None)
        );
        assert_eq!(failure.reason, "get a response: timeout");

        assert_eq!(
            fixture.sink.object("live-traffic/wsdot/alerts.json"),
            before
        );
        assert_eq!(fixture.sink.puts(), 1);
    }

    #[test]
    fn a_malformed_response_leaves_the_last_document_in_place() {
        let fixture = Fixture::new();
        let wsdot = Wsdot::new("code".to_owned());
        let feed = feed(&wsdot, "flow");
        let mut state = FeedState::new(feed);
        // An error page, and an empty list where there are always hundreds of stations.
        fixture
            .upstream
            .respond(FLOW_URL, Ok(b"<html>Service Unavailable</html>"));
        fixture.upstream.respond(FLOW_URL, Ok(b"[]"));
        for _ in 0..2 {
            let failure =
                refresh(&wsdot, feed, &mut state, &fixture.context()).expect_err("failed");
            assert_eq!(failure.stage, Stage::Parse);
            assert!(!failure.refused);
        }
        assert_eq!(fixture.sink.puts(), 0);
    }

    #[test]
    fn a_failed_upload_is_a_failure_and_the_next_refresh_publishes() {
        let fixture = Fixture::new();
        let wsdot = Wsdot::new("code".to_owned());
        let feed = feed(&wsdot, "alerts");
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(ALERTS_URL, Ok(&alerts(&[1])));
        fixture.sink.fail_next(1);
        let failure = refresh(&wsdot, feed, &mut state, &fixture.context()).expect_err("failed");
        assert_eq!(
            (failure.stage, failure.http_status),
            (Stage::Upload, Some(503))
        );
        assert_eq!(failure.reason, "store the object: HTTP 503 SlowDown");
        assert!(fixture.sink.keys().is_empty());
        refresh(&wsdot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.sink.keys(), vec!["live-traffic/wsdot/alerts.json"]);
    }

    fn station_ids(document: &Document) -> Vec<&str> {
        document
            .readings
            .iter()
            .map(|reading| reading.id.as_str())
            .collect()
    }

    #[test]
    fn a_slow_input_is_fetched_once_and_again_when_it_is_old() {
        let fixture = Fixture::new();
        let odot = Odot::new("key".to_owned());
        let feed = feed(&odot, "detectors");
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(ROADWAY_URL, Ok(&roadway(&[1, 2])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[1])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[1, 2])));

        let first = refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(first.inputs_reused, 0);
        assert_eq!(first.dropped.to_string(), "unknown_station:1");
        for _ in 0..5 {
            fixture.clock.advance(Duration::from_mins(2));
            let next = refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
            assert_eq!(next.inputs_reused, 1);
            assert_eq!(next.bytes_in, roadway(&[1, 2]).len());
        }
        assert_eq!(fixture.upstream.requests(ROADWAY_URL), 6);
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 1);
        let (document, _) = fixture.document("live-traffic/odot/detectors.json");
        assert_eq!(station_ids(&document), vec!["1"]);
        // The document is as fresh as its data, not as its inventory.
        assert_eq!(document.fetched_at, FakeClock::UNIX_START + 600);

        fixture.clock.advance(Duration::from_hours(6));
        let later = refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(later.inputs_reused, 0);
        assert!(later.dropped.is_empty());
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 2);
        let (document, _) = fixture.document("live-traffic/odot/detectors.json");
        assert_eq!(station_ids(&document), vec!["1", "2"]);
    }

    #[test]
    fn a_slow_input_that_cannot_be_fetched_at_first_fails_the_refresh() {
        let fixture = Fixture::new();
        let odot = Odot::new("key".to_owned());
        let feed = feed(&odot, "detectors");
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(ROADWAY_URL, Ok(&roadway(&[1])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Err(FetchError::Status(403)));
        let failure = refresh(&odot, feed, &mut state, &fixture.context()).expect_err("failed");
        assert_eq!(failure.stage, Stage::Download);
        assert_eq!(failure.input, Some("inventory"));
        assert!(failure.refused);
        assert_eq!(fixture.sink.puts(), 0);
    }

    #[test]
    fn a_slow_input_that_stops_answering_is_reused_and_retried_with_backoff() {
        let fixture = Fixture::new();
        let odot = Odot::new("key".to_owned());
        let feed = feed(&odot, "detectors");
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(ROADWAY_URL, Ok(&roadway(&[1])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[1])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Err(FetchError::Status(500)));
        fixture
            .upstream
            .respond(INVENTORY_URL, Err(FetchError::Status(500)));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[1, 2])));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");

        // Old enough to refetch; the refetch fails; the copy in hand still serves.
        fixture.clock.advance(Duration::from_hours(6));
        let reused = refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(reused.inputs_reused, 1);
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 2);
        // Within the first retry delay (15 s) it isn't asked again.
        fixture.clock.advance(Duration::from_secs(10));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 2);
        // After it, it is, and fails again: the next wait is 30 s.
        fixture.clock.advance(Duration::from_secs(10));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 3);
        fixture.clock.advance(Duration::from_secs(20));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 3);
        // Then it answers, and the new copy is the one in hand.
        fixture.clock.advance(Duration::from_secs(20));
        let recovered = refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(recovered.inputs_reused, 0);
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 4);
        fixture.clock.advance(Duration::from_mins(2));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 4);
        let (document, _) = fixture.document("live-traffic/odot/detectors.json");
        assert_eq!(station_ids(&document), vec!["1", "2"]);
    }

    #[test]
    fn a_slow_input_that_comes_back_malformed_never_displaces_the_good_copy() {
        let fixture = Fixture::new();
        let odot = Odot::new("key".to_owned());
        let feed = feed(&odot, "detectors");
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(ROADWAY_URL, Ok(&roadway(&[1])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[1])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(b"{\"traffic-detector-list\": []}"));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");

        fixture.clock.advance(Duration::from_hours(6));
        let fell_back = refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fell_back.inputs_reused, 1);
        let (document, _) = fixture.document("live-traffic/odot/detectors.json");
        assert_eq!(station_ids(&document), vec!["1"]);
        assert_eq!(document.fetched_at, FakeClock::UNIX_START + 6 * 3600);
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 2);
        // The bad response wasn't kept: after the retry delay the inventory is asked again.
        fixture.clock.advance(Duration::from_secs(10));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 2);
        fixture.clock.advance(Duration::from_secs(10));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 3);
    }

    #[test]
    fn malformed_data_fails_and_the_slow_input_is_not_asked_for() {
        let fixture = Fixture::new();
        let odot = Odot::new("key".to_owned());
        let feed = feed(&odot, "detectors");
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(ROADWAY_URL, Ok(&roadway(&[1])));
        fixture
            .upstream
            .respond(ROADWAY_URL, Ok(b"{\"statusCode\": 500}"));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[1])));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        let before = fixture.sink.object("live-traffic/odot/detectors.json");
        // Both while the inventory is young and once it is due: the data fails its own check,
        // and the refresh ends there.
        for wait in [Duration::from_mins(2), Duration::from_hours(6)] {
            fixture.clock.advance(wait);
            let failure = refresh(&odot, feed, &mut state, &fixture.context()).expect_err("failed");
            assert_eq!((failure.stage, failure.input), (Stage::Parse, Some("data")));
        }
        for wait in [15, 30, 60, 120, 240, 300, 300] {
            fixture.clock.advance(Duration::from_secs(wait));
            refresh(&odot, feed, &mut state, &fixture.context()).expect_err("failed");
        }
        assert_eq!(
            fixture.sink.object("live-traffic/odot/detectors.json"),
            before
        );
        assert_eq!(fixture.upstream.requests(ROADWAY_URL), 10);
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 1);
    }

    #[test]
    fn a_slow_input_is_downloaded_once_while_the_data_fails_from_the_start() {
        let fixture = Fixture::new();
        let odot = Odot::new("key".to_owned());
        let feed = feed(&odot, "detectors");
        let mut state = FeedState::new(feed);
        for _ in 0..4 {
            fixture
                .upstream
                .respond(ROADWAY_URL, Ok(b"{\"statusCode\": 500}"));
        }
        fixture.upstream.respond(ROADWAY_URL, Ok(&roadway(&[1])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[1])));

        for wait in [0, 15, 30, 60] {
            fixture.clock.advance(Duration::from_secs(wait));
            let failure = refresh(&odot, feed, &mut state, &fixture.context()).expect_err("failed");
            assert_eq!((failure.stage, failure.input), (Stage::Parse, Some("data")));
        }
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 0);
        fixture.clock.advance(Duration::from_secs(120));
        let recovered = refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(recovered.inputs_reused, 0);
        fixture.clock.advance(Duration::from_mins(2));
        let next = refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(next.inputs_reused, 1);
        assert_eq!(fixture.upstream.requests(ROADWAY_URL), 6);
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 1);
        let (document, _) = fixture.document("live-traffic/odot/detectors.json");
        assert_eq!(station_ids(&document), vec!["1"]);
    }

    #[test]
    fn a_slow_input_that_does_not_fit_the_data_is_asked_for_again() {
        let fixture = Fixture::new();
        let odot = Odot::new("key".to_owned());
        let feed = feed(&odot, "detectors");
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(ROADWAY_URL, Ok(&roadway(&[1])));
        // Well formed, but of no station the data has; then the right one.
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[7])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[1])));

        let failure = refresh(&odot, feed, &mut state, &fixture.context()).expect_err("failed");
        assert_eq!((failure.stage, failure.input), (Stage::Parse, None));
        assert!(
            failure.reason.contains("unknown_station:1"),
            "{}",
            failure.reason
        );
        // Either input may be wrong, so the inventory wasn't kept: the next retry asks again.
        fixture.clock.advance(Duration::from_secs(15));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 2);
        let (document, _) = fixture.document("live-traffic/odot/detectors.json");
        assert_eq!(station_ids(&document), vec!["1"]);
    }

    #[test]
    fn a_slow_input_that_fails_its_check_at_first_fails_the_refresh() {
        let fixture = Fixture::new();
        let odot = Odot::new("key".to_owned());
        let feed = feed(&odot, "detectors");
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(ROADWAY_URL, Ok(&roadway(&[1])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(b"{\"traffic-detector-list\": []}"));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[1])));

        let failure = refresh(&odot, feed, &mut state, &fixture.context()).expect_err("failed");
        assert_eq!(
            (failure.stage, failure.input, failure.refused),
            (Stage::Parse, Some("inventory"), false)
        );
        assert!(
            failure.reason.contains("no usable station"),
            "{}",
            failure.reason
        );
        assert_eq!(fixture.sink.puts(), 0);
        // It wasn't kept: the next refresh asks again.
        fixture.clock.advance(Duration::from_secs(15));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 2);
    }

    #[test]
    fn a_slow_input_that_checks_out_but_parses_only_without_it_is_set_aside() {
        let fixture = Fixture::new();
        let odot = Odot::new("key".to_owned());
        let feed = feed(&odot, "detectors");
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(ROADWAY_URL, Ok(&roadway(&[1])));
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[1])));
        // A well-formed inventory that shares no station with the data.
        fixture
            .upstream
            .respond(INVENTORY_URL, Ok(&inventory(&[7])));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");

        fixture.clock.advance(Duration::from_hours(6));
        let fell_back = refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fell_back.inputs_reused, 1);
        let (document, _) = fixture.document("live-traffic/odot/detectors.json");
        assert_eq!(station_ids(&document), vec!["1"]);
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 2);
        // It is backed off from, and asked for again after the retry delay.
        fixture.clock.advance(Duration::from_secs(10));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 2);
        fixture.clock.advance(Duration::from_secs(10));
        refresh(&odot, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(INVENTORY_URL), 3);
    }

    /// A feed whose slow input comes first, which ODOT's doesn't: a body checks unless it is
    /// `bad`, and the two fit when they are equal. `panic` panics in the check, and a slow `boom`
    /// in the parse, as bugs would.
    struct SlowFirst;

    const SLOW_URL: &str = "example.test/slow";
    const FAST_URL: &str = "example.test/fast";

    const SLOW_FIRST: &[Feed] = &[Feed {
        name: "pair",
        kind: valinor_live_traffic::FeedKind::Readings,
        interval: Duration::from_secs(120),
        inputs: &[
            FeedInput {
                name: "slow",
                refresh: Duration::from_hours(6),
            },
            FeedInput::every_time("fast"),
        ],
    }];

    impl Provider for SlowFirst {
        fn name(&self) -> &'static str {
            "test"
        }

        fn feeds(&self) -> &'static [Feed] {
            SLOW_FIRST
        }

        fn request(
            &self,
            _: &str,
            input: &str,
        ) -> Result<valinor_live_traffic::Request, ParseError> {
            Ok(valinor_live_traffic::Request::get(format!(
                "https://example.test/{input}"
            )))
        }

        fn parse(&self, feed: &str, inputs: &[InputBody<'_>]) -> Result<Parsed, ParseError> {
            let body = |name| {
                inputs
                    .iter()
                    .find(|input| input.name == name)
                    .expect("the input")
            };
            let (slow, fast) = (body("slow"), body("fast"));
            assert_ne!(slow.body, b"boom", "a parser bug");
            if slow.body != fast.body {
                return Err(ParseError::Malformed("they don't fit".to_owned()));
            }
            Ok(Parsed {
                document: Document::new("test", feed, fast.fetched_at),
                dropped: Tally::default(),
                skipped: Tally::default(),
            })
        }

        fn check(&self, _: &str, input: InputBody<'_>) -> Result<(), ParseError> {
            assert_ne!(input.body, b"panic", "a checker bug");
            if input.body == b"bad" {
                return Err(ParseError::Malformed("bad".to_owned()));
            }
            Ok(())
        }
    }

    #[test]
    fn a_slow_input_another_input_fails_after_is_unjudged() {
        let fixture = Fixture::new();
        let feed = &SLOW_FIRST[0];
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(SLOW_URL, Ok(b"a"));
        fixture.upstream.respond(SLOW_URL, Ok(b"b"));
        for body in [&b"bad"[..], b"a", b"bad", b"bad", b"a"] {
            fixture.upstream.respond(FAST_URL, Ok(body));
        }

        // With no copy in hand, the unjudged response becomes it: the retry doesn't ask again.
        let failure =
            refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect_err("failed");
        assert_eq!((failure.stage, failure.input), (Stage::Parse, Some("fast")));
        fixture.clock.advance(Duration::from_secs(15));
        refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(SLOW_URL), 1);

        // With a copy in hand, the copy stays (`a` fits the data when it comes back, `b`
        // wouldn't), and the input isn't asked for again for a refresh interval.
        fixture.clock.advance(Duration::from_hours(6));
        refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect_err("failed");
        assert_eq!(fixture.upstream.requests(SLOW_URL), 2);
        fixture.clock.advance(Duration::from_secs(15));
        refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect_err("failed");
        fixture.clock.advance(Duration::from_secs(30));
        let recovered =
            refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(recovered.inputs_reused, 1);
        assert_eq!(fixture.upstream.requests(SLOW_URL), 2);
        fixture
            .clock
            .advance(Duration::from_hours(6) - Duration::from_secs(46));
        refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(SLOW_URL), 2);
        // Then it is, and `b` doesn't fit: it is set aside for the copy in hand.
        fixture.clock.advance(Duration::from_secs(1));
        let set_aside =
            refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(set_aside.inputs_reused, 1);
        assert_eq!(fixture.upstream.requests(SLOW_URL), 3);
    }

    #[test]
    fn a_provider_panic_is_a_rejected_response() {
        let fixture = Fixture::new();
        let feed = &SLOW_FIRST[0];
        let mut state = FeedState::new(feed);
        fixture.upstream.respond(FAST_URL, Ok(b"a"));
        for body in [&b"a"[..], b"panic", b"boom"] {
            fixture.upstream.respond(SLOW_URL, Ok(body));
        }
        refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect("published");

        // A panic in the check: the copy in hand serves, and the input backs off.
        fixture.clock.advance(Duration::from_hours(6));
        let checked = refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(checked.inputs_reused, 1);
        fixture.clock.advance(Duration::from_secs(10));
        refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(fixture.upstream.requests(SLOW_URL), 2);

        // A panic in the parse with the new response: the feed parses with the copy in hand.
        fixture.clock.advance(Duration::from_secs(10));
        let parsed = refresh(&SlowFirst, feed, &mut state, &fixture.context()).expect("published");
        assert_eq!(parsed.inputs_reused, 1);
        assert_eq!(fixture.upstream.requests(SLOW_URL), 3);

        // With no copy to stand in, a panic fails the refresh at the input, not the process.
        let mut fresh_state = FeedState::new(feed);
        let fresh = Fixture::new();
        fresh.upstream.respond(SLOW_URL, Ok(b"panic"));
        fresh.upstream.respond(FAST_URL, Ok(b"a"));
        let failure =
            refresh(&SlowFirst, feed, &mut fresh_state, &fresh.context()).expect_err("failed");
        assert_eq!((failure.stage, failure.input), (Stage::Parse, Some("slow")));
        assert!(failure.reason.contains("panicked"), "{}", failure.reason);
    }
}
