//! The navigation session being recorded, if any: one at a time, for the whole process.
//!
//! Dart starts and ends a session ([`crate::api::session_log`]) and sends in what it sees;
//! the rest of this crate adds what only it knows, such as which route navigation followed
//! for each fix, through [`append`] and [`text`] here. Everything is a no-op when no session
//! is being recorded, so callers never have to ask first, except to skip work, such as
//! serializing a route, that only a recording needs ([`generation`]).
//!
//! Recording never waits on the disk: [`nav_log::SessionLog`] writes on its own thread, and
//! the locks here are held only to hand it a record. Dart calls most of this from the UI
//! thread, so nothing here may block for long, fail or panic.

use crate::api::matching::{MatchKind, MatchedPosition};
use crate::api::navigation::{
    NavDeviation, NavLocation, NavUpdate, NavigationMode, NavigationSession, TripStatus,
};
use crate::off_route::{self, Estimate, HeadingSource, Level};
use nav_log::proto::{self, fix_outcome, off_route_estimate, record::Payload, text_log};
use nav_log::{Finishing, SessionLog};
use std::io;
use std::panic::PanicHookInfo;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, MutexGuard, Once, PoisonError};

/// Sessions that have ended and are being finished on their own threads, by path, for
/// [`wait_finished`] to wait on.
static FINISHING: Mutex<Vec<(PathBuf, Finishing)>> = Mutex::new(Vec::new());

/// Installs the panic hook once, the first time a session starts.
static PANIC_HOOK: Once = Once::new();

// A path can be reused. Assign a fresh identity even to sessions with identical headers.
static NEXT_ID: AtomicU32 = AtomicU32::new(1);

struct Recording {
    id: u32,
    log: SessionLog,
}

/// The session being recorded, for the whole process.
#[cfg(not(test))]
static ACTIVE: Mutex<Option<Recording>> = Mutex::new(None);

// Tests run on parallel threads, and many of them navigate, which logs; a session per
// thread keeps each test's records to itself. The thread's session is dropped when the
// thread ends, which finishes its file.
#[cfg(test)]
thread_local! {
    static ACTIVE: std::cell::RefCell<Option<Recording>> = const {
        std::cell::RefCell::new(None)
    };
}

/// Runs `f` on the slot holding the session being recorded.
#[cfg(not(test))]
fn with_active<R>(f: impl FnOnce(&mut Option<Recording>) -> R) -> R {
    // A panic elsewhere while the lock was held leaves the slot as it was, which is still
    // a session or none, so recording carries on.
    f(&mut ACTIVE.lock().unwrap_or_else(PoisonError::into_inner))
}

/// Runs `f` on the slot holding the session being recorded.
#[cfg(test)]
fn with_active<R>(f: impl FnOnce(&mut Option<Recording>) -> R) -> R {
    ACTIVE.with(|slot| f(&mut slot.borrow_mut()))
}

/// [`with_active`] if the slot is free now; None, without waiting, if it is in use.
#[cfg(not(test))]
fn try_with_active<R>(f: impl FnOnce(&mut Option<Recording>) -> R) -> Option<R> {
    use std::sync::TryLockError;
    match ACTIVE.try_lock() {
        Ok(mut slot) => Some(f(&mut slot)),
        Err(TryLockError::Poisoned(poisoned)) => Some(f(&mut poisoned.into_inner())),
        Err(TryLockError::WouldBlock) => None,
    }
}

/// [`with_active`] if the slot is free now; None, without waiting, if it is in use or the
/// thread's storage is already gone.
#[cfg(test)]
fn try_with_active<R>(f: impl FnOnce(&mut Option<Recording>) -> R) -> Option<R> {
    ACTIVE
        .try_with(|slot| slot.try_borrow_mut().ok().map(|mut slot| f(&mut slot)))
        .ok()
        .flatten()
}

fn finishing() -> MutexGuard<'static, Vec<(PathBuf, Finishing)>> {
    FINISHING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Starts recording, finishing whatever was being recorded first (exactly as [`end`] does).
/// Returns the new session's path.
pub(crate) fn start(dir: PathBuf, keep: usize, header: proto::SessionHeader) -> PathBuf {
    PANIC_HOOK.call_once(install_panic_hook);
    end();
    let log = SessionLog::start(dir, keep, header);
    let path = log.path().to_path_buf();
    // Another session can only be here if one started on another thread since `end`; it is
    // finished the same way rather than dropped, so it can still be waited for.
    let recording = Recording {
        id: NEXT_ID.fetch_add(1, Ordering::Relaxed),
        log,
    };
    if let Some(displaced) = with_active(|slot| slot.replace(recording)) {
        retire(displaced.log);
    }
    path
}

/// Stops recording, if recording: the session is finished on its own thread, which
/// [`wait_finished`] can wait for. Returns at once.
pub(crate) fn end() {
    if let Some(recording) = with_active(Option::take) {
        retire(recording.log);
    }
}

/// Finishes `log` on its own thread, keeping it for [`wait_finished`].
fn retire(log: SessionLog) {
    let path = log.path().to_path_buf();
    let session = log.finish();
    finishing().push((path, session));
}

/// Waits until the session at `path` has been completely written, and says whether it was
/// written without an I/O error. `None` if no session at that path is finishing (never
/// started, already waited for, or still being recorded).
pub(crate) fn wait_finished(path: &Path) -> Option<io::Result<()>> {
    let session = {
        let mut finishing = finishing();
        let index = finishing.iter().position(|(p, _)| p == path)?;
        finishing.remove(index).1
    };
    Some(session.wait())
}

/// Snapshot before dispatching work. A worker may run after another trip starts.
pub(crate) fn generation() -> Option<u32> {
    with_active(|slot| slot.as_ref().map(|active| active.id))
}

/// Check and append under the same lock, after doing expensive work outside it.
pub(crate) fn append_for(id: u32, payload: Payload) {
    with_active(|slot| {
        if let Some(active) = slot
            && active.id == id
        {
            active.log.append(payload);
        }
    });
}

#[cfg(test)]
/// Whether a session is being recorded.
pub(crate) fn is_active() -> bool {
    with_active(|slot| slot.is_some())
}

/// Appends a record to the session being recorded; does nothing when there is none.
pub(crate) fn append(payload: Payload) {
    with_active(|slot| {
        if let Some(active) = slot {
            active.log.append(payload);
        }
    });
}

/// Appends a line of this library's own log (source RUST). `message` is only called when a
/// session is being recorded.
pub(crate) fn text(
    recording: Option<u32>,
    level: text_log::Level,
    message: impl FnOnce() -> String,
) {
    // The message is made outside the lock, so making it can't hold up the UI thread's
    // calls, or log itself into a deadlock. A session ending in between just drops it.
    if let Some(id) = recording.filter(|id| generation() == Some(*id)) {
        append_for(
            id,
            Payload::Text(proto::TextLog {
                level: level as i32,
                source: text_log::Source::Rust as i32,
                message: message(),
            }),
        );
    }
}

/// Adds a panic hook that writes each panic into the session being recorded, then hands
/// the panic on to the hook that was there before.
fn install_panic_hook() {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        log_panic(info);
        previous(info);
    }));
}

/// Appends an error line for a panic, if a session is being recorded and its slot is free.
/// The panic may have come while this very thread held the slot, so this never waits for
/// it: a panic then goes unrecorded rather than deadlocking.
fn log_panic(info: &PanicHookInfo<'_>) {
    let payload = info.payload();
    let what = payload
        .downcast_ref::<&str>()
        .copied()
        .or_else(|| payload.downcast_ref::<String>().map(String::as_str))
        .unwrap_or("<non-string panic>");
    let location = info.location().map_or_else(
        || "<unknown location>".to_owned(),
        |l| format!("{}:{}:{}", l.file(), l.line(), l.column()),
    );
    let record = Payload::Text(proto::TextLog {
        level: text_log::Level::Error as i32,
        source: text_log::Source::Rust as i32,
        message: format!("panic at {location}: {what}"),
    });
    try_with_active(|slot| {
        if let Some(active) = slot {
            active.log.append(record);
        }
    });
}

impl From<NavLocation> for proto::Fix {
    fn from(l: NavLocation) -> Self {
        Self {
            lat: l.lat,
            lng: l.lng,
            horizontal_accuracy: l.horizontal_accuracy,
            course: l.course,
            course_accuracy: l.course_accuracy,
            speed: l.speed,
            speed_accuracy: l.speed_accuracy,
            fix_id: l.fix_id,
            timestamp_ms: l.timestamp_ms,
        }
    }
}

impl From<MatchedPosition> for proto::MatchedPosition {
    fn from(m: MatchedPosition) -> Self {
        Self {
            lat: m.lat,
            lng: m.lng,
            interpolated: m.kind == MatchKind::Interpolated,
            heading: m.heading,
            edge_id: m.edge_id,
            distance_along_edge: m.distance_along_edge,
        }
    }
}

impl From<NavigationMode> for proto::TravelMode {
    fn from(mode: NavigationMode) -> Self {
        match mode {
            NavigationMode::Driving => Self::Driving,
            NavigationMode::Cycling => Self::Cycling,
            NavigationMode::Walking => Self::Walking,
        }
    }
}

impl From<TripStatus> for fix_outcome::Status {
    fn from(status: TripStatus) -> Self {
        match status {
            TripStatus::Idle => Self::Idle,
            TripStatus::Navigating => Self::Navigating,
            TripStatus::Complete => Self::Complete,
        }
    }
}

impl From<NavDeviation> for fix_outcome::Deviation {
    fn from(deviation: NavDeviation) -> Self {
        match deviation {
            NavDeviation::OnRoute => Self::OnRoute,
            NavDeviation::OffStep => Self::OffStep,
            NavDeviation::OffRoute => Self::OffRoute,
        }
    }
}

impl From<Level> for off_route_estimate::Level {
    fn from(level: Level) -> Self {
        match level {
            Level::OnRoute => Self::OnRoute,
            Level::Suspect => Self::Suspect,
            Level::OffRoute => Self::OffRoute,
        }
    }
}

impl From<HeadingSource> for off_route_estimate::HeadingSource {
    fn from(source: HeadingSource) -> Self {
        match source {
            HeadingSource::Course => Self::Course,
            HeadingSource::Displacement => Self::Displacement,
        }
    }
}

/// The estimate as the log keeps it, field for field, marked as this build's
/// [`off_route::MODEL`].
impl From<Estimate> for proto::OffRouteEstimate {
    fn from(e: Estimate) -> Self {
        Self {
            model: off_route::MODEL,
            probability: e.probability,
            level: off_route_estimate::Level::from(e.level) as i32,
            prior: e.prior,
            hazard: e.hazard,
            floor: e.floor,
            lateral_term: e.terms.lateral,
            heading_term: e.terms.heading,
            identity_term: e.terms.identity,
            matched_term: e.terms.matched,
            evidence: e.evidence,
            distance_meters: e.distance_meters,
            lateral_meters: e.lateral_meters,
            lane_offset_meters: e.lane_offset_meters,
            half_width_meters: e.half_width_meters,
            along_meters: e.along_meters,
            near_branch: e.near_branch,
            edge_on_route: e.edge_on_route,
            heading_source: e
                .heading_source
                .map(|source| off_route_estimate::HeadingSource::from(source) as i32),
            matched_distance_meters: e.matched_distance_meters,
        }
    }
}

/// The record of what navigation made of the input `fix`: `update`, with
/// `matched`, where the map matcher put the fix, whether or not navigation followed it.
/// Pass the active session for location updates and None for a route start.
pub(crate) fn outcome(
    fix: NavLocation,
    matched: Option<MatchedPosition>,
    update: &NavUpdate,
    session: Option<&NavigationSession>,
) -> Payload {
    let estimate_retained = session.is_some_and(NavigationSession::estimate_retained);
    let estimate_decides = session.is_some_and(NavigationSession::estimate_decides);
    let off_route = session.and_then(NavigationSession::off_route_estimate);
    Payload::Outcome(proto::FixOutcome {
        fix_timestamp_ms: fix.timestamp_ms,
        fix_id: fix.fix_id,
        starts_route: session.is_none() && fix.fix_id.is_some(),
        estimate_retained,
        matched: matched.map(Into::into),
        followed_match: update.matched && !(estimate_decides && estimate_retained),
        effective: update.effective_location.map(Into::into),
        status: fix_outcome::Status::from(update.status) as i32,
        deviation: fix_outcome::Deviation::from(update.deviation) as i32,
        deviation_meters: update.deviation_meters,
        step_index: update.step_index,
        geometry_index: update.geometry_index,
        distance_remaining: update.progress.map(|p| p.distance_remaining),
        duration_remaining: update.progress.map(|p| p.duration_remaining),
        off_route: off_route.map(|estimate| Box::new(estimate.into())),
        estimate_decides,
    })
}

/// Reading sessions back, for tests across the crate.
#[cfg(test)]
pub(crate) mod testing {
    use super::*;

    /// The payloads of the finished session at `path`, the header first, checking that the
    /// file was read to its end without damage or a torn record.
    pub(crate) fn read(path: &Path) -> Vec<Payload> {
        let file = std::fs::File::open(path).unwrap();
        let mut reader = nav_log::SessionReader::new(file).unwrap();
        let payloads = reader
            .by_ref()
            .map(|record| record.unwrap().payload.unwrap())
            .collect();
        assert!(!reader.truncated(), "{}", path.display());
        payloads
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::Cell;
    use std::time::{Duration, Instant};

    fn header(started_unix_ms: i64) -> proto::SessionHeader {
        proto::SessionHeader {
            started_unix_ms,
            ..Default::default()
        }
    }

    #[test]
    fn a_match_is_recorded_with_its_edge() {
        let matched = MatchedPosition {
            lat: 47.6,
            lng: -122.3,
            kind: MatchKind::Interpolated,
            heading: Some(91.0),
            edge_id: Some(2_398_591_123_456),
            distance_along_edge: Some(0.25),
        };
        assert_eq!(
            proto::MatchedPosition::from(matched),
            proto::MatchedPosition {
                lat: 47.6,
                lng: -122.3,
                interpolated: true,
                heading: Some(91.0),
                edge_id: Some(2_398_591_123_456),
                distance_along_edge: Some(0.25),
            }
        );
        let bare = MatchedPosition {
            kind: MatchKind::Matched,
            heading: None,
            edge_id: None,
            distance_along_edge: None,
            ..matched
        };
        assert_eq!(
            proto::MatchedPosition::from(bare),
            proto::MatchedPosition {
                lat: 47.6,
                lng: -122.3,
                interpolated: false,
                heading: None,
                edge_id: None,
                distance_along_edge: None,
            }
        );
    }

    #[test]
    fn an_estimate_is_recorded_field_for_field() {
        use crate::off_route::Terms;
        // Every number different, so a field written into the wrong one shows.
        let full = Estimate {
            probability: 0.125,
            level: Level::Suspect,
            prior: 0.0625,
            hazard: 0.001,
            floor: 0.03125,
            terms: Terms {
                lateral: 0.75,
                heading: Some(-0.5),
                identity: Some(1.25),
                matched: Some(-0.25),
            },
            evidence: 1.5,
            distance_meters: 6.5,
            lateral_meters: -6.25,
            lane_offset_meters: -1.75,
            half_width_meters: 4.5,
            along_meters: 812.25,
            near_branch: true,
            edge_on_route: Some(false),
            heading_source: Some(HeadingSource::Displacement),
            matched_distance_meters: Some(11.5),
        };
        assert_eq!(
            proto::OffRouteEstimate::from(full),
            proto::OffRouteEstimate {
                model: off_route::MODEL,
                probability: 0.125,
                level: off_route_estimate::Level::Suspect as i32,
                prior: 0.0625,
                hazard: 0.001,
                floor: 0.03125,
                lateral_term: 0.75,
                heading_term: Some(-0.5),
                identity_term: Some(1.25),
                matched_term: Some(-0.25),
                evidence: 1.5,
                distance_meters: 6.5,
                lateral_meters: -6.25,
                lane_offset_meters: -1.75,
                half_width_meters: 4.5,
                along_meters: 812.25,
                near_branch: true,
                edge_on_route: Some(false),
                heading_source: Some(off_route_estimate::HeadingSource::Displacement as i32),
                matched_distance_meters: Some(11.5),
            }
        );

        let bare = Estimate {
            terms: Terms {
                heading: None,
                identity: None,
                matched: None,
                ..full.terms
            },
            near_branch: false,
            edge_on_route: None,
            heading_source: None,
            matched_distance_meters: None,
            ..full
        };
        let recorded = proto::OffRouteEstimate::from(bare);
        assert_eq!(
            (
                recorded.heading_term,
                recorded.identity_term,
                recorded.matched_term,
                recorded.near_branch,
                recorded.edge_on_route,
                recorded.heading_source,
                recorded.matched_distance_meters,
            ),
            (None, None, None, false, None, None, None)
        );
        assert_eq!(
            proto::OffRouteEstimate {
                heading_term: Some(-0.5),
                identity_term: Some(1.25),
                matched_term: Some(-0.25),
                near_branch: true,
                edge_on_route: Some(false),
                heading_source: Some(off_route_estimate::HeadingSource::Displacement as i32),
                matched_distance_meters: Some(11.5),
                ..recorded
            },
            proto::OffRouteEstimate::from(full)
        );
        assert_eq!(
            proto::OffRouteEstimate::from(Estimate {
                edge_on_route: Some(true),
                ..full
            })
            .edge_on_route,
            Some(true)
        );

        for (level, expected) in [
            (Level::OnRoute, off_route_estimate::Level::OnRoute),
            (Level::Suspect, off_route_estimate::Level::Suspect),
            (Level::OffRoute, off_route_estimate::Level::OffRoute),
        ] {
            let recorded = proto::OffRouteEstimate::from(Estimate { level, ..full });
            assert_eq!(recorded.level, expected as i32, "{level:?}");
        }
        for (source, expected) in [
            (
                HeadingSource::Course,
                off_route_estimate::HeadingSource::Course,
            ),
            (
                HeadingSource::Displacement,
                off_route_estimate::HeadingSource::Displacement,
            ),
        ] {
            let recorded = proto::OffRouteEstimate::from(Estimate {
                heading_source: Some(source),
                ..full
            });
            assert_eq!(recorded.heading_source, Some(expected as i32), "{source:?}");
        }
    }

    #[test]
    fn text_makes_its_message_only_while_recording() {
        let made = Cell::new(0);
        let message = || {
            made.set(made.get() + 1);
            "made".to_owned()
        };
        text(generation(), text_log::Level::Info, message);
        assert_eq!(made.get(), 0, "no session, so no message");

        let dir = tempfile::tempdir().unwrap();
        let path = start(dir.path().to_path_buf(), 3, header(1_000));
        text(generation(), text_log::Level::Info, message);
        assert_eq!(made.get(), 1);
        end();
        text(generation(), text_log::Level::Info, message);
        assert_eq!(made.get(), 1, "ended, so no message");

        assert!(wait_finished(&path).unwrap().is_ok());
        assert_eq!(
            testing::read(&path),
            [
                Payload::Header(header(1_000)),
                Payload::Text(proto::TextLog {
                    level: text_log::Level::Info as i32,
                    source: text_log::Source::Rust as i32,
                    message: "made".into(),
                }),
            ]
        );
    }

    /// The payloads readable from `path` right now, if it has its start yet.
    fn readable(path: &Path) -> Vec<Payload> {
        let Ok(file) = std::fs::File::open(path) else {
            return Vec::new();
        };
        let Ok(reader) = nav_log::SessionReader::new(file) else {
            return Vec::new();
        };
        reader.filter_map(|record| record.ok()?.payload).collect()
    }

    #[test]
    fn a_panic_is_written_into_the_session() {
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_path_buf();
        let recording = std::thread::spawn(move || {
            start(dir_path, 3, header(2_000));
            panic!("distinctive panic 7f3a");
        });
        assert!(recording.join().is_err());

        // The thread's session was dropped with the thread, which finishes the file on the
        // recording thread, so it is complete a moment later.
        let path = dir.path().join(nav_log::file_name(2_000));
        let deadline = Instant::now() + Duration::from_secs(3);
        let logged = loop {
            let found = readable(&path)
                .into_iter()
                .find_map(|payload| match payload {
                    Payload::Text(text) => Some(text),
                    _ => None,
                });
            if found.is_some() || Instant::now() >= deadline {
                break found;
            }
            std::thread::sleep(Duration::from_millis(10));
        };
        let logged = logged.expect("the panic was written");
        assert_eq!(logged.level, text_log::Level::Error as i32);
        assert_eq!(logged.source, text_log::Source::Rust as i32);
        assert!(
            logged.message.starts_with("panic at "),
            "{}",
            logged.message
        );
        assert!(
            logged.message.contains("session_log.rs:"),
            "{}",
            logged.message
        );
        assert!(
            logged.message.ends_with(": distinctive panic 7f3a"),
            "{}",
            logged.message
        );

        // With the hook installed and nothing being recorded, a panic passes through.
        let quiet = std::thread::spawn(|| {
            assert!(!is_active());
            panic!("nothing to record this in");
        });
        assert!(quiet.join().is_err());
        // A panic whose payload isn't a string is still written, as such.
        let dir = tempfile::tempdir().unwrap();
        let dir_path = dir.path().to_path_buf();
        let odd = std::thread::spawn(move || {
            start(dir_path, 3, header(3_000));
            std::panic::panic_any(42_u32);
        });
        assert!(odd.join().is_err());
        let path = dir.path().join(nav_log::file_name(3_000));
        let deadline = Instant::now() + Duration::from_secs(3);
        while readable(&path).len() < 2 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(10));
        }
        match readable(&path).get(1) {
            Some(Payload::Text(text)) => {
                assert!(
                    text.message.ends_with(": <non-string panic>"),
                    "{}",
                    text.message
                )
            }
            other => panic!("expected the panic's line, got {other:?}"),
        }
    }
}
