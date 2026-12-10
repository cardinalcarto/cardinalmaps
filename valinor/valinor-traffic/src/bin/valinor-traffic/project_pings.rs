//! `project-pings`: places each bus trip's stops and each vehicle report along the trip's
//! shape, in the same meters-along-the-shape frame as `match-shapes`' `shape_edges.csv`.
//!
//! Writes:
//! - `stops.parquet`: every bus trip's stops, placed along its shape;
//! - `pings/<day>.parquet`: every deduplicated report of each day, placed (or with the reason
//!   it wasn't), one file per input file, named after it.
//!
//! Given several versions of the static feed, trip IDs in both files are the version-qualified
//! keys a trip instance resolved to on its service date (`valinor_traffic::gtfs::FeedSet`), so
//! later stages join them to the right version's stops and shape; with one feed they are the
//! feed's own.

use std::collections::{BTreeMap, HashMap};
use std::fs::File;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{Context, anyhow};
use arrow_array::builder::{
    BooleanBuilder, Float64Builder, Int64Builder, StringBuilder, UInt32Builder,
};
use arrow_array::{ArrayRef, RecordBatch};
use parquet::arrow::ArrowWriter;
use parquet::basic::{Compression, ZstdLevel};
use parquet::file::properties::WriterProperties;
use valinor_traffic::feed_profile::{StoppedAtStop, read_conventions};
use valinor_traffic::gtfs::{Feed, FeedSet, service_date};
use valinor_traffic::polyline::Polyline;
use valinor_traffic::project::{
    PlacedReport, PlacedStop, ProjectSettings, Reject, place_reports, place_stops,
};
use valinor_traffic::shape_match::MatchSettings;
use valinor_traffic::vehicle_positions::{TripInstance, read_day};

pub(crate) fn run(
    gtfs: &[PathBuf],
    feed_profile: &Path,
    out: &Path,
    positions: &[PathBuf],
) -> anyhow::Result<()> {
    let stopped_at_stop: StoppedAtStop = read_conventions(feed_profile)?.stopped_at_stop;
    let set = FeedSet::read(gtfs).context("reading the GTFS feed")?;
    let feed = &set.feed;
    tracing::info!(
        "{} bus shapes, {} bus trips; STOPPED_AT is at the {stopped_at_stop:?} stop",
        feed.shapes.len(),
        feed.trips.len()
    );
    // The same lines `match-shapes` measured edges along.
    let match_settings = MatchSettings::default();
    let lines: Vec<Polyline> = feed
        .shapes
        .iter()
        .map(|s| match_settings.polyline(&s.points))
        .collect();
    let settings = ProjectSettings::default();
    let stops: HashMap<&str, Vec<PlacedStop>> = feed
        .trips
        .iter()
        .map(|(id, trip)| {
            let shape = trip.shape;
            let placed = place_stops(
                trip,
                &feed.shapes[shape],
                &lines[shape],
                &feed.stops,
                &settings,
            );
            (id.as_str(), placed)
        })
        .collect();

    std::fs::create_dir_all(out.join("pings"))?;
    write_parquet(&out.join("stops.parquet"), &stops_batch(&set, &stops)?)?;

    for path in positions {
        let name = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or_else(|| anyhow!("no file name in {}", path.display()))?;
        let day = read_day(path).with_context(|| format!("reading {}", path.display()))?;
        let mut table = PingTable::default();
        let mut rejects: BTreeMap<&'static str, usize> = BTreeMap::new();
        let (mut reports, mut stopped) = (0usize, 0usize);
        for (instance, day_reports) in &day.instances {
            let date = service_date(&instance.start_date, name);
            let key = set.trip_key(&instance.trip_id, &date);
            let trip = key.as_deref().and_then(|k| feed.trips.get_key_value(k));
            let placed: Vec<PlacedReport> = match trip {
                Some((key, trip)) => place_reports(
                    trip,
                    &lines[trip.shape],
                    &stops[key.as_str()],
                    day_reports,
                    &settings,
                    stopped_at_stop,
                ),
                None => day_reports
                    .iter()
                    .map(|&report| PlacedReport {
                        report,
                        next_stop: None,
                        at_stop: None,
                        along_m: None,
                        offset_m: None,
                        repeated_fix: false,
                        reject: Some(Reject::UnknownTrip),
                        unwindowed: None,
                    })
                    .collect(),
            };
            for p in &placed {
                reports += 1;
                stopped += usize::from(p.report.stopped);
                if let Some(r) = p.reject {
                    *rejects.entry(r.as_str()).or_default() += 1;
                }
            }
            table.push(feed, instance, trip.map(|(k, _)| k.as_str()), &placed)?;
        }
        tracing::info!(
            "{name}: {} rows, {} incomplete, {} duplicates; {reports} reports, \
             {stopped} stopped; rejected {rejects:?}",
            day.stats.rows,
            day.stats.incomplete,
            day.stats.duplicates,
        );
        write_parquet(
            &out.join("pings").join(format!("{name}.parquet")),
            &table.finish()?,
        )?;
    }
    Ok(())
}

/// A stop or report index as a column value.
fn index(i: usize) -> anyhow::Result<u32> {
    u32::try_from(i).map_err(|_| anyhow!("index {i} doesn't fit in a u32"))
}

pub(crate) fn write_parquet(path: &Path, batch: &RecordBatch) -> anyhow::Result<()> {
    let props = WriterProperties::builder()
        .set_compression(Compression::ZSTD(ZstdLevel::try_new(3)?))
        .build();
    let file = File::create(path).with_context(|| format!("creating {}", path.display()))?;
    let mut writer = ArrowWriter::try_new(file, batch.schema(), Some(props))?;
    writer.write(batch)?;
    writer.close()?;
    Ok(())
}

fn stops_batch(
    set: &FeedSet,
    stops: &HashMap<&str, Vec<PlacedStop>>,
) -> anyhow::Result<RecordBatch> {
    let feed = &set.feed;
    let mut trip_id = StringBuilder::new();
    let mut route_id = StringBuilder::new();
    let mut shape_id = StringBuilder::new();
    let mut stop_index = UInt32Builder::new();
    let mut stop_sequence = UInt32Builder::new();
    let mut stop_id = StringBuilder::new();
    let mut shape_m = Float64Builder::new();
    let mut offset_m = Float64Builder::new();
    let mut placement = StringBuilder::new();
    let mut arrival_s = UInt32Builder::new();
    let mut departure_s = UInt32Builder::new();
    let mut timepoint = BooleanBuilder::new();
    // Sorted, so the file is stable from run to run.
    let mut ids: Vec<&str> = stops.keys().copied().collect();
    ids.sort_unstable();
    for id in ids {
        let trip = &feed.trips[id];
        for (i, (stop, placed)) in trip.stops.iter().zip(&stops[id]).enumerate() {
            trip_id.append_value(id);
            route_id.append_value(&trip.route_id);
            shape_id.append_value(&feed.shapes[trip.shape].shape_id);
            stop_index.append_value(index(i)?);
            stop_sequence.append_value(stop.stop_sequence);
            stop_id.append_value(set.raw_id(&stop.stop_id));
            shape_m.append_option(placed.along_m);
            offset_m.append_option(placed.offset_m);
            placement.append_value(placed.placement.as_str());
            arrival_s.append_option(stop.arrival_s);
            departure_s.append_option(stop.departure_s);
            timepoint.append_value(stop.timepoint);
        }
    }
    let columns: Vec<(&str, ArrayRef)> = vec![
        ("trip_id", Arc::new(trip_id.finish())),
        ("route_id", Arc::new(route_id.finish())),
        ("shape_id", Arc::new(shape_id.finish())),
        ("stop_index", Arc::new(stop_index.finish())),
        ("stop_sequence", Arc::new(stop_sequence.finish())),
        ("stop_id", Arc::new(stop_id.finish())),
        ("shape_m", Arc::new(shape_m.finish())),
        ("offset_m", Arc::new(offset_m.finish())),
        ("placement", Arc::new(placement.finish())),
        ("arrival_s", Arc::new(arrival_s.finish())),
        ("departure_s", Arc::new(departure_s.finish())),
        ("timepoint", Arc::new(timepoint.finish())),
    ];
    Ok(RecordBatch::try_from_iter(columns)?)
}

/// The columns of a day's placed reports.
#[derive(Default)]
struct PingTable {
    start_date: StringBuilder,
    trip_id: StringBuilder,
    vehicle_id: StringBuilder,
    route_id: StringBuilder,
    shape_id: StringBuilder,
    timestamp: Int64Builder,
    lon: Float64Builder,
    lat: Float64Builder,
    stop_sequence: UInt32Builder,
    next_stop: UInt32Builder,
    at_stop: UInt32Builder,
    stopped: BooleanBuilder,
    repeated_fix: BooleanBuilder,
    shape_m: Float64Builder,
    offset_m: Float64Builder,
    reject: StringBuilder,
    unwindowed_shape_m: Float64Builder,
    unwindowed_offset_m: Float64Builder,
}

impl PingTable {
    /// Adds a trip instance's reports, under the key its trip resolved to (`None` if it
    /// didn't, when the instance's own trip ID is written).
    fn push(
        &mut self,
        feed: &Feed,
        instance: &TripInstance,
        key: Option<&str>,
        placed: &[PlacedReport],
    ) -> anyhow::Result<()> {
        let trip = key.and_then(|k| feed.trips.get(k));
        let trip_id = key.unwrap_or(&instance.trip_id);
        let route = trip.map(|t| t.route_id.as_str());
        let shape = trip.map(|t| feed.shapes[t.shape].shape_id.as_str());
        for p in placed {
            self.start_date.append_value(&instance.start_date);
            self.trip_id.append_value(trip_id);
            self.vehicle_id.append_value(&instance.vehicle_id);
            self.route_id.append_option(route);
            self.shape_id.append_option(shape);
            self.timestamp.append_value(p.report.timestamp);
            self.lon.append_value(p.report.lnglat.0);
            self.lat.append_value(p.report.lnglat.1);
            self.stop_sequence.append_option(p.report.stop_sequence);
            self.next_stop
                .append_option(p.next_stop.map(index).transpose()?);
            self.at_stop
                .append_option(p.at_stop.map(index).transpose()?);
            self.stopped.append_value(p.report.stopped);
            self.repeated_fix.append_value(p.repeated_fix);
            self.shape_m.append_option(p.along_m);
            self.offset_m.append_option(p.offset_m);
            self.reject.append_option(p.reject.map(Reject::as_str));
            self.unwindowed_shape_m
                .append_option(p.unwindowed.map(|u| u.along_m));
            self.unwindowed_offset_m
                .append_option(p.unwindowed.map(|u| u.offset_m));
        }
        Ok(())
    }

    fn finish(mut self) -> anyhow::Result<RecordBatch> {
        let columns: Vec<(&str, ArrayRef)> = vec![
            ("start_date", Arc::new(self.start_date.finish())),
            ("trip_id", Arc::new(self.trip_id.finish())),
            ("vehicle_id", Arc::new(self.vehicle_id.finish())),
            ("route_id", Arc::new(self.route_id.finish())),
            ("shape_id", Arc::new(self.shape_id.finish())),
            ("timestamp", Arc::new(self.timestamp.finish())),
            ("lon", Arc::new(self.lon.finish())),
            ("lat", Arc::new(self.lat.finish())),
            ("stop_sequence", Arc::new(self.stop_sequence.finish())),
            ("next_stop", Arc::new(self.next_stop.finish())),
            ("at_stop", Arc::new(self.at_stop.finish())),
            ("stopped", Arc::new(self.stopped.finish())),
            ("repeated_fix", Arc::new(self.repeated_fix.finish())),
            ("shape_m", Arc::new(self.shape_m.finish())),
            ("offset_m", Arc::new(self.offset_m.finish())),
            ("reject", Arc::new(self.reject.finish())),
            (
                "unwindowed_shape_m",
                Arc::new(self.unwindowed_shape_m.finish()),
            ),
            (
                "unwindowed_offset_m",
                Arc::new(self.unwindowed_offset_m.finish()),
            ),
        ];
        Ok(RecordBatch::try_from_iter(columns)?)
    }
}
