//! The fetcher's threads: one per feed, one for the manifest, and the status report.
//!
//! There are a handful of feeds, each refreshed about once a minute, so a thread apiece
//! with blocking requests is the simplest thing that keeps them independent:
//! a feed that hangs until its timeout delays no other,
//! and a refresh that panics fails like any other refresh (see [`refresh_or_fail`]).

use core::time::Duration;
use std::collections::BTreeMap;
use std::fs;
use std::panic::{self, AssertUnwindSafe};
use std::sync::{Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::Instant;

use tracing::{info, warn};
use valinor_live_traffic::{Feed, MANIFEST_KEY, Manifest, Provider};

use crate::refresh::{Context, Failure, FeedState, Refreshed, Stage, refresh};
use crate::schedule::{Outcome, Schedule, retry_delay};

/// How often the status line is logged.
const REPORT_INTERVAL: Duration = Duration::from_mins(1);
/// How far apart the feeds' first refreshes are, so a start isn't a burst at one provider.
const STAGGER: Duration = Duration::from_secs(2);

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panicking feed thread must not take the others down with a poisoned lock:
    // what the locks guard stays consistent between statements.
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// A request to stop, which wakes every sleeping thread.
#[derive(Default)]
pub struct Shutdown {
    requested: Mutex<bool>,
    wake: Condvar,
}

impl Shutdown {
    /// Asks every thread to stop.
    pub fn request(&self) {
        *lock(&self.requested) = true;
        self.wake.notify_all();
    }

    /// Sleeps until `deadline`, or until a stop is requested. Returns whether one was.
    pub fn sleep_until(&self, deadline: Instant) -> bool {
        let mut requested = lock(&self.requested);
        loop {
            if *requested {
                return true;
            }
            let Some(remaining) = deadline
                .checked_duration_since(Instant::now())
                .filter(|remaining| !remaining.is_zero())
            else {
                return false;
            };
            requested = self
                .wake
                .wait_timeout(requested, remaining)
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
    }
}

/// What the status line reports about one feed.
#[derive(Default)]
struct FeedStatus {
    /// The `fetched_at` of the last published document.
    last_success: Option<i64>,
    /// The seconds between the last two published documents' fetches.
    last_interval: Option<i64>,
    failures: u32,
}

/// What every feed thread tells the status report.
#[derive(Default)]
pub struct Status {
    feeds: Mutex<BTreeMap<(&'static str, &'static str), FeedStatus>>,
    /// Refresh outcomes since the last report: `success`, or the stage that failed.
    outcomes: Mutex<BTreeMap<String, u32>>,
}

impl Status {
    fn register(&self, provider: &'static str, feed: &'static str) {
        lock(&self.feeds).entry((provider, feed)).or_default();
    }

    fn record(
        &self,
        provider: &'static str,
        feed: &'static str,
        result: &Result<Refreshed, Failure>,
        failures: u32,
    ) {
        let outcome = match result {
            Ok(_) => "success".to_owned(),
            Err(failure) => failure.stage.to_string(),
        };
        *lock(&self.outcomes).entry(outcome).or_default() += 1;
        let mut feeds = lock(&self.feeds);
        let status = feeds.entry((provider, feed)).or_default();
        status.failures = failures;
        if let Ok(refreshed) = result {
            status.last_interval = status.last_success.map(|last| refreshed.fetched_at - last);
            status.last_success = Some(refreshed.fetched_at);
        }
    }

    /// The status line's fields, at `unix_now`, clearing the outcomes counted so far.
    fn report(&self, unix_now: i64) -> Report {
        let feeds = lock(&self.feeds);
        let ages: Vec<i64> = feeds
            .values()
            .filter_map(|status| status.last_success)
            .map(|last| (unix_now - last).max(0))
            .collect();
        let outcomes = core::mem::take(&mut *lock(&self.outcomes));
        Report {
            feeds: feeds.len(),
            never_refreshed: feeds.len() - ages.len(),
            failing: feeds.values().filter(|status| status.failures > 0).count(),
            oldest_age_s: ages.iter().copied().max(),
            longest_interval_s: feeds
                .values()
                .filter_map(|status| status.last_interval)
                .max(),
            oldest: feeds
                .iter()
                .filter_map(|(name, status)| Some((status.last_success?, *name)))
                .min()
                .map(|(_, (provider, feed))| format!("{provider}/{feed}")),
            outcomes: if outcomes.is_empty() {
                "-".to_owned()
            } else {
                outcomes
                    .iter()
                    .map(|(outcome, count)| format!("{outcome}:{count}"))
                    .collect::<Vec<_>>()
                    .join(",")
            },
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Report {
    feeds: usize,
    never_refreshed: usize,
    failing: usize,
    oldest_age_s: Option<i64>,
    longest_interval_s: Option<i64>,
    oldest: Option<String>,
    outcomes: String,
}

/// The process's CPU seconds and peak resident kibibytes, where `/proc` tells (Linux).
fn resources() -> (Option<f64>, Option<u64>) {
    // Fields 14 and 15 of /proc/self/stat are user and system time in clock ticks,
    // counted from after the command name, which is in parentheses and may hold spaces.
    // A tick is 1/100 s on every Linux this runs on (USER_HZ).
    let cpu = fs::read_to_string("/proc/self/stat").ok().and_then(|stat| {
        let after_name = stat.rsplit_once(')')?.1;
        let mut fields = after_name.split_ascii_whitespace().skip(11);
        let user: u32 = fields.next()?.parse().ok()?;
        let system: u32 = fields.next()?.parse().ok()?;
        Some(f64::from(user.saturating_add(system)) / 100.0)
    });
    let peak = fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            status
                .lines()
                .find_map(|line| line.strip_prefix("VmHWM:"))?
                .trim()
                .strip_suffix("kB")?
                .trim()
                .parse()
                .ok()
        });
    (cpu, peak)
}

fn or_dash<T: ToString>(value: Option<T>) -> String {
    value.map_or_else(|| "-".to_owned(), |value| value.to_string())
}

fn millis(duration: Duration) -> u128 {
    duration.as_millis()
}

fn log_result(
    provider: &'static str,
    feed: &'static str,
    result: &Result<Refreshed, Failure>,
    failures: u32,
    elapsed: Duration,
    retry_in: Duration,
) {
    match result {
        Ok(refreshed) => {
            info!(
                provider,
                feed,
                fetched_at = refreshed.fetched_at,
                bytes_in = refreshed.bytes_in,
                bytes_out = refreshed.bytes_out,
                readings = refreshed.readings,
                corridors = refreshed.corridors,
                events = refreshed.events,
                dropped = refreshed.dropped.total(),
                dropped_reasons = %refreshed.dropped,
                skipped = refreshed.skipped.total(),
                skipped_reasons = %refreshed.skipped,
                inputs_reused = refreshed.inputs_reused,
                download_ms = millis(refreshed.download),
                parse_ms = millis(refreshed.parse),
                upload_ms = millis(refreshed.upload),
                "refreshed"
            );
            // Dropped records mean the provider sent something this build doesn't understand.
            if !refreshed.dropped.is_empty() {
                warn!(
                    provider,
                    feed,
                    dropped = refreshed.dropped.total(),
                    dropped_reasons = %refreshed.dropped,
                    "records dropped"
                );
            }
        }
        Err(failure) => warn!(
            provider,
            feed,
            stage = %failure.stage,
            input = failure.input.unwrap_or("-"),
            reason = failure.reason,
            http_status = %or_dash(failure.http_status),
            refused = failure.refused,
            failures,
            retry_in_s = retry_in.as_secs(),
            elapsed_ms = millis(elapsed),
            "refresh failed; the last document stays in place"
        ),
    }
}

/// [`refresh`], with a panic made a failed refresh at [`Stage::Panic`].
///
/// A panic is a bug, but it mustn't stop its feed for good while the process lives on,
/// unnoticed by the platform's restarts: the feed backs off and tries again like any failing
/// feed, and the status line counts the panic.
/// A panic in the provider module never gets here: [`refresh`] counts it as a response the
/// provider rejected, so a copy in hand still serves. This catches the rest (the upstream,
/// the sink, the fetcher itself).
/// Catching it is safe because every value the feed's state can hold is a sound one
/// (a copy in hand that passed its check, a failure count, a time to retry at):
/// a panic between two of its assignments leaves it out of date, never inconsistent.
///
/// The panic's message isn't in the failure: [`Failure`] promises to hold no URL or credential,
/// and a message could hold anything. The panic hook has already written it to stderr.
fn refresh_or_fail(
    provider: &dyn Provider,
    feed: &'static Feed,
    state: &mut FeedState,
    context: &Context<'_>,
) -> Result<Refreshed, Failure> {
    panic::catch_unwind(AssertUnwindSafe(|| refresh(provider, feed, state, context)))
        .unwrap_or_else(|_| {
            Err(Failure {
                stage: Stage::Panic,
                input: None,
                reason: "the refresh panicked; its message is the panic logged before this"
                    .to_owned(),
                http_status: None,
                refused: false,
            })
        })
}

/// Refreshes one feed on its schedule until a stop is requested.
fn run_feed(
    provider: &dyn Provider,
    feed: &'static Feed,
    first_due: Instant,
    context: &Context<'_>,
    status: &Status,
    shutdown: &Shutdown,
) {
    let mut schedule = Schedule::new(feed.interval);
    let mut state = FeedState::new(feed);
    let mut due = first_due;
    while !shutdown.sleep_until(due) {
        let started = context.clock.now();
        let result = refresh_or_fail(provider, feed, &mut state, context);
        let finished = context.clock.now();
        let outcome = match &result {
            Ok(_) => Outcome::Succeeded,
            Err(failure) if failure.refused => Outcome::Refused,
            Err(_) => Outcome::Failed,
        };
        due = schedule.next(outcome, started, finished);
        status.record(provider.name(), feed.name, &result, schedule.failures());
        log_result(
            provider.name(),
            feed.name,
            &result,
            schedule.failures(),
            finished.saturating_duration_since(started),
            due.saturating_duration_since(finished),
        );
    }
}

/// Publishes the manifest, retrying with backoff until it is written or a stop is requested.
///
/// The manifest changes only when the set of providers does, which takes a restart,
/// so once per run is "whenever it changes".
fn publish_manifest(manifest: &Manifest, context: &Context<'_>, shutdown: &Shutdown) {
    let body = match serde_json::to_vec(manifest) {
        Ok(body) => body,
        Err(error) => {
            warn!(reason = %error, "manifest not serialized; it stays unpublished");
            return;
        }
    };
    let key = context.key(MANIFEST_KEY);
    let mut failures = 0;
    loop {
        match context.sink.put(&key, &body, context.clock.unix()) {
            Ok(()) => {
                info!(
                    documents = manifest.documents.len(),
                    bytes_out = body.len(),
                    "manifest published"
                );
                return;
            }
            Err(error) => {
                failures += 1;
                let retry_in = retry_delay(failures);
                warn!(
                    reason = %error,
                    failures,
                    retry_in_s = retry_in.as_secs(),
                    "manifest not published"
                );
                if shutdown.sleep_until(Instant::now() + retry_in) {
                    return;
                }
            }
        }
    }
}

/// Logs the status line once a minute until a stop is requested.
fn report(status: &Status, context: &Context<'_>, shutdown: &Shutdown) {
    let mut last_cpu = resources().0;
    let mut next = Instant::now() + REPORT_INTERVAL;
    while !shutdown.sleep_until(next) {
        next += REPORT_INTERVAL;
        let report = status.report(context.clock.unix());
        let (cpu, peak_rss_kib) = resources();
        let cpu_s = cpu.zip(last_cpu).map(|(now, before)| now - before);
        last_cpu = cpu;
        info!(
            feeds = report.feeds,
            never_refreshed = report.never_refreshed,
            failing = report.failing,
            oldest_age_s = %or_dash(report.oldest_age_s),
            oldest = %or_dash(report.oldest),
            longest_interval_s = %or_dash(report.longest_interval_s),
            outcomes = %report.outcomes,
            cpu_s = %or_dash(cpu_s.map(|cpu| format!("{cpu:.2}"))),
            cpu_total_s = %or_dash(cpu.map(|cpu| format!("{cpu:.2}"))),
            peak_rss_kib = %or_dash(peak_rss_kib),
            "status"
        );
    }
}

/// Publishes the manifest and refreshes every feed of `providers` until a stop is requested.
pub fn run(providers: &[Box<dyn Provider>], context: &Context<'_>, shutdown: &Shutdown) {
    let manifest = Manifest::of(providers.iter().map(AsRef::as_ref));
    let status = Status::default();
    let start = Instant::now();
    thread::scope(|scope| {
        scope.spawn(|| publish_manifest(&manifest, context, shutdown));
        let mut first_due = start;
        for provider in providers {
            for feed in provider.feeds() {
                status.register(provider.name(), feed.name);
                let status = &status;
                let provider = provider.as_ref();
                scope.spawn(move || run_feed(provider, feed, first_due, context, status, shutdown));
                first_due += STAGGER;
            }
        }
        report(&status, context, shutdown);
    });
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    use valinor_live_traffic::providers::wsdot::Wsdot;
    use valinor_live_traffic::{Request, Tally};

    use super::*;
    use crate::refresh::testing::{FakeClock, FakeUpstream};
    use crate::sink::testing::Memory;
    use crate::upstream::{FetchError, Upstream};

    fn refreshed(fetched_at: i64) -> Refreshed {
        Refreshed {
            fetched_at,
            bytes_in: 0,
            bytes_out: 0,
            readings: 0,
            corridors: 0,
            events: 0,
            dropped: Tally::default(),
            skipped: Tally::default(),
            inputs_reused: 0,
            download: Duration::ZERO,
            parse: Duration::ZERO,
            upload: Duration::ZERO,
        }
    }

    fn failed(stage: Stage) -> Result<Refreshed, Failure> {
        Err(Failure {
            stage,
            input: None,
            reason: String::new(),
            http_status: None,
            refused: false,
        })
    }

    #[test]
    fn the_status_counts_feeds_ages_and_outcomes() {
        let status = Status::default();
        status.register("wsdot", "flow");
        status.register("wsdot", "alerts");
        status.register("odot", "incidents");
        assert_eq!(
            status.report(1_000),
            Report {
                feeds: 3,
                never_refreshed: 3,
                failing: 0,
                oldest_age_s: None,
                longest_interval_s: None,
                oldest: None,
                outcomes: "-".to_owned(),
            }
        );
        status.record("wsdot", "flow", &Ok(refreshed(900)), 0);
        status.record("wsdot", "flow", &Ok(refreshed(990)), 0);
        status.record("wsdot", "alerts", &Ok(refreshed(940)), 0);
        status.record("wsdot", "alerts", &failed(Stage::Download), 1);
        status.record("odot", "incidents", &failed(Stage::Parse), 2);
        assert_eq!(
            status.report(1_000),
            Report {
                feeds: 3,
                never_refreshed: 1,
                failing: 2,
                oldest_age_s: Some(60),
                longest_interval_s: Some(90),
                oldest: Some("wsdot/alerts".to_owned()),
                outcomes: "download:1,parse:1,success:3".to_owned(),
            }
        );
        // Outcomes are per report; the rest carries over.
        let next = status.report(1_010);
        assert_eq!(next.outcomes, "-");
        assert_eq!(next.oldest_age_s, Some(70));
        // A recovery clears the failing count.
        status.record("wsdot", "alerts", &Ok(refreshed(1_005)), 0);
        assert_eq!(status.report(1_010).failing, 1);
    }

    #[test]
    fn a_requested_shutdown_ends_a_sleep_at_once() {
        let shutdown = Arc::new(Shutdown::default());
        assert!(!shutdown.sleep_until(Instant::now()));
        assert!(!shutdown.sleep_until(Instant::now() + Duration::from_millis(5)));
        let sleeper = {
            let shutdown = Arc::clone(&shutdown);
            thread::spawn(move || {
                let started = Instant::now();
                let stopped = shutdown.sleep_until(started + Duration::from_mins(1));
                (stopped, started.elapsed())
            })
        };
        shutdown.request();
        let (stopped, slept) = sleeper.join().expect("the sleeper");
        assert!(stopped);
        assert!(slept < Duration::from_secs(30), "{slept:?}");
        assert!(shutdown.sleep_until(Instant::now() + Duration::from_mins(1)));
    }

    #[test]
    fn resources_are_read_on_linux() {
        let (cpu, peak) = resources();
        if cfg!(target_os = "linux") {
            assert!(cpu.is_some_and(|cpu| cpu >= 0.0));
            assert!(peak.is_some_and(|peak| peak > 0));
        }
    }

    #[test]
    fn the_manifest_is_published_once_storage_accepts_it() {
        let upstream = FakeUpstream::default();
        let sink = Memory::default();
        let clock = FakeClock::new();
        let context = Context {
            upstream: &upstream,
            sink: &sink,
            clock: &clock,
            prefix: "live-traffic",
        };
        let wsdot = Wsdot::new("code".to_owned());
        let manifest = Manifest::of([&wsdot as &dyn Provider]);
        publish_manifest(&manifest, &context, &Shutdown::default());
        let (body, _) = sink
            .object("live-traffic/manifest.json")
            .expect("the manifest");
        assert_eq!(Manifest::from_json(&body), Ok(manifest.clone()));

        // A failure is retried after the backoff; a stop during the wait ends it.
        let sink = Memory::default();
        sink.fail_next(usize::MAX);
        let context = Context {
            sink: &sink,
            ..context
        };
        let shutdown = Shutdown::default();
        thread::scope(|scope| {
            scope.spawn(|| publish_manifest(&manifest, &context, &shutdown));
            while sink.puts() == 0 {
                thread::yield_now();
            }
            shutdown.request();
        });
        assert_eq!(sink.puts(), 1);
        assert!(sink.keys().is_empty());
    }

    /// An upstream whose first request panics, as a bug in it would, and which then answers
    /// every request with an empty list (a quiet day for WSDOT's alerts).
    #[derive(Default)]
    struct PanicsOnce {
        requests: AtomicUsize,
    }

    impl Upstream for PanicsOnce {
        fn get(&self, _: &Request) -> Result<Vec<u8>, FetchError> {
            assert_ne!(
                self.requests.fetch_add(1, Ordering::Relaxed),
                0,
                "an upstream bug"
            );
            Ok(b"[]".to_vec())
        }
    }

    #[test]
    fn a_refresh_that_panics_fails_and_the_feed_carries_on() {
        let upstream = PanicsOnce::default();
        let sink = Memory::default();
        let clock = FakeClock::new();
        let context = Context {
            upstream: &upstream,
            sink: &sink,
            clock: &clock,
            prefix: "live-traffic",
        };
        let wsdot = Wsdot::new("code".to_owned());
        let feed = wsdot
            .feeds()
            .iter()
            .find(|feed| feed.name == "alerts")
            .expect("the feed");
        let mut state = FeedState::new(feed);
        let failure = refresh_or_fail(&wsdot, feed, &mut state, &context).expect_err("a failure");
        assert_eq!(
            (
                failure.stage,
                failure.input,
                failure.http_status,
                failure.refused
            ),
            (Stage::Panic, None, None, false)
        );
        refresh_or_fail(&wsdot, feed, &mut state, &context).expect("published");
        assert_eq!(sink.keys(), vec!["live-traffic/wsdot/alerts.json"]);

        // And the feed's loop goes through it: its thread lives, and the panic is counted.
        let upstream = PanicsOnce::default();
        let context = Context {
            upstream: &upstream,
            ..context
        };
        let status = Status::default();
        let shutdown = Shutdown::default();
        let counted = thread::scope(|scope| {
            let feed_thread = scope.spawn(|| {
                run_feed(&wsdot, feed, Instant::now(), &context, &status, &shutdown);
            });
            let deadline = Instant::now() + Duration::from_secs(30);
            while lock(&status.outcomes).is_empty() && Instant::now() < deadline {
                thread::sleep(Duration::from_millis(5));
            }
            let counted = status.report(0).outcomes;
            // The feed is backing off (15 s) when the stop comes, so its thread ends at once.
            shutdown.request();
            assert!(feed_thread.join().is_ok(), "the feed thread panicked");
            counted
        });
        assert_eq!(counted, "panic:1");
        assert_eq!(status.report(0).failing, 1);
    }

    #[test]
    fn feeds_run_independently_until_shutdown() {
        let upstream = FakeUpstream::default();
        upstream.respond("GetAlertsAsJson?AccessCode=code", Ok(b"[]"));
        // Flow never answers properly, and travel times are refused: neither stops alerts.
        upstream.respond("GetTrafficFlowsAsJson?AccessCode=code", Ok(b"oops"));
        upstream.respond(
            "GetTravelTimesAsJson?AccessCode=code",
            Err(FetchError::Status(429)),
        );
        let sink = Memory::default();
        let clock = FakeClock::new();
        let context = Context {
            upstream: &upstream,
            sink: &sink,
            clock: &clock,
            prefix: "live-traffic",
        };
        let providers: Vec<Box<dyn Provider>> = vec![Box::new(Wsdot::new("code".to_owned()))];
        let shutdown = Shutdown::default();
        thread::scope(|scope| {
            scope.spawn(|| run(&providers, &context, &shutdown));
            // The third feed's first refresh is staggered by a few seconds.
            let deadline = Instant::now() + Duration::from_secs(30);
            while (sink.keys().len() < 2
                || upstream.requests("GetTravelTimesAsJson?AccessCode=code") == 0)
                && Instant::now() < deadline
            {
                thread::sleep(Duration::from_millis(20));
            }
            shutdown.request();
        });
        assert_eq!(
            sink.keys(),
            vec![
                "live-traffic/manifest.json",
                "live-traffic/wsdot/alerts.json"
            ]
        );
        // One request each: the failing feeds are backing off, not spinning.
        assert_eq!(
            upstream.requests("GetTrafficFlowsAsJson?AccessCode=code"),
            1
        );
        assert_eq!(upstream.requests("GetTravelTimesAsJson?AccessCode=code"), 1);
    }
}
