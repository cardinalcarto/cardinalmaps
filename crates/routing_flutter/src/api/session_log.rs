//! Recording each turn-by-turn trip to a session log, so a trip that went wrong can be
//! diagnosed and replayed (`crates/nav_log`).
//!
//! One session is recorded at a time. Dart starts it, sends in what only Dart sees (the
//! fixes as they came, its commands, its state changes, what it spoke and its log lines),
//! and ends it; [`super::navigation::NavigationSession`] adds the routes it follows and what
//! it made of each fix by itself. Every call but [`session_log_start`] does nothing when no
//! session is being recorded, so Dart can make them whether or not it is recording.
//!
//! Most of these are `#[frb(sync)]`, to be called from the UI thread in the moment, in
//! order: none of them touches the disk, which the log does on a thread of its own. Finishing
//! and deferred pruning run on workers.

use super::navigation::{NavLocation, NavigationMode};
use crate::session_log;
use flutter_rust_bridge::frb;
use nav_log::proto::{self, command, record::Payload, text_log};
use std::path::{Path, PathBuf};

/// What a session's header says of the trip and the app recording it.
#[derive(Clone, Debug, PartialEq)]
pub struct SessionLogHeader {
    /// When the session started, in milliseconds since the Unix epoch; also what its file
    /// is named for.
    pub started_unix_ms: i64,
    pub app_version: String,
    pub build_number: String,
    pub package_name: String,
    /// The operating system, such as "android" or "ios".
    pub platform: String,
    pub os_version: String,
    /// The release of the routing tiles on the device the trip routes with. Empty when the
    /// trip has no routing tiles on the device.
    pub routing_release: String,
    pub mode: NavigationMode,
    pub wheelchair: bool,
    /// Whether the fixes come from the app's trip simulation rather than a receiver.
    pub simulated: bool,
}

/// Something the user or the system did to the trip.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionCommand {
    /// Navigation started.
    Start,
    /// Navigation ended.
    End,
    /// Announcements were muted.
    Mute,
    /// Announcements were unmuted.
    Unmute,
    /// Fixes started coming again after a location problem.
    ResumeLocation,
    /// The app's lifecycle state changed; the command's detail is the state's name.
    Lifecycle,
}

/// How much a line of log matters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionLogLevel {
    Debug,
    Info,
    Warning,
    Error,
}

/// Where a line of log came from. Rust's own lines are written inside the library.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionLogSource {
    Dart,
    Kotlin,
    Swift,
}

impl From<SessionLogHeader> for proto::SessionHeader {
    fn from(h: SessionLogHeader) -> Self {
        Self {
            started_unix_ms: h.started_unix_ms,
            app_version: h.app_version,
            build_number: h.build_number,
            package_name: h.package_name,
            platform: h.platform,
            os_version: h.os_version,
            routing_release: h.routing_release,
            mode: proto::TravelMode::from(h.mode) as i32,
            wheelchair: h.wheelchair,
            simulated: h.simulated,
        }
    }
}

impl From<SessionCommand> for command::Kind {
    fn from(command: SessionCommand) -> Self {
        match command {
            SessionCommand::Start => Self::Start,
            SessionCommand::End => Self::End,
            SessionCommand::Mute => Self::Mute,
            SessionCommand::Unmute => Self::Unmute,
            SessionCommand::ResumeLocation => Self::ResumeLocation,
            SessionCommand::Lifecycle => Self::Lifecycle,
        }
    }
}

impl From<SessionLogLevel> for text_log::Level {
    fn from(level: SessionLogLevel) -> Self {
        match level {
            SessionLogLevel::Debug => Self::Debug,
            SessionLogLevel::Info => Self::Info,
            SessionLogLevel::Warning => Self::Warning,
            SessionLogLevel::Error => Self::Error,
        }
    }
}

impl From<SessionLogSource> for text_log::Source {
    fn from(source: SessionLogSource) -> Self {
        match source {
            SessionLogSource::Dart => Self::Dart,
            SessionLogSource::Kotlin => Self::Kotlin,
            SessionLogSource::Swift => Self::Swift,
        }
    }
}

/// Starts recording a session in `dir`, keeping at most `keep` session files there, this
/// one included, the oldest deleted first. Whatever was being recorded is ended first, as
/// [`session_log_end`] ends it. Returns the path the session is written to.
///
/// Returns at once: the directory is made and the file written on a thread of their own,
/// and trouble with either comes out of [`session_log_finished`], never here.
#[frb(sync)]
pub fn session_log_start(dir: String, keep: u32, header: SessionLogHeader) -> String {
    let keep = usize::try_from(keep).unwrap_or(usize::MAX);
    let path = session_log::start(PathBuf::from(dir), keep, header.into());
    path.to_string_lossy().into_owned()
}

/// Capture this before dispatching navigation to a worker, so delayed work belongs
/// only to the recording it was requested for.
#[frb(sync)]
pub fn session_log_generation() -> Option<u32> {
    session_log::generation()
}

/// Applies a retention setting that was still loading when recording started.
/// Called after a successful finish, on a worker as pruning touches the disk.
pub fn session_log_prune(dir: String, keep: u32) -> bool {
    nav_log::prune(Path::new(&dir), keep.max(1) as usize).is_ok()
}

/// Stops recording. Returns at once; [`session_log_finished`] waits for the file.
#[frb(sync)]
pub fn session_log_end() {
    session_log::end();
}

/// Waits until the session at `path` is completely written. True if it was written without
/// error; false if it hit an I/O error or no session at that path was finishing (it is
/// still being recorded, was never started, or was already waited for).
///
/// Not `#[frb(sync)]`: it waits on the disk, so it runs on a worker thread.
pub fn session_log_finished(path: String) -> bool {
    matches!(session_log::wait_finished(Path::new(&path)), Some(Ok(())))
}

/// Records a fix exactly as the platform gave it, before anything is made of it.
#[frb(sync)]
pub fn session_log_fix(fix: NavLocation) {
    session_log::append(Payload::Fix(fix.into()));
}

/// Records something the user or the system did to the trip. `detail` says more where the
/// command needs it (the lifecycle state's name), and is empty otherwise.
#[frb(sync)]
pub fn session_log_command(command: SessionCommand, detail: String) {
    session_log::append(Payload::Command(proto::Command {
        kind: command::Kind::from(command) as i32,
        detail,
    }));
}

/// Records that fixes stopped coming, and why.
#[frb(sync)]
pub fn session_log_location_problem(problem: String) {
    session_log::append(Payload::LocationProblem(proto::LocationProblem { problem }));
}

/// Records that the app's navigation controller changed state, by the states' own names.
#[frb(sync)]
pub fn session_log_state(from: String, to: String) {
    session_log::append(Payload::State(proto::StateChange { from, to }));
}

/// Records that a new route was asked for, starting from `origin`.
#[frb(sync)]
pub fn session_log_reroute_request(origin: NavLocation) {
    session_log::append(Payload::RerouteRequest(proto::RerouteRequest {
        origin: Some(origin.into()),
    }));
}

/// Records an announcement as it was spoken.
#[frb(sync)]
pub fn session_log_spoken(text: String) {
    session_log::append(Payload::Spoken(proto::Spoken { text }));
}

/// Records a line of the app's own log.
#[frb(sync)]
pub fn session_log_text(level: SessionLogLevel, source: SessionLogSource, message: String) {
    session_log::append(Payload::Text(proto::TextLog {
        level: text_log::Level::from(level) as i32,
        source: text_log::Source::from(source) as i32,
        message,
    }));
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session_log::testing::read;

    /// A header whose every field is its own, and says which `mode`.
    fn header(mode: NavigationMode, started_unix_ms: i64) -> SessionLogHeader {
        SessionLogHeader {
            started_unix_ms,
            app_version: format!("app {mode:?}"),
            build_number: format!("build {mode:?}"),
            package_name: format!("package {mode:?}"),
            platform: format!("platform {mode:?}"),
            os_version: format!("os {mode:?}"),
            routing_release: format!("release {mode:?}"),
            mode,
            wheelchair: mode == NavigationMode::Walking,
            simulated: mode != NavigationMode::Cycling,
        }
    }

    /// [`header`] as it should be written, mapped by hand.
    fn written_header(mode: NavigationMode, started_unix_ms: i64) -> proto::SessionHeader {
        proto::SessionHeader {
            started_unix_ms,
            app_version: format!("app {mode:?}"),
            build_number: format!("build {mode:?}"),
            package_name: format!("package {mode:?}"),
            platform: format!("platform {mode:?}"),
            os_version: format!("os {mode:?}"),
            routing_release: format!("release {mode:?}"),
            mode: match mode {
                NavigationMode::Driving => proto::TravelMode::Driving,
                NavigationMode::Cycling => proto::TravelMode::Cycling,
                NavigationMode::Walking => proto::TravelMode::Walking,
            } as i32,
            wheelchair: mode == NavigationMode::Walking,
            simulated: mode != NavigationMode::Cycling,
        }
    }

    fn full_fix(timestamp_ms: i64) -> NavLocation {
        NavLocation {
            lat: 47.123_456_789,
            lng: -122.987_654_321,
            horizontal_accuracy: 3.25,
            course: Some(271.5),
            course_accuracy: Some(7.75),
            speed: Some(13.125),
            speed_accuracy: Some(0.625),
            fix_id: None,
            timestamp_ms,
        }
    }

    fn bare_fix(timestamp_ms: i64) -> NavLocation {
        NavLocation {
            lat: -33.5,
            lng: 151.25,
            horizontal_accuracy: 48.0,
            course: None,
            course_accuracy: None,
            speed: None,
            speed_accuracy: None,
            fix_id: None,
            timestamp_ms,
        }
    }

    fn written_full_fix(timestamp_ms: i64) -> proto::Fix {
        proto::Fix {
            lat: 47.123_456_789,
            lng: -122.987_654_321,
            horizontal_accuracy: 3.25,
            course: Some(271.5),
            course_accuracy: Some(7.75),
            speed: Some(13.125),
            speed_accuracy: Some(0.625),
            fix_id: None,
            timestamp_ms,
        }
    }

    fn written_bare_fix(timestamp_ms: i64) -> proto::Fix {
        proto::Fix {
            lat: -33.5,
            lng: 151.25,
            horizontal_accuracy: 48.0,
            course: None,
            course_accuracy: None,
            speed: None,
            speed_accuracy: None,
            fix_id: None,
            timestamp_ms,
        }
    }

    const COMMANDS: [(SessionCommand, command::Kind); 6] = [
        (SessionCommand::Start, command::Kind::Start),
        (SessionCommand::End, command::Kind::End),
        (SessionCommand::Mute, command::Kind::Mute),
        (SessionCommand::Unmute, command::Kind::Unmute),
        (
            SessionCommand::ResumeLocation,
            command::Kind::ResumeLocation,
        ),
        (SessionCommand::Lifecycle, command::Kind::Lifecycle),
    ];

    const LEVELS: [(SessionLogLevel, text_log::Level); 4] = [
        (SessionLogLevel::Debug, text_log::Level::Debug),
        (SessionLogLevel::Info, text_log::Level::Info),
        (SessionLogLevel::Warning, text_log::Level::Warning),
        (SessionLogLevel::Error, text_log::Level::Error),
    ];

    const SOURCES: [(SessionLogSource, text_log::Source); 3] = [
        (SessionLogSource::Dart, text_log::Source::Dart),
        (SessionLogSource::Kotlin, text_log::Source::Kotlin),
        (SessionLogSource::Swift, text_log::Source::Swift),
    ];

    /// Makes one call of every recording function, and of the command and text calls one
    /// for every value of their enums, tagged with `tag`; returns the payloads they should
    /// write, in order.
    fn call_everything(tag: &str) -> Vec<Payload> {
        let mut expected = Vec::new();
        session_log_fix(full_fix(1_001));
        expected.push(Payload::Fix(written_full_fix(1_001)));
        session_log_fix(bare_fix(1_002));
        expected.push(Payload::Fix(written_bare_fix(1_002)));
        for (i, (command, kind)) in COMMANDS.into_iter().enumerate() {
            session_log_command(command, format!("{tag} detail {i}"));
            expected.push(Payload::Command(proto::Command {
                kind: kind as i32,
                detail: format!("{tag} detail {i}"),
            }));
        }
        session_log_location_problem(format!("{tag} problem"));
        expected.push(Payload::LocationProblem(proto::LocationProblem {
            problem: format!("{tag} problem"),
        }));
        session_log_state(format!("{tag} from"), format!("{tag} to"));
        expected.push(Payload::State(proto::StateChange {
            from: format!("{tag} from"),
            to: format!("{tag} to"),
        }));
        session_log_reroute_request(full_fix(1_003));
        expected.push(Payload::RerouteRequest(proto::RerouteRequest {
            origin: Some(written_full_fix(1_003)),
        }));
        session_log_reroute_request(bare_fix(1_004));
        expected.push(Payload::RerouteRequest(proto::RerouteRequest {
            origin: Some(written_bare_fix(1_004)),
        }));
        session_log_spoken(format!("{tag} spoken"));
        expected.push(Payload::Spoken(proto::Spoken {
            text: format!("{tag} spoken"),
        }));
        for (level, written_level) in LEVELS {
            for (source, written_source) in SOURCES {
                let message = format!("{tag} {level:?} {source:?}");
                session_log_text(level, source, message.clone());
                expected.push(Payload::Text(proto::TextLog {
                    level: written_level as i32,
                    source: written_source as i32,
                    message,
                }));
            }
        }
        expected
    }

    #[test]
    fn every_call_is_recorded_as_given() {
        let modes = [
            NavigationMode::Driving,
            NavigationMode::Cycling,
            NavigationMode::Walking,
        ];
        for (i, mode) in modes.into_iter().enumerate() {
            let dir = tempfile::tempdir().unwrap();
            let started = 1_765_395_045_000 + i as i64;
            let path = session_log_start(
                dir.path().to_string_lossy().into_owned(),
                5,
                header(mode, started),
            );
            assert_eq!(
                PathBuf::from(&path),
                dir.path().join(nav_log::file_name(started))
            );
            let calls = call_everything(&format!("{mode:?}"));
            session_log_end();
            assert!(session_log_finished(path.clone()), "{mode:?}");

            let payloads = read(Path::new(&path));
            assert_eq!(
                payloads[0],
                Payload::Header(written_header(mode, started)),
                "{mode:?}"
            );
            assert_eq!(payloads[1..], calls, "{mode:?}");
        }
    }

    #[test]
    fn without_a_session_every_call_does_nothing() {
        assert!(!session_log::is_active());
        let _ = call_everything("unrecorded");
        session_log_end();
        session_log_end();
        assert!(!session_log::is_active());
        assert!(!session_log_finished(
            "/nowhere/nav-0000000000001.cnavlog".into()
        ));

        let dir = tempfile::tempdir().unwrap();
        let path = session_log_start(
            dir.path().to_string_lossy().into_owned(),
            5,
            header(NavigationMode::Driving, 1_000),
        );
        assert!(
            !session_log_finished(path.clone()),
            "still being recorded, so not finishing"
        );
        session_log_end();
        assert!(session_log_finished(path.clone()));
        assert!(!session_log_finished(path.clone()), "already waited for");
        // Only the header: nothing from before the session got into it.
        assert_eq!(read(Path::new(&path)).len(), 1);
    }

    #[test]
    fn starting_again_finishes_the_session_before() {
        let dir = tempfile::tempdir().unwrap();
        let dir_name = dir.path().to_string_lossy().into_owned();
        let first = session_log_start(dir_name.clone(), 5, header(NavigationMode::Driving, 1_000));
        session_log_spoken("first".into());
        let second = session_log_start(dir_name, 5, header(NavigationMode::Cycling, 2_000));
        session_log_spoken("second".into());
        session_log_end();
        assert_ne!(first, second);
        assert!(session_log_finished(first.clone()));
        assert!(session_log_finished(second.clone()));

        let spoken = |text: &str| {
            Payload::Spoken(proto::Spoken {
                text: text.to_owned(),
            })
        };
        assert_eq!(
            read(Path::new(&first)),
            [
                Payload::Header(written_header(NavigationMode::Driving, 1_000)),
                spoken("first"),
            ]
        );
        assert_eq!(
            read(Path::new(&second)),
            [
                Payload::Header(written_header(NavigationMode::Cycling, 2_000)),
                spoken("second"),
            ]
        );
    }

    #[test]
    fn only_as_many_sessions_as_asked_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        for t in 1..=4 {
            std::fs::write(dir.path().join(nav_log::file_name(t * 1_000)), b"old").unwrap();
        }
        let path = session_log_start(
            dir.path().to_string_lossy().into_owned(),
            2,
            header(NavigationMode::Walking, 10_000),
        );
        session_log_end();
        assert!(session_log_finished(path));
        let kept: Vec<i64> = nav_log::list(dir.path())
            .unwrap()
            .iter()
            .map(|file| file.started_unix_ms)
            .collect();
        assert_eq!(kept, [10_000, 4_000]);
    }
}
