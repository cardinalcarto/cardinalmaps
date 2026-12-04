//! Measures a transit server's planner the way the global deployment uses it: one planner over
//! a whole build, trips within cities, latency per city, and how much heap it takes.
//!
//! ```text
//! cargo run --release -p valinor-transit-plan --example planet_bench -- \
//!     --build DIR --tiles TILES.tar [--feeds-file FILE] [--trips FILE] [--date YYYY-MM-DD] \
//!     [--times 08:00,12:00,17:00] [--repeat N] [--threads N] [--cache DIR] [--read-only]
//!     [--trusted]
//! ```
//!
//! - `--feeds-file`: feed IDs to load, one per line (all of the build's when absent).
//! - `--trips`: a JSON list of `{"name", "tz", "origin": [lat, lon], "destination": [lat, lon]}`;
//!   `planet_trips.json` beside this file when absent. Trips sharing a name are one city.
//! - `--date`: the local service date of every departure; tomorrow (UTC) when absent.
//! - Each trip is planned at each of `--times`, local, `--repeat` times (2 by default), as if
//!   asked two hours before it departs. `--threads` plan concurrently (1 by default).
//! - `--cache`: a writable directory for the service window's file, as a server has; the window
//!   is then built when the planner opens. Without it, the window is built on the heap by the
//!   first plan.
//! - `--read-only`: open the build as a server does, writing nothing; it must have been prepared
//!   (`valinor-transit-build prepare`) for these feeds and tiles.
//! - `--trusted`: skip checking timetables' and snap files' SHA-256, as a server does.
//!
//! It prints the time to open the planner, the first plan apart (it pays for anything built
//! lazily), each city's p50, p95 and maximum over the rest, and the peak live heap (counted by
//! this binary's allocator) and resident anonymous memory. Mapped files are page cache and
//! aren't counted against the heap.
#![allow(
    clippy::print_stdout,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss,
    clippy::too_many_lines,
    reason = "a reporting tool"
)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::collections::BTreeMap;
use std::error::Error;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::time::Instant;

use jiff::civil::{Date, Time};
use jiff::tz::TimeZone;
use valinor_transit_plan::{LoadOptions, StreetConfig, StreetPlanner, TransitBuild};

static LIVE: AtomicU64 = AtomicU64::new(0);
static PEAK: AtomicU64 = AtomicU64::new(0);

/// The system allocator, counting live bytes.
struct Counting;

// SAFETY: every call is forwarded to the system allocator unchanged; only counters change.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc`'s contract.
        let ptr = unsafe { System.alloc(layout) };
        if !ptr.is_null() {
            grow(layout.size());
        }
        ptr
    }
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        // SAFETY: the caller upholds `alloc_zeroed`'s contract.
        let ptr = unsafe { System.alloc_zeroed(layout) };
        if !ptr.is_null() {
            grow(layout.size());
        }
        ptr
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: the caller upholds `dealloc`'s contract.
        unsafe { System.dealloc(ptr, layout) };
        LIVE.fetch_sub(layout.size() as u64, Ordering::Relaxed);
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        // SAFETY: the caller upholds `realloc`'s contract.
        let out = unsafe { System.realloc(ptr, layout, new_size) };
        if !out.is_null() {
            LIVE.fetch_sub(layout.size() as u64, Ordering::Relaxed);
            grow(new_size);
        }
        out
    }
}

fn grow(size: usize) {
    let now = LIVE.fetch_add(size as u64, Ordering::Relaxed) + size as u64;
    PEAK.fetch_max(now, Ordering::Relaxed);
}

#[global_allocator]
static GLOBAL: Counting = Counting;

fn gb(bytes: u64) -> f64 {
    bytes as f64 / 1e9
}

/// One `/proc/self/status` field, in bytes.
fn status_bytes(key: &str) -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|status| {
            let line = status
                .lines()
                .find(|line| line.starts_with(key))?
                .to_owned();
            line.split_whitespace().nth(1)?.parse::<u64>().ok()
        })
        .map_or(0, |kb| kb * 1024)
}

fn memory() -> String {
    format!(
        "live heap {:.2} GB (peak {:.2}), RssAnon {:.2} GB, RssFile {:.2} GB",
        gb(LIVE.load(Ordering::Relaxed)),
        gb(PEAK.load(Ordering::Relaxed)),
        gb(status_bytes("RssAnon:")),
        gb(status_bytes("RssFile:"))
    )
}

fn flag(name: &str) -> Option<String> {
    let mut args = std::env::args();
    while let Some(arg) = args.next() {
        if arg == format!("--{name}") {
            return args.next();
        }
    }
    None
}

#[derive(serde::Deserialize)]
struct Trip {
    name: String,
    tz: String,
    origin: [f64; 2],
    destination: [f64; 2],
}

/// One plan to make.
struct Request {
    city: String,
    body: String,
    now: i64,
}

fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    let index = ((sorted.len() as f64 - 1.0) * fraction).round() as usize;
    sorted[index.min(sorted.len() - 1)]
}

fn requests(
    trips: &[Trip],
    date: Date,
    times: &[Time],
    repeat: usize,
) -> Result<Vec<Request>, Box<dyn Error>> {
    let mut out = Vec::new();
    for _ in 0..repeat {
        for &time in times {
            for trip in trips {
                let zone = TimeZone::get(&trip.tz)?;
                let departure = date
                    .to_datetime(time)
                    .to_zoned(zone)?
                    .timestamp()
                    .as_second();
                let body = serde_json::json!({
                    "origin": {"lat": trip.origin[0], "lon": trip.origin[1]},
                    "destination": {"lat": trip.destination[0], "lon": trip.destination[1]},
                    "departure": departure,
                })
                .to_string();
                out.push(Request {
                    city: trip.name.clone(),
                    body,
                    now: departure - 2 * 3600,
                });
            }
        }
    }
    Ok(out)
}

fn main() -> Result<(), Box<dyn Error>> {
    let build_dir = PathBuf::from(flag("build").ok_or("--build DIR")?);
    let tiles = flag("tiles").ok_or("--tiles TILES.tar")?;
    let feeds: Option<Vec<String>> = match flag("feeds-file") {
        Some(path) => Some(
            std::fs::read_to_string(path)?
                .lines()
                .filter(|line| !line.trim().is_empty())
                .map(str::to_owned)
                .collect(),
        ),
        None => None,
    };
    let trips_path = flag("trips").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("examples/planet_trips.json"),
        PathBuf::from,
    );
    let trips: Vec<Trip> = serde_json::from_slice(&std::fs::read(&trips_path)?)?;
    let date: Date = match flag("date") {
        Some(text) => text.parse()?,
        None => jiff::Zoned::now()
            .with_time_zone(TimeZone::UTC)
            .date()
            .tomorrow()?,
    };
    let departure_times: Vec<Time> = flag("times")
        .unwrap_or_else(|| "08:00,12:00,17:00".to_owned())
        .split(',')
        .map(str::parse)
        .collect::<Result<_, _>>()?;
    let repeat: usize = flag("repeat").map_or(Ok(2), |n| n.parse())?;
    let threads: usize = flag("threads").map_or(Ok(1), |n| n.parse())?;
    if threads == 0 {
        return Err("--threads must be at least 1".into());
    }

    let started = Instant::now();
    let read_only = std::env::args().any(|arg| arg == "--read-only");
    let options = LoadOptions {
        write_prepared: !read_only,
        verify_checksums: !std::env::args().any(|arg| arg == "--trusted"),
        ..LoadOptions::default()
    };
    let build = TransitBuild::load_with_options(&build_dir, feeds.as_deref(), options)?;
    println!(
        "loaded {} feeds, {} stops in {:.1} s; {}",
        build.set.part_count(),
        build.set.stop_count(),
        started.elapsed().as_secs_f64(),
        memory()
    );
    let config = StreetConfig {
        window_cache: flag("cache").map(PathBuf::from),
        ..StreetConfig::default()
    };
    let planner = StreetPlanner::from_build(build, &[tiles.as_str()], config)?;
    println!(
        "opened the planner after {:.1} s; {}",
        started.elapsed().as_secs_f64(),
        memory()
    );

    let requests = requests(&trips, date, &departure_times, repeat)?;
    let (first, rest) = requests.split_first().ok_or("no trips")?;
    // The peak covers the cold first plan as well as the rest.
    let peak_anon = AtomicU64::new(status_bytes("RssAnon:"));
    let t = Instant::now();
    let response = planner.plan_json(first.body.as_bytes(), first.now, &|| false);
    peak_anon.fetch_max(status_bytes("RssAnon:"), Ordering::Relaxed);
    println!(
        "first plan ({}): {:.3} s, HTTP {}; ready after {:.1} s; {}",
        first.city,
        t.elapsed().as_secs_f64(),
        response.status,
        started.elapsed().as_secs_f64(),
        memory()
    );

    let latencies: Mutex<BTreeMap<String, Vec<f64>>> = Mutex::new(BTreeMap::new());
    let failures = AtomicUsize::new(0);
    let next = AtomicUsize::new(0);
    let wall = Instant::now();
    std::thread::scope(|scope| {
        for _ in 0..threads {
            scope.spawn(|| {
                while let Some(request) = rest.get(next.fetch_add(1, Ordering::Relaxed)) {
                    let t = Instant::now();
                    let response =
                        planner.plan_json(request.body.as_bytes(), request.now, &|| false);
                    let seconds = t.elapsed().as_secs_f64();
                    if response.status != 200 {
                        failures.fetch_add(1, Ordering::Relaxed);
                        println!(
                            "  {}: HTTP {} {}",
                            request.city,
                            response.status,
                            String::from_utf8_lossy(&response.body)
                                .chars()
                                .take(200)
                                .collect::<String>()
                        );
                    }
                    peak_anon.fetch_max(status_bytes("RssAnon:"), Ordering::Relaxed);
                    latencies
                        .lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .entry(request.city.clone())
                        .or_default()
                        .push(seconds);
                }
            });
        }
    });
    let latencies = latencies
        .into_inner()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    println!(
        "{} plans on {threads} thread(s) in {:.1} s, {} failed",
        rest.len(),
        wall.elapsed().as_secs_f64(),
        failures.load(Ordering::Relaxed)
    );
    let mut all = Vec::new();
    println!(
        "{:<12} {:>5} {:>8} {:>8} {:>8}",
        "city", "plans", "p50 ms", "p95 ms", "max ms"
    );
    for (city, mut seconds) in latencies {
        seconds.sort_by(f64::total_cmp);
        println!(
            "{city:<12} {:>5} {:>8.0} {:>8.0} {:>8.0}",
            seconds.len(),
            percentile(&seconds, 0.5) * 1e3,
            percentile(&seconds, 0.95) * 1e3,
            seconds[seconds.len() - 1] * 1e3
        );
        all.extend(seconds);
    }
    all.sort_by(f64::total_cmp);
    if !all.is_empty() {
        println!(
            "{:<12} {:>5} {:>8.0} {:>8.0} {:>8.0}",
            "all",
            all.len(),
            percentile(&all, 0.5) * 1e3,
            percentile(&all, 0.95) * 1e3,
            all[all.len() - 1] * 1e3
        );
    }
    println!(
        "peak RssAnon while planning {:.2} GB; at the end {}",
        gb(peak_anon.load(Ordering::Relaxed)),
        memory()
    );
    Ok(())
}
