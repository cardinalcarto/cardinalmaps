//! `nav-replay`: replays a navigation session log through this build's navigation, and
//! writes what it made of each fix as JSON lines, with a summary on stderr.
//!
//! ```text
//! nav-replay <log.cnavlog> [--tiles <tiles.tar>]... [--fixes recorded|all] [--out <file.jsonl>]
//! ```
//!
//! Each line is a navigation operation. One fix can update the old route and start
//! its replacement. The line includes the fix, route index, match, replayed outcome
//! and any recorded comparison. Without `--tiles` nothing is matched, so navigation follows the raw fixes.
//! `--fixes` says which fixes navigation is given (see [`Fixes`]); `recorded` by default. Lines go
//! to `--out`, or to stdout.
//!
//! Exits 0 when the session was replayed, whatever it found; 1 when the log or the tiles
//! can't be used; 2 for arguments it doesn't understand.

use nav_log::SessionReader;
use nav_log::proto::{self, fix_outcome};
use nav_replay::{FixResult, Fixes, Matcher, NoMatcher, Replay, TileMatcher, agrees, replay};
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
        })),
        "followed_match": replayed.followed_match,
        "status": status_name(replayed.status),
        "deviation": deviation_name(replayed.deviation),
        "deviation_meters": replayed.deviation_meters,
        "step_index": replayed.step_index,
        "recorded": result.recorded.as_ref().map(|r| json!({
            "deviation": deviation_name(r.deviation),
            "deviation_meters": r.deviation_meters,
            "followed_match": r.followed_match,
        })),
        "agrees": result.recorded.as_ref().map(|r| agrees(replayed, r)),
    })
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
        if replayed.truncated { "yes" } else { "no" },
    )
}
