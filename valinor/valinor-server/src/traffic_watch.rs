//! Watching the live traffic extract's update stamps, to log when live traffic goes stale
//! and when it recovers.
//!
//! With `--traffic-max-age-secs` (or the config's `mjolnir.valinor_traffic_max_age_secs`),
//! the router ignores a traffic tile stamped longer ago than that, so if whatever writes the
//! extract (`valinor-live-traffic-conflate`) stops, `auto_traffic` routes quietly become `auto`
//! routes once the max age passes. This module makes that visible in the log.
//! Every [`CHECK_EVERY`], on a thread of its own (off the async runtime's workers and off
//! every request's path), it reads the stamps through
//! [`valinor_router::tiles::TileSets::traffic_stamps`] and logs only what changed:
//!
//! - at the first check, which of the three states the extract is in: fresh, stale,
//!   or no stamps yet (a newly made extract, or one the conflator has just reset);
//! - a warning when it goes from fresh to stale, and a line when it is fresh again;
//! - a line when it loses its stamps: the conflator zeroes them when it resets the extract
//!   as it starts, so this is what a conflator restart looks like;
//! - a warning if it still isn't fresh [`GRACE_SECS`] after the router started, or after its
//!   stamps were reset: a router and conflator started together are briefly not fresh, which
//!   is no cause for a warning, but a router beside a dead conflator would otherwise never
//!   log one (it never sees fresh go stale);
//! - a summary every [`SUMMARY_EVERY_SECS`], so that a healthy log has a heartbeat:
//!   the newest stamp's age, how many tiles are stamped, and how many of those are past
//!   the max age.
//!
//! The conflator stamps only the tiles it writes, so the newest stamp of all says whether it
//! is alive, and a tile never stamped (0) is one it never wrote: such tiles aren't counted as
//! past the max age. A conflator with nothing to write (every document stale) stamps nothing,
//! and is reported stale once the max age passes, which is what its router then serves.
//!
//! Reading all of a planet's stamps takes 45 to 100 ms (210,000 tiles, a page each), so the
//! first check, every summary, and every check that doesn't find the extract fresh read them
//! all; the other checks read only the tiles stamped at the last full read (a few hundred for
//! a regional conflator, microseconds). The newest stamp among those is never newer than the
//! newest of all, so a fresh answer from them is right, and any other answer is confirmed by
//! a full read before it is logged.
//!
//! Without a max age the stamps don't matter (mainline never reads them),
//! and nothing is checked or logged.
//!
//! [`Watch`] decides what to log, as a pure function of the state found at each check
//! and the time, and [`line`] words it; [`check`] does one check, and [`spawn`] runs checks.

use core::time::Duration;
use std::sync::Arc;
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use anyhow::Context;
use tracing::{Level, info, warn};
use valhalla_graphtile::GraphId;
use valinor_router::Router;
use valinor_router::tiles::TrafficStamps;

/// How often the stamps are checked.
pub(crate) const CHECK_EVERY: Duration = Duration::from_secs(30);

/// How often a summary is logged, in seconds, whatever the state.
pub(crate) const SUMMARY_EVERY_SECS: u64 = 600;

/// How long live traffic may take to become fresh, in seconds, after the router starts or
/// after the conflator resets the extract, before a warning is logged.
///
/// A conflator's start (surveying the tiles, resetting the extract, and the static match)
/// takes about a minute on a planet with a warm cache; five minutes leaves room for a cold
/// one without leaving a dead conflator unremarked for long.
pub(crate) const GRACE_SECS: u64 = 300;

/// What the stamps say about the extract.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Health {
    /// No tile has a stamp: a newly made extract whose writer hasn't written a record yet
    /// (or a writer that never stamps). Routes get no live traffic.
    NoStamps,
    /// The newest stamp is within the max age: the writer is alive.
    Fresh,
    /// The newest stamp is past the max age: the writer has stopped, or has had nothing to
    /// write for that long, and routes get no live traffic.
    Stale,
}

impl Health {
    /// The extract's state by its stamps.
    pub(crate) fn of(stamps: &TrafficStamps) -> Self {
        if stamps.newest.is_none() {
            Self::NoStamps
        } else if stamps.is_stale() {
            Self::Stale
        } else {
            Self::Fresh
        }
    }
}

/// Something to log after a check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Note {
    /// The first check after start, and what it found.
    First(Health),
    /// The state changed since the last check.
    Became {
        /// The state at the last check.
        from: Health,
        /// The state now.
        to: Health,
    },
    /// The periodic summary, and the state now.
    Summary(Health),
    /// Live traffic still isn't fresh [`GRACE_SECS`] or more after the router started
    /// or the extract's stamps were reset.
    NotFresh {
        /// The state now.
        health: Health,
        /// What started the wait.
        after: Wait,
        /// How long ago that was, in seconds.
        seconds: u64,
    },
}

/// What a wait for fresh live traffic began with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    /// The router's start (its first check).
    Start,
    /// The extract losing its stamps: the conflator reset it.
    Reset,
}

/// What the checks have seen so far: enough to log transitions only.
#[derive(Debug, Default)]
pub(crate) struct Watch {
    /// The state at the last check (`None` before the first).
    last: Option<Health>,
    /// When the last summary (or the first check's line) was logged, in Unix seconds.
    last_summary: u64,
    /// A wait for fresh live traffic not yet warned about: what began it, and when
    /// (Unix seconds). Cleared when live traffic is fresh, or once warned about.
    waiting: Option<(Wait, u64)>,
}

impl Watch {
    /// Whether a check at `now` logs a summary (or is the first check),
    /// whatever it finds.
    pub(crate) fn summary_due(&self, now: u64) -> bool {
        self.last.is_none() || now.saturating_sub(self.last_summary) >= SUMMARY_EVERY_SECS
    }

    /// What to log for a check at `now` (Unix seconds) that found `health`:
    /// the first check's line, or a change of state, a warning when a wait for fresh live
    /// traffic passes [`GRACE_SECS`], and a summary when one is due
    /// (one per [`SUMMARY_EVERY_SECS`] after the first check's line; a change of state
    /// doesn't move the schedule).
    pub(crate) fn observe(&mut self, health: Health, now: u64) -> Vec<Note> {
        let summary_due = self.summary_due(now);
        let Some(last) = self.last.replace(health) else {
            self.last_summary = now;
            self.waiting = (health != Health::Fresh).then_some((Wait::Start, now));
            return vec![Note::First(health)];
        };
        let mut notes = Vec::new();
        if last != health {
            notes.push(Note::Became {
                from: last,
                to: health,
            });
            self.waiting = match health {
                // A reset starts the wait over: the conflator is alive, and starting again.
                Health::NoStamps => Some((Wait::Reset, now)),
                // Fresh ends the wait; going stale is warned about as it happens.
                Health::Fresh | Health::Stale => None,
            };
        }
        if let Some((after, since)) = self.waiting {
            let seconds = now.saturating_sub(since);
            if seconds >= GRACE_SECS {
                self.waiting = None;
                notes.push(Note::NotFresh {
                    health,
                    after,
                    seconds,
                });
            }
        }
        if summary_due {
            self.last_summary = now;
            notes.push(Note::Summary(health));
        }
        notes
    }
}

/// The age of a stamp for a log line.
fn age(seconds: Option<u64>) -> String {
    seconds.map_or_else(|| "none".to_owned(), |seconds| format!("{seconds} s"))
}

/// The extract's state, in words.
fn describe(health: Health, stamps: &TrafficStamps) -> String {
    match health {
        Health::Fresh => format!(
            "fresh: newest tile stamp {} old (max age {} s); {} of {} tiles stamped, {} of them \
             past the max age",
            age(stamps.newest_age()),
            stamps.max_age,
            stamps.stamped.len(),
            stamps.tiles,
            stamps.past_max_age
        ),
        Health::Stale => format!(
            "stale: newest tile stamp {} old, past the {} s max age ({} of {} tiles stamped), \
             so routes get no live traffic until the conflator writes the extract again",
            age(stamps.newest_age()),
            stamps.max_age,
            stamps.stamped.len(),
            stamps.tiles
        ),
        Health::NoStamps => format!(
            "no stamps yet: none of {} tiles has been stamped, so routes get no live traffic \
             until the conflator writes its first records",
            stamps.tiles
        ),
    }
}

/// The level and words of a note, for the stamps the check read in `took`.
pub(crate) fn line(note: Note, stamps: &TrafficStamps, took: Duration) -> (Level, String) {
    match note {
        Note::First(health) => (
            Level::INFO,
            format!("live traffic at start: {}", describe(health, stamps)),
        ),
        Note::Became {
            to: Health::Stale, ..
        } => (
            Level::WARN,
            format!(
                "live traffic went stale: the newest tile stamp is {} old, past the {} s max \
                 age, so routes get no live traffic; has the conflator stopped, or are all of \
                 its documents stale?",
                age(stamps.newest_age()),
                stamps.max_age
            ),
        ),
        Note::Became {
            to: Health::NoStamps,
            ..
        } => (
            Level::INFO,
            format!(
                "live traffic has no stamps: none of {} tiles has a stamp now, as after the \
                 conflator resets the extract when it starts, so routes get no live traffic \
                 until it writes records again",
                stamps.tiles
            ),
        ),
        Note::Became {
            from,
            to: Health::Fresh,
        } => (
            Level::INFO,
            format!(
                "live traffic is fresh {}: newest tile stamp {} old (max age {} s)",
                if from == Health::NoStamps {
                    "(the conflator's first stamps)"
                } else {
                    "again"
                },
                age(stamps.newest_age()),
                stamps.max_age
            ),
        ),
        Note::NotFresh {
            health,
            after,
            seconds,
        } => (
            Level::WARN,
            format!(
                "live traffic isn't fresh {seconds} s after {}: {}; is the conflator running, \
                 and writing this extract?",
                match after {
                    Wait::Start => "the router started",
                    Wait::Reset => "the conflator reset the extract",
                },
                describe(health, stamps)
            ),
        ),
        Note::Summary(health) => (
            Level::INFO,
            format!(
                "live traffic: {}{}; checked in {:.1} ms",
                describe(health, stamps),
                // Only a stamped tile has an oldest stamp.
                stamps
                    .oldest_age()
                    .map_or_else(String::new, |seconds| format!(
                        "; oldest stamp {seconds} s old"
                    )),
                took.as_secs_f64() * 1000.0
            ),
        ),
    }
}

/// What the checks keep between them: what to log, and which tiles to read.
#[derive(Debug, Default)]
pub(crate) struct Checker {
    watch: Watch,
    /// The tiles stamped at the last full read.
    stamped: Vec<GraphId>,
}

/// One check at `now` (Unix seconds): the lines to log, if any.
/// Nothing without a traffic extract and a max age.
///
/// It reads the tiles stamped at the last full read, unless this check logs a summary;
/// unless those say the extract is fresh, it reads every tile (see the [module docs](self)).
pub(crate) fn check(router: &Router, checker: &mut Checker, now: u64) -> Vec<(Level, String)> {
    let started = Instant::now();
    let tiles = router.tiles();
    let quick = if checker.stamped.is_empty() || checker.watch.summary_due(now) {
        None
    } else {
        tiles
            .traffic_stamps_of(now, &checker.stamped)
            .filter(|stamps| Health::of(stamps) == Health::Fresh)
    };
    let stamps = if let Some(stamps) = quick {
        stamps
    } else {
        let Some(stamps) = tiles.traffic_stamps(now) else {
            return Vec::new();
        };
        checker.stamped.clone_from(&stamps.stamped);
        stamps
    };
    let took = started.elapsed();
    checker
        .watch
        .observe(Health::of(&stamps), now)
        .into_iter()
        .map(|note| line(note, &stamps, took))
        .collect()
}

/// The system clock in Unix seconds (0 before the epoch).
fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// Checks every [`CHECK_EVERY`], from now on, on a thread of its own, for as long as the
/// process runs. It does nothing unless the router has a traffic extract with a max age.
///
/// # Errors
///
/// Fails if the thread can't be started.
pub(crate) fn spawn(router: Arc<Router>) -> anyhow::Result<()> {
    if router.tiles().traffic_max_age().is_none() {
        return Ok(());
    }
    std::thread::Builder::new()
        .name("live-traffic-watch".to_owned())
        .spawn(move || {
            let mut checker = Checker::default();
            loop {
                for (level, text) in check(&router, &mut checker, unix_now()) {
                    if level == Level::WARN {
                        warn!("{text}");
                    } else {
                        info!("{text}");
                    }
                }
                std::thread::sleep(CHECK_EVERY);
            }
        })
        .context("start the live traffic watch thread")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use valhalla_graphtile::tile_provider::TrafficTileProvider;
    use valinor_router::RouterConfig;

    /// Stamps of 209,958 tiles, `stamped` of them stamped at `newest`.
    fn stamps(newest: Option<u64>, stamped: usize, past_max_age: usize) -> TrafficStamps {
        let tile = GraphId::try_from_components(2, 1, 0).unwrap();
        TrafficStamps {
            now: 10_000,
            max_age: 300,
            tiles: 209_958,
            stamped: vec![tile; stamped],
            newest,
            oldest: newest,
            past_max_age,
        }
    }

    #[test]
    fn health_follows_the_newest_stamp() {
        assert_eq!(Health::of(&stamps(None, 0, 0)), Health::NoStamps);
        assert_eq!(Health::of(&stamps(Some(9_700), 3, 0)), Health::Fresh);
        assert_eq!(Health::of(&stamps(Some(9_699), 3, 3)), Health::Stale);
        // A clock ahead of ours is fresh.
        assert_eq!(Health::of(&stamps(Some(10_060), 3, 0)), Health::Fresh);
    }

    #[test]
    fn logs_transitions_only_and_a_summary_every_ten_minutes() {
        let mut watch = Watch::default();
        let t0 = 1_796_800_000;
        assert!(watch.summary_due(t0));
        // Start: fresh.
        assert_eq!(
            watch.observe(Health::Fresh, t0),
            [Note::First(Health::Fresh)]
        );
        // Nothing while nothing changes.
        for step in 1..20 {
            assert!(!watch.summary_due(t0 + step * 30));
            assert_eq!(watch.observe(Health::Fresh, t0 + step * 30), []);
        }
        // The conflator stops: one warning, then quiet.
        assert_eq!(
            watch.observe(Health::Stale, t0 + 600 - 30),
            [Note::Became {
                from: Health::Fresh,
                to: Health::Stale
            }]
        );
        // The ten-minute summary comes on its schedule, whatever the state.
        assert!(watch.summary_due(t0 + 600));
        assert_eq!(
            watch.observe(Health::Stale, t0 + 600),
            [Note::Summary(Health::Stale)]
        );
        assert_eq!(watch.observe(Health::Stale, t0 + 630), []);
        // Fresh again: one line; a change and a due summary come together.
        assert_eq!(
            watch.observe(Health::Fresh, t0 + 1200),
            [
                Note::Became {
                    from: Health::Stale,
                    to: Health::Fresh
                },
                Note::Summary(Health::Fresh)
            ]
        );
        assert_eq!(watch.observe(Health::Fresh, t0 + 1230), []);
        assert_eq!(watch.observe(Health::Fresh, t0 + 1799), []);
        assert_eq!(
            watch.observe(Health::Fresh, t0 + 1800),
            [Note::Summary(Health::Fresh)]
        );
    }

    #[test]
    fn a_new_extract_has_no_stamps_until_the_first_records() {
        let mut watch = Watch::default();
        let t0 = 1_796_800_000;
        assert_eq!(
            watch.observe(Health::NoStamps, t0),
            [Note::First(Health::NoStamps)]
        );
        // Twenty minutes without records (a cold planet start once took that long):
        // one warning when the grace passes, then only the heartbeat.
        let mut notes = Vec::new();
        for step in 1..=40 {
            notes.extend(watch.observe(Health::NoStamps, t0 + step * 30));
        }
        assert_eq!(
            notes,
            [
                Note::NotFresh {
                    health: Health::NoStamps,
                    after: Wait::Start,
                    seconds: GRACE_SECS
                },
                Note::Summary(Health::NoStamps),
                Note::Summary(Health::NoStamps)
            ]
        );
        // The first cycle with records ends.
        assert_eq!(
            watch.observe(Health::Fresh, t0 + 1230),
            [Note::Became {
                from: Health::NoStamps,
                to: Health::Fresh
            }]
        );
    }

    #[test]
    fn warns_once_if_not_fresh_within_the_grace_after_start() {
        let t0 = 1_796_800_000;
        for health in [Health::Stale, Health::NoStamps] {
            // Beside a dead conflator: said at start, warned once after the grace.
            let mut watch = Watch::default();
            assert_eq!(watch.observe(health, t0), [Note::First(health)]);
            assert_eq!(watch.observe(health, t0 + GRACE_SECS - 1), []);
            assert_eq!(
                watch.observe(health, t0 + GRACE_SECS),
                [Note::NotFresh {
                    health,
                    after: Wait::Start,
                    seconds: GRACE_SECS
                }]
            );
            assert_eq!(watch.observe(health, t0 + GRACE_SECS + 30), []);
            // A late recovery is said as usual.
            assert_eq!(
                watch.observe(Health::Fresh, t0 + 400),
                [Note::Became {
                    from: health,
                    to: Health::Fresh
                }]
            );
        }

        // Started together with the conflator: stale, then reset, then fresh, all within
        // the grace, and no warning.
        let mut watch = Watch::default();
        assert_eq!(
            watch.observe(Health::Stale, t0),
            [Note::First(Health::Stale)]
        );
        assert_eq!(
            watch.observe(Health::NoStamps, t0 + 30),
            [Note::Became {
                from: Health::Stale,
                to: Health::NoStamps
            }]
        );
        assert_eq!(
            watch.observe(Health::Fresh, t0 + 90),
            [Note::Became {
                from: Health::NoStamps,
                to: Health::Fresh
            }]
        );
        for step in 4..40 {
            assert!(
                watch
                    .observe(Health::Fresh, t0 + step * 30)
                    .iter()
                    .all(|note| matches!(note, Note::Summary(_)))
            );
        }

        // Fresh at start: no wait at all.
        let mut watch = Watch::default();
        assert_eq!(
            watch.observe(Health::Fresh, t0),
            [Note::First(Health::Fresh)]
        );
        assert_eq!(watch.observe(Health::Fresh, t0 + GRACE_SECS), []);
    }

    #[test]
    fn a_conflator_restart_is_a_line_and_a_stuck_one_a_warning() {
        let t0 = 1_796_800_000;
        let mut watch = Watch::default();
        assert_eq!(
            watch.observe(Health::Fresh, t0),
            [Note::First(Health::Fresh)]
        );
        // The conflator restarts and resets the extract: a line, not a warning.
        assert_eq!(
            watch.observe(Health::NoStamps, t0 + 30),
            [Note::Became {
                from: Health::Fresh,
                to: Health::NoStamps
            }]
        );
        assert_eq!(
            line(
                Note::Became {
                    from: Health::Fresh,
                    to: Health::NoStamps
                },
                &stamps(None, 0, 0),
                Duration::ZERO
            )
            .0,
            Level::INFO
        );
        // It gets stuck before its first cycle: one warning after the grace, counted from
        // the reset.
        assert_eq!(
            watch.observe(Health::NoStamps, t0 + 30 + GRACE_SECS - 1),
            []
        );
        assert_eq!(
            watch.observe(Health::NoStamps, t0 + 30 + GRACE_SECS),
            [Note::NotFresh {
                health: Health::NoStamps,
                after: Wait::Reset,
                seconds: GRACE_SECS
            }]
        );
        assert_eq!(
            watch.observe(Health::NoStamps, t0 + 30 + GRACE_SECS + 30),
            []
        );

        // Going stale after being fresh is warned at once, and not again after a grace.
        let mut watch = Watch::default();
        watch.observe(Health::Fresh, t0);
        assert_eq!(
            watch.observe(Health::Stale, t0 + 30),
            [Note::Became {
                from: Health::Fresh,
                to: Health::Stale
            }]
        );
        for step in 2..20 {
            assert!(
                watch
                    .observe(Health::Stale, t0 + step * 30)
                    .iter()
                    .all(|note| matches!(note, Note::Summary(_)))
            );
        }
    }

    #[test]
    fn lines_name_the_state_and_the_ages() {
        let took = Duration::from_micros(400);
        let (level, text) = line(Note::First(Health::NoStamps), &stamps(None, 0, 0), took);
        assert_eq!(level, Level::INFO);
        assert_eq!(
            text,
            "live traffic at start: no stamps yet: none of 209958 tiles has been stamped, so \
             routes get no live traffic until the conflator writes its first records"
        );
        let (level, text) = line(
            Note::Became {
                from: Health::Fresh,
                to: Health::Stale,
            },
            &stamps(Some(9_669), 412, 412),
            took,
        );
        assert_eq!(level, Level::WARN);
        assert_eq!(
            text,
            "live traffic went stale: the newest tile stamp is 331 s old, past the 300 s max \
             age, so routes get no live traffic; has the conflator stopped, or are all of its \
             documents stale?"
        );
        let (level, text) = line(
            Note::Became {
                from: Health::Stale,
                to: Health::Fresh,
            },
            &stamps(Some(9_995), 412, 0),
            took,
        );
        assert_eq!(level, Level::INFO);
        assert_eq!(
            text,
            "live traffic is fresh again: newest tile stamp 5 s old (max age 300 s)"
        );
        let (level, text) = line(
            Note::NotFresh {
                health: Health::NoStamps,
                after: Wait::Start,
                seconds: 300,
            },
            &stamps(None, 0, 0),
            took,
        );
        assert_eq!(level, Level::WARN);
        assert_eq!(
            text,
            "live traffic isn't fresh 300 s after the router started: no stamps yet: none of \
             209958 tiles has been stamped, so routes get no live traffic until the conflator \
             writes its first records; is the conflator running, and writing this extract?"
        );
        let (level, text) = line(
            Note::NotFresh {
                health: Health::Stale,
                after: Wait::Reset,
                seconds: 330,
            },
            &stamps(Some(9_000), 412, 412),
            took,
        );
        assert_eq!(level, Level::WARN);
        assert!(
            text.starts_with(
                "live traffic isn't fresh 330 s after the conflator reset the extract: stale: \
                 newest tile stamp 1000 s old"
            ),
            "{text}"
        );
        let (level, text) = line(
            Note::Summary(Health::Fresh),
            &stamps(Some(9_988), 412, 3),
            took,
        );
        assert_eq!(level, Level::INFO);
        assert_eq!(
            text,
            "live traffic: fresh: newest tile stamp 12 s old (max age 300 s); 412 of 209958 \
             tiles stamped, 3 of them past the max age; oldest stamp 12 s old; checked in 0.4 ms"
        );
        let (level, text) = line(Note::Summary(Health::NoStamps), &stamps(None, 0, 0), took);
        assert_eq!(level, Level::INFO);
        assert_eq!(
            text,
            "live traffic: no stamps yet: none of 209958 tiles has been stamped, so routes get no \
             live traffic until the conflator writes its first records; checked in 0.4 ms"
        );
    }

    /// A copy of the fixture traffic extract with every stamp at 0, removed when dropped.
    struct Extract {
        _directory: tempfile::TempDir,
        path: PathBuf,
        writer: TrafficTileProvider<true>,
    }

    impl Extract {
        fn new() -> Self {
            let directory = tempfile::tempdir().unwrap();
            let path = directory.path().join("traffic.tar");
            let fixtures =
                PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures");
            std::fs::copy(fixtures.join("andorra-traffic.tar"), &path).unwrap();
            let writer = TrafficTileProvider::new_mutable(&path).unwrap();
            let extract = Self {
                _directory: directory,
                path,
                writer,
            };
            for tile in extract.tiles() {
                extract.stamp(tile, 0);
            }
            extract
        }

        fn tiles(&self) -> Vec<GraphId> {
            let mut tiles: Vec<GraphId> = self.writer.tile_ids().copied().collect();
            tiles.sort_unstable_by_key(GraphId::value);
            tiles
        }

        fn stamp(&self, tile: GraphId, seconds: u64) {
            // SAFETY: Only this test writes the copy, a whole word at a time.
            unsafe { self.writer.set_last_update(tile, seconds) }.unwrap();
        }
    }

    fn router(extract: &Extract, max_age: Option<u64>) -> Router {
        let fixtures =
            PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../valhalla-graphtile/fixtures");
        Router::open_with_traffic(
            RouterConfig {
                traffic_max_age_secs: max_age,
                ..RouterConfig::default()
            },
            &[fixtures.join("andorra-tiles.tar")],
            None,
            Some(&extract.path),
        )
        .unwrap()
    }

    #[test]
    fn checks_an_extract_as_its_writer_stamps_it() {
        let extract = Extract::new();
        let tiles = extract.tiles();
        let count = tiles.len();
        assert!(count >= 2, "{tiles:?}");
        let t0 = 1_796_800_000;

        // Without a max age, nothing is checked or logged.
        let mut checker = Checker::default();
        assert!(check(&router(&extract, None), &mut checker, t0).is_empty());

        let router = router(&extract, Some(300));
        let mut checker = Checker::default();
        let lines = check(&router, &mut checker, t0);
        assert_eq!(
            lines,
            [(
                Level::INFO,
                format!(
                    "live traffic at start: no stamps yet: none of {count} tiles has been \
                     stamped, so routes get no live traffic until the conflator writes its \
                     first records"
                )
            )]
        );

        // The conflator's first cycle writes one tile, and stamps only that one.
        extract.stamp(tiles[0], t0 + 25);
        let lines = check(&router, &mut checker, t0 + 30);
        assert_eq!(
            lines,
            [(
                Level::INFO,
                "live traffic is fresh (the conflator's first stamps): newest tile stamp 5 s old \
                 (max age 300 s)"
                    .to_owned()
            )]
        );
        // Then it dies: quiet until the max age passes, then one warning.
        assert!(check(&router, &mut checker, t0 + 325).is_empty());
        let lines = check(&router, &mut checker, t0 + 326);
        assert_eq!(lines.len(), 1);
        assert_eq!(lines[0].0, Level::WARN);
        assert!(
            lines[0]
                .1
                .starts_with("live traffic went stale: the newest tile stamp is 301 s old"),
            "{}",
            lines[0].1
        );
        assert!(check(&router, &mut checker, t0 + 356).is_empty());
        // It comes back, writing another tile only: the full read behind a stale answer
        // finds it.
        extract.stamp(tiles[1], t0 + 400);
        let lines = check(&router, &mut checker, t0 + 401);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].1.starts_with("live traffic is fresh again"),
            "{}",
            lines[0].1
        );
        // The heartbeat, ten minutes after the first line, counts the stamped tiles only.
        let lines = check(&router, &mut checker, t0 + 600);
        assert_eq!(lines.len(), 1);
        assert!(
            lines[0].1.starts_with(&format!(
                "live traffic: fresh: newest tile stamp 200 s old (max age 300 s); 2 of {count} \
                 tiles stamped, 1 of them past the max age; oldest stamp 575 s old; checked in "
            )),
            "{}",
            lines[0].1
        );
    }
}
