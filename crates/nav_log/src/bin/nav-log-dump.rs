//! Prints a navigation session file one record per line, for reading a trip by eye.
//!
//! Usage: `nav-log-dump <path>`. Each line is the record's time since the session started,
//! in seconds, then its kind and a short summary. Exits 0 for a readable file, even one
//! with a torn last record; 1 if the file can't be opened, isn't a session file, or has a
//! damaged record (after printing the records before it); 2 for wrong usage.

use nav_log::SessionReader;
use nav_log::proto::{self, record::Payload, route, text_log};
use std::fs::File;
use std::process::ExitCode;

fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().collect();
    let [_, path] = args.as_slice() else {
        eprintln!("usage: nav-log-dump <path>");
        return ExitCode::from(2);
    };
    let file = match File::open(path) {
        Ok(file) => file,
        Err(err) => {
            eprintln!("nav-log-dump: {path}: {err}");
            return ExitCode::from(1);
        }
    };
    let mut reader = match SessionReader::new(file) {
        Ok(reader) => reader,
        Err(err) => {
            eprintln!("nav-log-dump: {path}: {err}");
            return ExitCode::from(1);
        }
    };
    let mut count = 0usize;
    for record in reader.by_ref() {
        match record {
            Ok(record) => {
                count += 1;
                println!("{}", line(&record));
            }
            Err(err) => {
                eprintln!("nav-log-dump: {path}: {err} (after {count} records)");
                return ExitCode::from(1);
            }
        }
    }
    let ending = if reader.truncated() {
        "truncated: the last record was torn"
    } else {
        "not truncated"
    };
    println!("{count} records read; {ending}");
    ExitCode::SUCCESS
}

/// One record as a line: elapsed seconds, kind, summary.
fn line(record: &proto::Record) -> String {
    let seconds = record.elapsed_us as f64 / 1_000_000.0;
    let (kind, summary) = match &record.payload {
        None => ("empty", String::new()),
        Some(Payload::Header(header)) => ("header", format!("{header:?}")),
        Some(Payload::Fix(fix)) => ("fix", format!("{fix:?}")),
        Some(Payload::Route(r)) => (
            "route",
            format!(
                "{} {} bytes",
                enum_name(
                    route::Reason::try_from(r.reason).map(|r| r.as_str_name()),
                    r.reason
                ),
                r.navigable.len()
            ),
        ),
        Some(Payload::Command(command)) => ("command", format!("{command:?}")),
        Some(Payload::LocationProblem(problem)) => ("location_problem", format!("{problem:?}")),
        Some(Payload::State(state)) => ("state", format!("{state:?}")),
        Some(Payload::Outcome(outcome)) => ("outcome", format!("{outcome:?}")),
        Some(Payload::RerouteRequest(request)) => ("reroute_request", format!("{request:?}")),
        Some(Payload::Spoken(spoken)) => ("spoken", format!("{spoken:?}")),
        Some(Payload::Text(text)) => (
            "text",
            format!(
                "{} {} {}",
                enum_name(
                    text_log::Level::try_from(text.level).map(|l| l.as_str_name()),
                    text.level
                ),
                enum_name(
                    text_log::Source::try_from(text.source).map(|s| s.as_str_name()),
                    text.source
                ),
                text.message
            ),
        ),
    };
    format!("[{seconds:>12.3}] {kind} {summary}")
}

/// An enum value's name, or its number when this build doesn't know it.
fn enum_name<E>(name: Result<&'static str, E>, value: i32) -> String {
    match name {
        Ok(name) => name.to_string(),
        Err(_) => format!("unknown({value})"),
    }
}
