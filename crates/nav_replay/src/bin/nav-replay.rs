//! `nav-replay`: replays a navigation session log through this build's navigation, and
//! writes what it made of each fix as JSON lines, with a summary on stderr.
//!
//! ```text
//! nav-replay <log.cnavlog> [--tiles <tiles.tar>]... [--fixes recorded|all] [--out <file.jsonl>]
//! ```
//!
//! Each line is a navigation operation. One fix can update the old route and start
//! its replacement. The line includes the fix, route index, match, replayed outcome
//! and any recorded comparison. It also reports the detector's estimate and whether
//! it determined the off-route decision. Without `--tiles` navigation follows raw
//! fixes and the detector makes no estimates.
//! `--fixes` says which fixes navigation is given (see [`Fixes`]); `recorded` by default. Lines go
//! to `--out`, or to stdout.
//!
//! Exits 0 when the session was replayed, whatever it found; 1 when the log or the tiles
//! can't be used; 2 for arguments it doesn't understand.

use nav_log::SessionReader;
use nav_log::proto::{self, fix_outcome, off_route_estimate};
use nav_replay::{
    EstimateComparison, FixResult, Fixes, Matcher, NoMatcher, Replay, TileMatcher, agrees,
    compare_estimates, replay,
};
use serde_json::{Value, json};
use std::fs::File;
use std::io::{self, BufWriter, Write};
use std::process::ExitCode;

const USAGE: &str = "usage: nav-replay <log.cnavlog> [--tiles <tiles.tar>]... [--fixes recorded|all] [--out <file.jsonl>]";

/// What the command was asked to do.
struct Args {
    log: String,
    tiles: Vec<String>,
    fixes: Fixes,
    out: Option<String>,
}

/// Reads the arguments after the program's name; none if they aren't a valid command.
fn parse_args(args: impl IntoIterator<Item = String>) -> Option<Args> {
    let mut log = None;
    let mut tiles = Vec::new();
    let mut fixes = Fixes::Recorded;
    let mut out = None;
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--tiles" => tiles.push(args.next()?),
            "--fixes" => {
                fixes = match args.next()?.as_str() {
                    "recorded" => Fixes::Recorded,
                    "all" => Fixes::All,
                    _ => return None,
                }
            }
            "--out" if out.is_none() => out = Some(args.next()?),
            _ if !arg.starts_with('-') && log.is_none() => log = Some(arg),
            _ => return None,
        }
    }
    Some(Args {
        log: log?,
        tiles,
        fixes,
        out,
    })
}

fn main() -> ExitCode {
    let Some(args) = parse_args(std::env::args().skip(1)) else {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    };
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("nav-replay: {message}");
            ExitCode::from(1)
        }
    }
}

/// Replays the log, writes its lines and the summary; the message for anything that stops it.
fn run(args: &Args) -> Result<(), String> {
    let file = File::open(&args.log).map_err(|error| format!("{}: {error}", args.log))?;
    let reader = SessionReader::new(file).map_err(|error| format!("{}: {error}", args.log))?;
    let mut matcher: Box<dyn Matcher> = if args.tiles.is_empty() {
        eprintln!("nav-replay: no --tiles, so no fix is matched; navigation follows the raw fixes");
        Box::new(NoMatcher)
    } else {
        Box::new(TileMatcher::open(args.tiles.clone()).map_err(|error| format!("tiles: {error}"))?)
    };
    let replayed = replay(reader, matcher.as_mut(), args.fixes)
        .map_err(|error| format!("{}: {error}", args.log))?;

    let out: Box<dyn Write> = match &args.out {
        Some(path) => Box::new(File::create(path).map_err(|error| format!("{path}: {error}"))?),
        None => Box::new(io::stdout().lock()),
    };
    let mut out = BufWriter::new(out);
    let written = replayed
        .results
        .iter()
        .try_for_each(|result| writeln!(out, "{}", line(result)))
        .and_then(|()| out.flush());
    written.map_err(|error| format!("writing the results: {error}"))?;
    eprint!("{}", summary(&replayed));
    Ok(())
}

/// A result as its JSON line.
fn line(result: &FixResult) -> Value {
    let replayed = &result.replayed;
    // Rounded to the millisecond from the whole microseconds, so the number printed is the
    // nearest to three decimals that there is.
    let elapsed_s = (result.elapsed_us.saturating_add(500) / 1000) as f64 / 1000.0;
    json!({
        "elapsed_s": elapsed_s,
        "timestamp_ms": result.fix.timestamp_ms,
        "fix_id": result.fix.fix_id,
        "starts_route": result.starts_route,
        "lat": result.fix.lat,
        "lng": result.fix.lng,
        "accuracy": result.fix.horizontal_accuracy,
        "speed": result.fix.speed,
        "course": result.fix.course,
        "route_index": result.route_index,
        "matched": result.matched.map(|m| json!({
            "lat": m.lat,
            "lng": m.lng,
            "interpolated": proto::MatchedPosition::from(m).interpolated,
            "heading": m.heading,
            "edge_id": m.edge_id,
            "distance_along_edge": m.distance_along_edge,
        })),
        "followed_match": replayed.followed_match,
        "status": status_name(replayed.status),
        "deviation": deviation_name(replayed.deviation),
        "deviation_meters": replayed.deviation_meters,
        "step_index": replayed.step_index,
        "estimate_retained": replayed.estimate_retained,
        "off_route": replayed.off_route.as_deref().map(estimate_json),
        "estimate_decides": replayed.estimate_decides,
        "recorded": result.recorded.as_ref().map(|r| json!({
            "deviation": deviation_name(r.deviation),
            "deviation_meters": r.deviation_meters,
            "followed_match": r.followed_match,
            "estimate_retained": r.estimate_retained,
            "estimate_decides": r.estimate_decides,
        })),
        "recorded_probability": result
            .recorded
            .as_ref()
            .and_then(|r| r.off_route.as_ref())
            .map(|e| e.probability),
        "agrees": result.recorded.as_ref().map(|r| agrees(replayed, r)),
    })
}

/// An off-route estimate as a line's `off_route` object: every field the log keeps.
fn estimate_json(e: &proto::OffRouteEstimate) -> Value {
    json!({
        "model": e.model,
        "probability": e.probability,
        "level": level_name(e.level),
        "prior": e.prior,
        "hazard": e.hazard,
        "floor": e.floor,
        "evidence": e.evidence,
        "lateral_term": e.lateral_term,
        "heading_term": e.heading_term,
        "identity_term": e.identity_term,
        "matched_term": e.matched_term,
        "distance_meters": e.distance_meters,
        "lateral_meters": e.lateral_meters,
        "lane_offset_meters": e.lane_offset_meters,
        "half_width_meters": e.half_width_meters,
        "along_meters": e.along_meters,
        "near_branch": e.near_branch,
        "edge_on_route": e.edge_on_route,
        "heading_source": e.heading_source.map(heading_source_name),
        "matched_distance_meters": e.matched_distance_meters,
    })
}

fn level_name(level: i32) -> &'static str {
    match off_route_estimate::Level::try_from(level) {
        Ok(off_route_estimate::Level::OnRoute) => "on_route",
        Ok(off_route_estimate::Level::Suspect) => "suspect",
        Ok(off_route_estimate::Level::OffRoute) => "off_route",
        Ok(off_route_estimate::Level::Unspecified) | Err(_) => "unspecified",
    }
}

fn heading_source_name(source: i32) -> &'static str {
    match off_route_estimate::HeadingSource::try_from(source) {
        Ok(off_route_estimate::HeadingSource::Course) => "course",
        Ok(off_route_estimate::HeadingSource::Displacement) => "displacement",
        Ok(off_route_estimate::HeadingSource::Unspecified) | Err(_) => "unspecified",
    }
}

fn status_name(status: i32) -> &'static str {
    match fix_outcome::Status::try_from(status) {
        Ok(fix_outcome::Status::Navigating) => "navigating",
        Ok(fix_outcome::Status::Complete) => "complete",
        Ok(fix_outcome::Status::Idle) => "idle",
        Ok(fix_outcome::Status::Unspecified) | Err(_) => "unspecified",
    }
}

fn deviation_name(deviation: i32) -> &'static str {
    match fix_outcome::Deviation::try_from(deviation) {
        Ok(fix_outcome::Deviation::OnRoute) => "on_route",
        Ok(fix_outcome::Deviation::OffStep) => "off_step",
        Ok(fix_outcome::Deviation::OffRoute) => "off_route",
        Ok(fix_outcome::Deviation::Unspecified) | Err(_) => "unspecified",
    }
}

fn mode_name(mode: i32) -> &'static str {
    match proto::TravelMode::try_from(mode) {
        Ok(proto::TravelMode::Driving) => "driving",
        Ok(proto::TravelMode::Cycling) => "cycling",
        Ok(proto::TravelMode::Walking) => "walking",
        Ok(proto::TravelMode::Unspecified) | Err(_) => "unspecified",
    }
}

fn is_off_route(outcome: &proto::FixOutcome) -> bool {
    outcome.deviation == fix_outcome::Deviation::OffRoute as i32
}

/// How many of `flags` are set, and in how many runs of consecutive set flags.
fn count_and_episodes(flags: impl IntoIterator<Item = bool>) -> (usize, usize) {
    let (mut count, mut episodes, mut before) = (0, 0, false);
    for flag in flags {
        if flag {
            count += 1;
            if !before {
                episodes += 1;
            }
        }
        before = flag;
    }
    (count, episodes)
}

/// How far an estimate's level goes toward off the route: 0 on it, 1 suspected off, 2 off.
fn level_rank(estimate: &proto::OffRouteEstimate) -> u8 {
    match off_route_estimate::Level::try_from(estimate.level) {
        Ok(off_route_estimate::Level::Suspect) => 1,
        Ok(off_route_estimate::Level::OffRoute) => 2,
        Ok(off_route_estimate::Level::OnRoute | off_route_estimate::Level::Unspecified)
        | Err(_) => 0,
    }
}

/// The summary's lines for the off-route detector's estimates: how many fixes the replay
/// estimated, the highest probability, when it first reached each level, and how its
/// estimates compare with the recorded ones.
fn estimates_summary(results: &[FixResult]) -> String {
    let estimated: Vec<(&FixResult, &proto::OffRouteEstimate)> = results
        .iter()
        .filter_map(|r| Some((r, r.replayed.off_route.as_deref()?)))
        .collect();
    let highest = estimated
        .iter()
        .map(|(_, e)| e.probability)
        .reduce(f64::max)
        .map_or_else(|| "none".to_owned(), |p| format!("{p:.6}"));
    let first = |rank: u8| {
        estimated
            .iter()
            .find(|(_, e)| level_rank(e) >= rank)
            .map_or_else(
                || "never".to_owned(),
                |(r, _)| format!("elapsed_s {:.3}", r.elapsed_us as f64 / 1e6),
            )
    };
    let comparisons: Vec<EstimateComparison> = results
        .iter()
        .filter_map(|r| Some(compare_estimates(&r.replayed, r.recorded.as_ref()?)))
        .collect();
    let differences: Vec<f64> = comparisons
        .iter()
        .filter_map(|c| match c {
            EstimateComparison::Compared {
                probability_difference,
                ..
            } => Some(*probability_difference),
            _ => None,
        })
        .collect();
    let largest = differences
        .iter()
        .copied()
        .reduce(f64::max)
        .map_or_else(|| "none".to_owned(), |d| format!("{d:.3e}"));
    let count =
        |kind: fn(&EstimateComparison) -> bool| comparisons.iter().filter(|c| kind(c)).count();
    format!(
        "off-route estimates, replay: {} fixes, highest probability {highest}\n\
         first suspect: {}, first off route: {}\n\
         estimates compared with the recording: {}, largest probability difference: {largest}\n\
         estimates on one side only: {}, of other models: {}\n",
        estimated.len(),
        first(1),
        first(2),
        differences.len(),
        count(|c| matches!(c, EstimateComparison::OneSide)),
        count(|c| matches!(c, EstimateComparison::OtherModels)),
    )
}

/// The summary for stderr. Off-route episodes in the recording are counted over the fixes
/// the app recorded an outcome for, in order, since it recorded nothing for the others.
fn summary(replayed: &Replay) -> String {
    let header = &replayed.header;
    let results = &replayed.results;
    let matched = results.iter().filter(|r| r.matched.is_some()).count();
    let (replay_off, replay_episodes) =
        count_and_episodes(results.iter().map(|r| is_off_route(&r.replayed)));
    let (recorded_off, recorded_episodes) = count_and_episodes(
        results
            .iter()
            .filter_map(|r| r.recorded.as_ref())
            .map(is_off_route),
    );
    let compared: Vec<(&FixResult, bool)> = results
        .iter()
        .filter_map(|r| Some((r, agrees(&r.replayed, r.recorded.as_ref()?))))
        .collect();
    let agreeing = compared.iter().filter(|(_, agree)| *agree).count();
    let first_disagreement = match compared.iter().find(|(_, agree)| !agree) {
        Some((r, _)) => format!(
            "at elapsed_s {:.3}, timestamp_ms {}",
            r.elapsed_us as f64 / 1e6,
            r.fix.timestamp_ms
        ),
        None => "none".to_owned(),
    };
    format!(
        "mode: {}, platform: {}, app version: {} ({})\n\
         fixes replayed: {}, navigation operations: {}\n\
         routes: {}\n\
         matched: {matched}\n\
         off route, replay: {replay_off} outcomes in {replay_episodes} episodes\n\
         off route, recording: {recorded_off} outcomes in {recorded_episodes} episodes\n\
         recorded outcomes: {}, agreeing: {agreeing}, disagreeing: {}\n\
         first disagreement: {first_disagreement}\n\
         {}\
         truncated: {}\n",
        mode_name(header.mode),
        header.platform,
        header.app_version,
        header.build_number,
        replayed.fix_count,
        results.len(),
        replayed.routes,
        compared.len(),
        compared.len() - agreeing,
        estimates_summary(results),
        if replayed.truncated { "yes" } else { "no" },
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use routing_flutter::api::matching::{MatchKind, MatchedPosition};

    fn result(matched: Option<MatchedPosition>) -> FixResult {
        FixResult {
            elapsed_us: 1_500_000,
            fix: proto::Fix {
                lat: 47.6,
                lng: -122.3,
                horizontal_accuracy: 5.0,
                timestamp_ms: 1_000,
                ..Default::default()
            },
            starts_route: false,
            route_index: 0,
            matched,
            replayed: proto::FixOutcome::default(),
            recorded: None,
        }
    }

    /// A match's line says which edge it was on and how far along, or null for each where
    /// the matcher didn't say.
    #[test]
    fn a_match_names_its_edge() {
        let matched = MatchedPosition {
            lat: 47.6001,
            lng: -122.3,
            kind: MatchKind::Matched,
            heading: Some(90.0),
            edge_id: Some(2_398_591_123_456),
            distance_along_edge: Some(0.25),
        };
        let with = line(&result(Some(matched)));
        assert_eq!(with["matched"]["edge_id"], 2_398_591_123_456_u64);
        assert_eq!(with["matched"]["distance_along_edge"], 0.25);
        assert_eq!(with["matched"]["heading"], 90.0);

        let without = line(&result(Some(MatchedPosition {
            edge_id: None,
            distance_along_edge: None,
            ..matched
        })));
        let object = without["matched"].as_object().unwrap();
        assert_eq!(object["edge_id"], Value::Null);
        assert_eq!(object["distance_along_edge"], Value::Null);
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "distance_along_edge",
                "edge_id",
                "heading",
                "interpolated",
                "lat",
                "lng"
            ]
        );
    }

    fn estimate(probability: f64, level: off_route_estimate::Level) -> proto::OffRouteEstimate {
        proto::OffRouteEstimate {
            model: 2,
            probability,
            level: level as i32,
            prior: 0.01,
            hazard: 0.001,
            floor: 0.0,
            lateral_term: 0.5,
            heading_term: Some(-0.25),
            identity_term: None,
            matched_term: Some(1.5),
            evidence: 1.75,
            distance_meters: 4.0,
            lateral_meters: -4.0,
            lane_offset_meters: -1.5,
            half_width_meters: 3.5,
            along_meters: 120.0,
            near_branch: true,
            edge_on_route: Some(true),
            heading_source: Some(off_route_estimate::HeadingSource::Course as i32),
            matched_distance_meters: None,
        }
    }

    /// A line's `off_route` object has every field of the estimate, or is null without one;
    /// `recorded_probability` is the recorded estimate's, or null.
    #[test]
    fn an_estimate_is_written_whole_or_as_null() {
        let mut with = result(None);
        with.replayed.off_route =
            Some(Box::new(estimate(0.25, off_route_estimate::Level::Suspect)));
        with.recorded = Some(proto::FixOutcome {
            off_route: Some(Box::new(estimate(
                0.375,
                off_route_estimate::Level::Suspect,
            ))),
            ..Default::default()
        });
        let line = line(&with);
        let object = line["off_route"].as_object().unwrap();
        let mut keys: Vec<&str> = object.keys().map(String::as_str).collect();
        keys.sort_unstable();
        assert_eq!(
            keys,
            [
                "along_meters",
                "distance_meters",
                "edge_on_route",
                "evidence",
                "floor",
                "half_width_meters",
                "hazard",
                "heading_source",
                "heading_term",
                "identity_term",
                "lane_offset_meters",
                "lateral_meters",
                "lateral_term",
                "level",
                "matched_distance_meters",
                "matched_term",
                "model",
                "near_branch",
                "prior",
                "probability"
            ]
        );
        assert_eq!(object["probability"], 0.25);
        assert_eq!(object["level"], "suspect");
        assert_eq!(object["heading_source"], "course");
        assert_eq!(object["heading_term"], -0.25);
        assert_eq!(object["identity_term"], Value::Null);
        assert_eq!(object["edge_on_route"], true);
        assert_eq!(object["model"], 2);
        assert_eq!(line["recorded_probability"], 0.375);

        let without = line_of_nothing();
        assert_eq!(without["off_route"], Value::Null);
        assert_eq!(without["recorded_probability"], Value::Null);
    }

    fn line_of_nothing() -> Value {
        let mut bare = result(None);
        bare.recorded = Some(proto::FixOutcome::default());
        line(&bare)
    }

    /// The summary says how many fixes were estimated, the highest probability, when each
    /// level was first reached (at or above it), and how the estimates compare.
    #[test]
    fn the_summary_tells_of_the_estimates() {
        use off_route_estimate::Level;
        let at = |elapsed_us: u64,
                  replayed: Option<proto::OffRouteEstimate>,
                  recorded: Option<Option<proto::OffRouteEstimate>>| {
            let mut r = result(None);
            r.elapsed_us = elapsed_us;
            r.replayed.off_route = replayed.map(Box::new);
            r.recorded = recorded.map(|e| proto::FixOutcome {
                off_route: e.map(Box::new),
                ..Default::default()
            });
            r
        };
        let other_model = proto::OffRouteEstimate {
            model: 1,
            ..estimate(0.5, Level::OnRoute)
        };
        let results = [
            // A route's start: no estimate either side.
            at(1_000_000, None, Some(None)),
            at(
                2_000_000,
                Some(estimate(0.1, Level::OnRoute)),
                Some(Some(estimate(0.1, Level::OnRoute))),
            ),
            // Straight to off route: suspect is first reached here too.
            at(
                3_000_000,
                Some(estimate(0.97, Level::OffRoute)),
                Some(Some(estimate(0.9699, Level::OffRoute))),
            ),
            at(4_250_000, Some(estimate(0.99, Level::OffRoute)), Some(None)),
            at(
                5_000_000,
                Some(estimate(0.2, Level::OnRoute)),
                Some(Some(other_model)),
            ),
            at(6_000_000, Some(estimate(0.3, Level::Suspect)), None),
        ];
        let summary = estimates_summary(&results);
        assert_eq!(
            summary,
            "off-route estimates, replay: 5 fixes, highest probability 0.990000\n\
             first suspect: elapsed_s 3.000, first off route: elapsed_s 3.000\n\
             estimates compared with the recording: 2, largest probability difference: 1.000e-4\n\
             estimates on one side only: 1, of other models: 1\n"
        );
        assert_eq!(
            estimates_summary(&results[..2]),
            "off-route estimates, replay: 1 fixes, highest probability 0.100000\n\
             first suspect: never, first off route: never\n\
             estimates compared with the recording: 1, largest probability difference: 0.000e0\n\
             estimates on one side only: 0, of other models: 0\n"
        );
    }
}
