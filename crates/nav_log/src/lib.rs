//! Navigation session logs: each turn-by-turn trip recorded to an append-only file, so a
//! trip that went wrong can be diagnosed and replayed, and real drives can calibrate the
//! off-route detector.
//!
//! A file holds two kinds of record. Inputs are what a replay feeds back in: the session
//! header, the location fixes, the routes, the commands, and the times fixes stopped coming.
//! Outputs are evidence of what the app did with them: state changes, what navigation made
//! of each fix, reroute requests, spoken announcements and log lines. [`proto::Record::is_input`]
//! tells them apart.
//!
//! The format is the 7 bytes of [`MAGIC`], one [`FORMAT_VERSION`] byte, then protobuf
//! [`proto::Record`]s, each preceded by its length as a varint. The first record is always
//! the [`proto::SessionHeader`]. Files are only appended to, and the process writing one may
//! die partway through a record, so [`SessionReader`] treats a torn last record as the end
//! of the file rather than as damage.
//!
//! The app records through [`SessionLog`], which does all file work on its own thread so
//! the UI thread never waits on the disk. [`list`] and [`prune`] find and bound the session
//! files in a directory.

mod files;
mod log;
mod reader;
mod writer;

pub use files::{SessionFile, list, prune};
pub use log::{Finishing, SessionLog};
pub use reader::{MAX_RECORD_BYTES, ReadError, SessionReader};
pub use writer::{RecordTooLarge, SessionWriter};

/// The message types of the session log, generated from `proto/nav_log.proto`.
pub mod proto {
    include!(concat!(env!("OUT_DIR"), "/cardinal.navlog.v1.rs"));
}

/// The bytes every session file starts with, so a file can be recognized before anything
/// is decoded from it.
pub const MAGIC: [u8; 7] = *b"CNAVLOG";

/// The byte after [`MAGIC`]: which layout the rest of the file follows. A reader refuses a
/// version it doesn't know rather than misreading it.
pub const FORMAT_VERSION: u8 = 1;

/// The extension of session file names, without the dot.
pub const EXTENSION: &str = "cnavlog";

/// What every session file name starts with.
const PREFIX: &str = "nav-";

/// How many digits the start time takes in a file name. Thirteen holds every Unix
/// millisecond time until the year 2286, and a fixed width makes names sort in time order
/// as plain strings.
const TIME_DIGITS: usize = 13;

/// The name of the file a session that started at `started_unix_ms` is written to:
/// "nav-<13 digits>.cnavlog", the time zero-padded so names sort chronologically as strings.
/// A negative time is written as 0.
pub fn file_name(started_unix_ms: i64) -> String {
    format!(
        "{PREFIX}{:0width$}.{EXTENSION}",
        started_unix_ms.max(0),
        width = TIME_DIGITS
    )
}

/// The start time a session file name carries: the inverse of [`file_name`]. None for any
/// name not of exactly that form, so other files sharing a directory are never mistaken for
/// sessions.
pub fn started_unix_ms(file_name: &str) -> Option<i64> {
    let digits = file_name
        .strip_prefix(PREFIX)?
        .strip_suffix(EXTENSION)?
        .strip_suffix('.')?;
    if digits.len() != TIME_DIGITS || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

impl proto::Record {
    /// Whether a replay feeds this record back in: a header, fix, route, command or
    /// location problem. The other kinds are evidence of what the app did, which a replay
    /// produces afresh and compares against. False for a record with no payload, since
    /// there is nothing in it to feed back.
    pub fn is_input(&self) -> bool {
        use proto::record::Payload;
        match &self.payload {
            Some(
                Payload::Header(_)
                | Payload::Fix(_)
                | Payload::Route(_)
                | Payload::Command(_)
                | Payload::LocationProblem(_),
            ) => true,
            Some(
                Payload::State(_)
                | Payload::Outcome(_)
                | Payload::RerouteRequest(_)
                | Payload::Spoken(_)
                | Payload::Text(_),
            )
            | None => false,
        }
    }
}

#[cfg(test)]
pub(crate) mod testdata {
    use crate::MAX_RECORD_BYTES;
    use crate::proto::{self, record::Payload, route};
    use prost::Message;

    pub fn header(started_unix_ms: i64) -> proto::SessionHeader {
        proto::SessionHeader {
            started_unix_ms,
            app_version: "0.5.0".into(),
            build_number: "42".into(),
            package_name: "co.cardinalmaps.test".into(),
            platform: "linux".into(),
            os_version: "6.0".into(),
            routing_release: "2026-12-05".into(),
            mode: proto::TravelMode::Driving as i32,
            wheelchair: false,
            simulated: true,
        }
    }

    pub fn fix_full(timestamp_ms: i64) -> proto::Fix {
        proto::Fix {
            lat: 47.6,
            lng: -122.3,
            horizontal_accuracy: 5.0,
            course: Some(90.0),
            course_accuracy: Some(10.0),
            speed: Some(12.5),
            speed_accuracy: Some(0.5),
            fix_id: None,
            timestamp_ms,
        }
    }

    pub fn fix_bare(timestamp_ms: i64) -> proto::Fix {
        proto::Fix {
            lat: 47.61,
            lng: -122.31,
            horizontal_accuracy: 20.0,
            course: None,
            course_accuracy: None,
            speed: None,
            speed_accuracy: None,
            fix_id: None,
            timestamp_ms,
        }
    }

    /// A route record exactly `extra` bytes over the limit, its length prefix not counted.
    pub fn route_over_limit_by(extra: usize) -> Payload {
        let mut record = proto::Record {
            elapsed_us: 1,
            payload: Some(Payload::Route(proto::Route {
                fix_id: None,
                reason: route::Reason::Initial as i32,
                navigable: vec![b'x'; MAX_RECORD_BYTES - 64],
            })),
        };
        // Near the limit every length prefix inside keeps its size, so each byte of the
        // route adds exactly one to the record.
        let short = MAX_RECORD_BYTES + extra - record.encoded_len();
        let Some(Payload::Route(route)) = &mut record.payload else {
            unreachable!()
        };
        route.navigable.resize(route.navigable.len() + short, b'x');
        assert_eq!(record.encoded_len(), MAX_RECORD_BYTES + extra);
        record.payload.unwrap()
    }

    /// One payload of every kind, with every optional field both set and unset somewhere.
    pub fn every_payload() -> Vec<Payload> {
        use proto::{command, fix_outcome, off_route_estimate, route, text_log};
        vec![
            Payload::Header(header(1)),
            Payload::Fix(fix_full(1000)),
            Payload::Fix(fix_bare(2000)),
            Payload::Route(proto::Route {
                fix_id: None,
                reason: route::Reason::Initial as i32,
                navigable: b"{\"geometry\":[]}".to_vec(),
            }),
            Payload::Route(proto::Route {
                fix_id: None,
                reason: route::Reason::Reroute as i32,
                navigable: Vec::new(),
            }),
            Payload::Command(proto::Command {
                kind: command::Kind::Lifecycle as i32,
                detail: "paused".into(),
            }),
            Payload::LocationProblem(proto::LocationProblem {
                problem: "timeout".into(),
            }),
            Payload::State(proto::StateChange {
                from: "idle".into(),
                to: "navigating".into(),
            }),
            Payload::Outcome(proto::FixOutcome {
                fix_id: None,
                starts_route: false,
                estimate_retained: false,
                fix_timestamp_ms: 1000,
                matched: Some(proto::MatchedPosition {
                    lat: 47.6001,
                    lng: -122.3001,
                    interpolated: true,
                    heading: Some(91.0),
                    edge_id: Some(2_398_591_123_456),
                    distance_along_edge: Some(0.25),
                }),
                followed_match: true,
                effective: Some(fix_full(1000)),
                status: fix_outcome::Status::Navigating as i32,
                deviation: fix_outcome::Deviation::OffStep as i32,
                deviation_meters: 3.5,
                step_index: 2,
                geometry_index: 17,
                distance_remaining: Some(1234.5),
                duration_remaining: Some(99.0),
                off_route: Some(Box::new(proto::OffRouteEstimate {
                    model: 2,
                    probability: 0.125,
                    level: off_route_estimate::Level::Suspect as i32,
                    prior: 0.0625,
                    hazard: 0.001,
                    floor: 0.03125,
                    lateral_term: 0.75,
                    heading_term: Some(-0.5),
                    identity_term: Some(1.25),
                    matched_term: Some(-0.25),
                    evidence: 1.25,
                    distance_meters: 6.5,
                    lateral_meters: -6.5,
                    lane_offset_meters: -1.75,
                    half_width_meters: 4.5,
                    along_meters: 812.25,
                    near_branch: true,
                    edge_on_route: Some(false),
                    heading_source: Some(off_route_estimate::HeadingSource::Displacement as i32),
                    matched_distance_meters: Some(11.5),
                })),
                estimate_decides: false,
            }),
            Payload::Outcome(proto::FixOutcome {
                fix_id: None,
                starts_route: false,
                estimate_retained: false,
                fix_timestamp_ms: 2000,
                matched: Some(proto::MatchedPosition {
                    lat: 47.6101,
                    lng: -122.3101,
                    interpolated: false,
                    heading: None,
                    edge_id: None,
                    distance_along_edge: None,
                }),
                followed_match: false,
                effective: None,
                status: fix_outcome::Status::Complete as i32,
                deviation: fix_outcome::Deviation::OnRoute as i32,
                deviation_meters: 0.0,
                step_index: 0,
                geometry_index: 0,
                distance_remaining: None,
                duration_remaining: None,
                off_route: Some(Box::new(proto::OffRouteEstimate {
                    model: 2,
                    probability: 0.98,
                    level: off_route_estimate::Level::OffRoute as i32,
                    heading_term: None,
                    identity_term: None,
                    matched_term: None,
                    edge_on_route: None,
                    heading_source: None,
                    matched_distance_meters: None,
                    ..Default::default()
                })),
                // The estimate said the traveler had left the route.
                estimate_decides: true,
            }),
            // No estimate: the route had no context.
            Payload::Outcome(proto::FixOutcome {
                matched: None,
                ..Default::default()
            }),
            Payload::RerouteRequest(proto::RerouteRequest {
                origin: Some(fix_full(3000)),
            }),
            Payload::RerouteRequest(proto::RerouteRequest { origin: None }),
            Payload::Spoken(proto::Spoken {
                text: "In 200 meters, turn left.".into(),
            }),
            Payload::Text(proto::TextLog {
                level: text_log::Level::Error as i32,
                source: text_log::Source::Kotlin as i32,
                message: "lost the receiver".into(),
            }),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proto::record::Payload;

    #[test]
    fn file_names_round_trip() {
        for ms in [0, 1, 1_765_395_045_123, 9_999_999_999_999] {
            let name = file_name(ms);
            assert_eq!(name.len(), "nav-".len() + 13 + ".cnavlog".len(), "{name}");
            assert_eq!(started_unix_ms(&name), Some(ms), "{name}");
        }
        assert_eq!(file_name(1_765_395_045_123), "nav-1765395045123.cnavlog");
        assert_eq!(file_name(1), "nav-0000000000001.cnavlog");
    }

    #[test]
    fn negative_time_is_written_as_zero() {
        assert_eq!(file_name(-5), file_name(0));
        assert_eq!(file_name(i64::MIN), file_name(0));
    }

    #[test]
    fn names_sort_in_time_order() {
        let times = [0, 7, 999, 1_000, 1_765_395_045_123, 9_999_999_999_999];
        let mut names: Vec<String> = times.iter().rev().map(|&t| file_name(t)).collect();
        names.sort();
        let sorted: Vec<i64> = names.iter().filter_map(|n| started_unix_ms(n)).collect();
        assert_eq!(sorted, times);
    }

    #[test]
    fn other_names_are_rejected() {
        for name in [
            "log-1765395045123.cnavlog",
            "1765395045123.cnavlog",
            "Nav-1765395045123.cnavlog",
            "nav-1765395045123.cnavlo",
            "nav-1765395045123.log",
            "nav-1765395045123cnavlog",
            "nav-1765395045123",
            "nav-1765395045123.cnavlog.tmp",
            "nav-176539504512.cnavlog",
            "nav-17653950451234.cnavlog",
            "nav-17653950451a3.cnavlog",
            "nav-+765395045123.cnavlog",
            "nav--765395045123.cnavlog",
            "nav- 765395045123.cnavlog",
            "nav-.cnavlog",
            "",
        ] {
            assert_eq!(started_unix_ms(name), None, "{name}");
        }
    }

    #[test]
    fn inputs_are_told_from_outputs() {
        let input = |payload: Payload| {
            proto::Record {
                elapsed_us: 0,
                payload: Some(payload),
            }
            .is_input()
        };
        let mut seen = std::collections::HashSet::new();
        for payload in testdata::every_payload() {
            let expected = matches!(
                payload,
                Payload::Header(_)
                    | Payload::Fix(_)
                    | Payload::Route(_)
                    | Payload::Command(_)
                    | Payload::LocationProblem(_)
            );
            seen.insert(std::mem::discriminant(&payload));
            assert_eq!(input(payload.clone()), expected, "{payload:?}");
        }
        assert_eq!(seen.len(), 10, "every payload kind is covered");
        assert!(
            !proto::Record {
                elapsed_us: 5,
                payload: None
            }
            .is_input()
        );
    }
}
