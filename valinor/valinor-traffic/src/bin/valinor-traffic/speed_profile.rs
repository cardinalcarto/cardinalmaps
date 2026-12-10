//! `speed-profile`: the priors-only model as a regional speed profile
//! (`valinor_sif::speed_profile`, version 2) instead of baked tiles.
//!
//! `write-separated --priors-only --running-speed` gives every edge in the agency's area its
//! road class's running-time factor by time bin, as 2016 predicted speeds per edge. Those
//! speeds are the default speed times a ratio that depends only on the class and the bin,
//! so the same model is a table of rows (8 classes and motorway ramps) by 72 bins. This writes
//! that table, reproducing `write-separated`'s choices:
//!
//! - Classes in `--default-classes` (`ServiceOther`) are kept at the tile's default.
//! - With `--motorway-r-norm` (`motorway-speeds`' `regional_r_norm.csv`), the motorway row is
//!   the motorway model's regional prior (`valinor_traffic::motorway::prior_mps`): the default
//!   speed times `1 − gain · (1 − R_norm)` by bin, which `write-separated --motorway-speeds`
//!   gives mainline motorway edges with no bus data. Mainline edges *with* bus data (those in
//!   `motorway_edges.parquet`) have speeds of their own; they are per-road data, not priors,
//!   and the profile gives them the regional prior too.
//! - Without it, `--factor-classes` (Motorway) take the class-level factor measured on the
//!   edges buses cover (default time over bus time, per bin, else over all bins), blended toward
//!   the default speed near bus free flow by the class's congestion ratio
//!   (`separated::free_flow_blend`), since buses can't show a car's motorway free flow.
//!   That blend scales with the default speed, so it too is a ratio per class and bin.
//! - With `--ramp-ratio-cap` (as `write-separated`'s), the motorway ramp row is the motorway
//!   prior as well. `write-separated` bounds a ramp's ratio by the slowest mainline it connects
//!   to (`ramp_caps`); where that mainline takes the regional prior, the bound is the prior
//!   itself (it is never above 1), so the row is exact for those ramps. Next to mainline with
//!   bus data, the bound follows that mainline's own speeds, which the profile doesn't have.
//!   Ramps with no mainline within `ramp_caps::MAX_HOPS` ramps keep their default in the baked
//!   tiles, and take the row here. Without the flag, ramps keep their default (as baked).
//! - Other classes take `1 / time_factor` from the fit, with bins the fit has no row for
//!   interpolated from neighbouring hours (`SeparatedFit::get_interpolated`), and no control
//!   delays (costing charges those, with `valinor_control_delays: "straight_through"`). Only the
//!   fit's time factors matter: its control and bus-stop terms (per km, per stop, or fixed
//!   seconds per stop) only shape how the time factors were fitted, and `--priors-only` uses no
//!   bus times on edges, so the per-stop correction and the running floor never apply.
//! - Untimed requests (constrained flow) take the mean weekday ratio from 07:00 to 19:00,
//!   and free flow the harmonic mean speed of weekday hours 22:00 to 05:00, as
//!   `write-separated` sets each edge's constrained and free flow speeds.
//! - Between hours, version 2 is time-preserving, as `--time-preserving-profiles` bakes
//!   speeds (see the profile's module documentation); compare it with tiles baked that way.
//! - The area is the bounding box of the feed's stops, widened by `--margin-deg`.
//!
//! With `--control-delays` (the control-delay fit's `control_delays_F_d*.csv`: slot, group, and
//! delay in seconds), the region carries that table, for costing to use in place of the
//! compiled-in one inside it.
//!
//! Not reproduced: per-edge rounding; the caps on a modelled speed (130 km/h,
//! `separated::MAX_KPH`, and 85 mph on the motorway model), which only an edge whose default
//! speed is above the cap times its row's time factor reaches; the writer's bounds on
//! time-preserving knots in km/h (140 km/h and 1 km/h), where the profile has only the bounds
//! relative to the hours' range; the writer's compression and its corrections for it; and the
//! writer's treatment of the week's ends (held flat, where the profile wraps).
//!
//! With `--compare-baked`, it then reads a tile set `write-separated` wrote and compares every
//! edge's baked speeds with the profile's, per row (the check that the two are one model).
//! With `--motorway-speeds`, mainline motorway edges with bus data, and ramps next to them, are
//! reported apart from the rest, the former also by time of day.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::num::NonZeroUsize;
use std::path::{Path, PathBuf};

use anyhow::{Context, anyhow, bail};
use arrow_array::cast::AsArray;
use arrow_array::types::{Float64Type, UInt8Type, UInt64Type};
use parquet::arrow::ProjectionMask;
use parquet::arrow::arrow_reader::ParquetRecordBatchReaderBuilder;
use serde::Deserialize;
use serde_json::{Value, json};
use valhalla_graphtile::graph_tile::handles::OwnedGraphTileHandle;
use valhalla_graphtile::graph_tile::predicted_speeds::BUCKETS_PER_WEEK;
use valhalla_graphtile::graph_tile::{DirectedEdge, GraphTile};
use valhalla_graphtile::tile_provider::DirectoryGraphTileProvider;
use valhalla_graphtile::{Access, GraphId, RoadClass};
use valinor_sif::SpeedProfile;
use valinor_sif::control_delay::DelaySlot;
use valinor_sif::speed_profile::{CONTROL_DELAY_GROUPS, CONTROL_DELAY_SLOTS, FORMAT, Row};
use valinor_traffic::motorway::{PRIOR_CONGESTION_GAIN, Params, car_free_flow_mps, prior_mps};
use valinor_traffic::separated::{Coefficients, MAX_KPH, SeparatedFit, free_flow_blend};
use valinor_traffic::time_bin::{DayType, TimeBin};

use crate::motorway_speeds::{read_motorway_edges, read_r_norm};
use crate::ramp_caps::{is_motorway_ramp, ramp_bounds};
use crate::write_speeds::{Bbox, service_area as write_service_area};

/// The profile version this writes: version 2, polygon regions only.
/// Version 4 has the same regions, and needs a run date (`published`) besides.
const PROFILE_VERSION: u32 = 2;

/// `speed-profile`'s arguments.
#[derive(clap::Args)]
pub(crate) struct Args {
    /// The regression table (`running_fit_rhd.csv`): per road class, day type, and hour.
    #[arg(long)]
    fit: PathBuf,
    /// `ratios`' output directory: `edge_ratios.parquet` (bus speeds on covered edges, for the
    /// factor classes' calibration) and `class_priors.csv` (their congestion ratios).
    #[arg(long)]
    ratios: PathBuf,
    /// The tile directory the factor classes are calibrated on (the base tiles).
    #[arg(long)]
    tiles: PathBuf,
    /// The agency's static GTFS feed, whose stops bound the region.
    #[arg(long)]
    gtfs: PathBuf,
    /// How far past the stops' bounding box the region goes, in degrees.
    #[arg(long, default_value_t = 0.02)]
    margin_deg: f64,
    /// The band outside the region over which ratios relax to 1, in meters.
    #[arg(long, default_value_t = 15_000.0)]
    taper_m: f64,
    /// Road classes that take the class-level factor (as `write-separated`'s); with
    /// `--motorway-r-norm`, Motorway takes the motorway prior instead.
    #[arg(long, value_delimiter = ',', default_value = "Motorway")]
    factor_classes: Vec<String>,
    /// Road classes kept at the tile's default speed (as `write-separated --priors-only`'s).
    #[arg(long, value_delimiter = ',', default_value = "ServiceOther")]
    default_classes: Vec<String>,
    /// `motorway-speeds`' `regional_r_norm.csv`: the motorway row is the motorway model's
    /// regional prior (as `write-separated --motorway-r-norm` gives mainline edges without bus
    /// data).
    #[arg(long)]
    motorway_r_norm: Option<PathBuf>,
    /// With `--motorway-r-norm`, the prior's gain on the regional slowdown (as given to
    /// `motorway-speeds` and `write-separated`).
    #[arg(long, default_value_t = PRIOR_CONGESTION_GAIN)]
    prior_congestion_gain: f64,
    /// With `--motorway-r-norm`, give motorway ramps the motorway prior (as
    /// `write-separated --ramp-ratio-cap` bounds them); off, they keep their default.
    #[arg(long, requires = "motorway_r_norm")]
    ramp_ratio_cap: bool,
    /// `motorway-speeds`' `motorway_edges.parquet`, for `--compare-baked` only: mainline
    /// motorway edges with bus data (and ramps next to them) are compared apart.
    #[arg(long)]
    motorway_speeds: Option<PathBuf>,
    /// The control-delay fit's table (`control_delays_F_d*.csv`: `slot`, `group`, `delay_s`),
    /// for the region to carry in place of costing's compiled-in table.
    #[arg(long)]
    control_delays: Option<PathBuf>,
    /// The region's name.
    #[arg(long, default_value = "kcm")]
    name: String,
    /// Where to write the profile (must not exist).
    #[arg(long)]
    out: PathBuf,
    /// A tile set `write-separated --priors-only --running-speed` wrote from `--tiles`,
    /// to compare with the profile (with no taper, so the comparison sees the same area).
    #[arg(long)]
    compare_baked: Option<PathBuf>,
}

/// A class name as `write-separated` spells it (`Motorway`), as a road class.
fn class_of_debug_name(name: &str) -> anyhow::Result<RoadClass> {
    [
        RoadClass::Motorway,
        RoadClass::Trunk,
        RoadClass::Primary,
        RoadClass::Secondary,
        RoadClass::Tertiary,
        RoadClass::Unclassified,
        RoadClass::Residential,
        RoadClass::ServiceOther,
    ]
    .into_iter()
    .find(|c| format!("{c:?}") == name)
    .ok_or_else(|| anyhow!("unknown road class {name}"))
}

#[derive(Deserialize)]
struct FitRow {
    road_class: String,
    day_type: String,
    hour: String,
    time_factor: f64,
    sig_minor_s: f64,
    sig_major_s: f64,
    stopsign_s: f64,
    bus_stop_s_per_km: f64,
}

/// The fit, read as `write-separated` reads it.
fn read_fit(path: &Path) -> anyhow::Result<SeparatedFit> {
    let mut fit = SeparatedFit::default();
    for row in csv::Reader::from_path(path)
        .with_context(|| format!("reading {}", path.display()))?
        .deserialize()
    {
        let row: FitRow = row?;
        let day = match row.day_type.as_str() {
            "all" => None,
            d => Some(DayType::parse(d).ok_or_else(|| anyhow!("unknown day type {d}"))?),
        };
        let hour = match row.hour.as_str() {
            "all" => None,
            h => Some(h.parse::<u8>()?),
        };
        fit.insert(
            &row.road_class,
            day,
            hour,
            Coefficients {
                time_factor: row.time_factor,
                signal_minor_s: row.sig_minor_s,
                signal_major_s: row.sig_major_s,
                stop_sign_s: row.stopsign_s,
                bus_stop_s_per_km: row.bus_stop_s_per_km,
            },
        );
    }
    Ok(fit)
}

#[derive(Deserialize)]
struct PriorRow {
    road_class: String,
    day_type: String,
    hour: u8,
    ratio: f64,
}

fn bin(day: &str, hour: u8) -> anyhow::Result<TimeBin> {
    let d = DayType::parse(day).ok_or_else(|| anyhow!("unknown day type {day}"))?;
    TimeBin::from_parts(d, hour).ok_or_else(|| anyhow!("hour {hour} out of range"))
}

/// Per class (as `write-separated` spells it), the congestion ratio by bin.
fn read_class_ratios(ratios: &Path) -> anyhow::Result<HashMap<String, [Option<f64>; 72]>> {
    let path = ratios.join("class_priors.csv");
    let mut out: HashMap<String, [Option<f64>; TimeBin::COUNT]> = HashMap::new();
    for row in csv::Reader::from_path(&path)
        .with_context(|| format!("reading {}", path.display()))?
        .deserialize()
    {
        let row: PriorRow = row?;
        out.entry(row.road_class).or_insert([None; TimeBin::COUNT])
            [bin(&row.day_type, row.hour)?.index()] = Some(row.ratio);
    }
    Ok(out)
}

/// Bus speeds per covered edge and bin, and whether the edge has a bus lane.
type BusSpeeds = HashMap<u64, ([Option<f64>; TimeBin::COUNT], bool)>;

fn read_bus_speeds(ratios: &Path) -> anyhow::Result<BusSpeeds> {
    let path = ratios.join("edge_ratios.parquet");
    let file = File::open(&path).with_context(|| format!("opening {}", path.display()))?;
    let builder = ParquetRecordBatchReaderBuilder::try_new(file)?;
    let mask = ProjectionMask::columns(
        builder.parquet_schema(),
        ["edge_id", "day_type", "hour", "bus_kph", "bus_lane"],
    );
    let mut out: BusSpeeds = HashMap::new();
    for batch in builder.with_projection(mask).build()? {
        let batch = batch?;
        let col = |name: &str| {
            batch
                .column_by_name(name)
                .cloned()
                .ok_or_else(|| anyhow!("no column {name}"))
        };
        let (edge, day, hour, speed, lane) = (
            col("edge_id")?,
            col("day_type")?,
            col("hour")?,
            col("bus_kph")?,
            col("bus_lane")?,
        );
        let edge = edge.as_primitive::<UInt64Type>();
        let day = day.as_string::<i32>();
        let hour = hour.as_primitive::<UInt8Type>();
        let speed = speed.as_primitive::<Float64Type>();
        let lane = lane.as_boolean();
        for i in 0..batch.num_rows() {
            let b = bin(day.value(i), hour.value(i))?;
            let v = speed.value(i);
            if !(v.is_finite() && v > 0.0) {
                continue;
            }
            let entry = out
                .entry(edge.value(i))
                .or_insert(([None; TimeBin::COUNT], false));
            entry.0[b.index()] = Some(v);
            entry.1 |= lane.value(i);
        }
    }
    Ok(out)
}

/// The region: west, south, east, north.
type Bounds = [f64; 4];

#[derive(Deserialize)]
struct StopRow {
    stop_lat: Option<f64>,
    stop_lon: Option<f64>,
}

/// The bounding box of a feed's stops, widened by `margin_deg` (as `write-speeds`' area).
fn service_area(gtfs: &Path, margin_deg: f64) -> anyhow::Result<Bounds> {
    let path = gtfs.join("stops.txt");
    let mut b: Option<Bounds> = None;
    for row in csv::Reader::from_path(&path)
        .with_context(|| format!("reading {}", path.display()))?
        .deserialize()
    {
        let row: StopRow = row?;
        let (Some(lat), Some(lon)) = (row.stop_lat, row.stop_lon) else {
            continue;
        };
        b = Some(b.map_or([lon, lat, lon, lat], |b| {
            [b[0].min(lon), b[1].min(lat), b[2].max(lon), b[3].max(lat)]
        }));
    }
    let b = b.ok_or_else(|| anyhow!("{} has no stops", path.display()))?;
    Ok([
        b[0] - margin_deg,
        b[1] - margin_deg,
        b[2] + margin_deg,
        b[3] + margin_deg,
    ])
}

fn contains(b: &Bounds, (lon, lat): (f64, f64)) -> bool {
    (b[0]..=b[2]).contains(&lon) && (b[1]..=b[3]).contains(&lat)
}

/// Calls `f(edge index, edge id, edge, start node)` for every edge `write-separated` gives
/// speeds: drivable roads that aren't shortcuts, with a speed, starting inside the area, and
/// with `ramps`, motorway ramps (`ramp_caps::is_motorway_ramp`) too.
fn for_each_edge(
    handle: &OwnedGraphTileHandle,
    id: GraphId,
    area: Option<&Bounds>,
    ramps: bool,
    mut f: impl FnMut(usize, u64, &DirectedEdge, (f64, f64)) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    let sw = handle.header().sw_corner();
    for node in handle.nodes() {
        let c = node.coordinate_f64(sw);
        if area.is_some_and(|a| !contains(a, (c.x, c.y))) {
            continue;
        }
        let first = node.edge_index() as usize;
        for i in first..first + usize::from(node.edge_count()) {
            let Some(edge) = handle.directed_edges().get(i) else {
                bail!("node edge index {i} out of range");
            };
            let road = !edge.is_shortcut()
                && edge.is_road()
                && edge.forward_access().contains(Access::Auto)
                && edge.speed() > 0;
            if !(road || (ramps && is_motorway_ramp(edge))) {
                continue;
            }
            f(
                i,
                id.with_feature_index(i as u64)?.value(),
                edge,
                (c.x, c.y),
            )?;
        }
    }
    Ok(())
}

fn read_tile(tiles: &Path, id: GraphId) -> anyhow::Result<OwnedGraphTileHandle> {
    let path = tiles.join(id.file_path("gph")?);
    let bytes = std::fs::read(&path).with_context(|| format!("reading {}", path.display()))?;
    OwnedGraphTileHandle::try_from(bytes).map_err(|e| anyhow!("decoding {}: {e}", path.display()))
}

/// Per factor class and bin, default and bus seconds over covered edges without bus lanes
/// (`write-separated`'s calibration).
fn calibrate(
    tiles: &Path,
    area: &Bounds,
    bus: &BusSpeeds,
    factor_classes: &[RoadClass],
) -> anyhow::Result<HashMap<u8, [(f64, f64); TimeBin::COUNT]>> {
    let provider = DirectoryGraphTileProvider::new(tiles.to_owned(), NonZeroUsize::MIN);
    let mut out: HashMap<u8, [(f64, f64); TimeBin::COUNT]> = HashMap::new();
    for id in provider.tile_ids()? {
        let handle = read_tile(tiles, id)?;
        for_each_edge(&handle, id, Some(area), false, |_, edge_id, edge, _| {
            let class = edge.classification();
            if !factor_classes.contains(&class) {
                return Ok(());
            }
            let Some((speeds, false)) = bus.get(&edge_id) else {
                return Ok(());
            };
            let length = f64::from(edge.length());
            let base_s = length * 3.6 / f64::from(edge.speed());
            let f = out
                .entry(class.discriminant())
                .or_insert([(0.0, 0.0); TimeBin::COUNT]);
            for (b, v) in speeds.iter().enumerate() {
                if let Some(v) = v {
                    f[b].0 += base_s;
                    f[b].1 += length * 3.6 / v;
                }
            }
            Ok(())
        })?;
    }
    Ok(out)
}

/// Default time over bus time for a bin, or over all bins (`Calibration::factor`).
fn calibrated_factor(f: &[(f64, f64); TimeBin::COUNT], bin: usize) -> Option<f64> {
    let (base, bus) = f[bin];
    if bus > 0.0 {
        return Some(base / bus);
    }
    let (base, bus) = f.iter().fold((0.0, 0.0), |(a, b), (x, y)| (a + x, b + y));
    (bus > 0.0).then(|| base / bus)
}

/// A class's speed ratio per bin, as `write-separated --priors-only --running-speed` models it.
fn class_ratios(
    class: RoadClass,
    fit: &SeparatedFit,
    factor: Option<&[(f64, f64); TimeBin::COUNT]>,
    congestion: Option<&[Option<f64>; TimeBin::COUNT]>,
    is_factor_class: bool,
) -> [f64; TimeBin::COUNT] {
    let name = format!("{class:?}");
    core::array::from_fn(|b| {
        let Some(bin) = TimeBin::from_index(b) else {
            return 1.0;
        };
        if is_factor_class {
            let r = congestion.and_then(|c| c[b]).unwrap_or(1.0);
            factor
                .and_then(|f| calibrated_factor(f, b))
                .map_or(1.0, |f| free_flow_blend(f, r, r, 1.0))
        } else {
            fit.get_interpolated(&name, bin)
                .map_or(1.0, |c| 1.0 / c.time_factor)
        }
    })
}

/// The mean weekday ratio from 07:00 to 19:00 (`predicted::daytime_ratio`) and the harmonic
/// mean over weekday hours 22:00 to 05:00, both as time factors.
fn untimed_and_free_flow(ratios: &[f64; TimeBin::COUNT]) -> (f64, f64) {
    let weekday =
        |h: u8| TimeBin::from_parts(DayType::Weekday, h).map_or(1.0, |b| ratios[b.index()]);
    let day: f64 = (7..19u8).map(weekday).sum::<f64>() / 12.0;
    let night: f64 = (0..5u8)
        .chain(22..24)
        .map(|h| 1.0 / weekday(h))
        .sum::<f64>()
        / 7.0;
    (1.0 / day, night)
}

/// The motorway model's regional prior as a speed ratio per bin
/// (`motorway::prior_mps` over the car free flow, which is the default speed): the same for
/// every edge, short of the model's 85 mph cap, which only a default speed above it reaches.
fn motorway_prior_ratios(
    r_norm: &[f64; TimeBin::COUNT],
    gain: f64,
) -> anyhow::Result<[f64; TimeBin::COUNT]> {
    let params = Params {
        prior_congestion_gain: gain,
        ..Params::default()
    };
    // Any default speed below the cap gives the same ratio; 100 km/h is one.
    let base_kph = 100.0;
    let mut out = [1.0; TimeBin::COUNT];
    for (o, r) in out.iter_mut().zip(r_norm) {
        let ratio = prior_mps(base_kph, *r, &params) / car_free_flow_mps(base_kph);
        if !(ratio.is_finite() && ratio > 0.0) {
            bail!(
                "the motorway prior for R_norm {r} with gain {gain} is {ratio} of the default \
                 speed, which a profile can't hold"
            );
        }
        *o = ratio;
    }
    Ok(out)
}

#[derive(Deserialize)]
struct DelayRow {
    slot: String,
    group: String,
    delay_s: f64,
}

/// The control-delay fit's table as a profile's `control_delays`: every slot and group once,
/// and nothing else.
fn read_control_delays(path: &Path) -> anyhow::Result<Value> {
    let mut by_slot: BTreeMap<String, serde_json::Map<String, Value>> = BTreeMap::new();
    for row in csv::Reader::from_path(path)
        .with_context(|| format!("reading {}", path.display()))?
        .deserialize()
    {
        let row: DelayRow = row?;
        if !CONTROL_DELAY_SLOTS.contains(&row.slot.as_str()) {
            bail!("{}: unknown slot {:?}", path.display(), row.slot);
        }
        if !CONTROL_DELAY_GROUPS.contains(&row.group.as_str()) {
            bail!("{}: unknown group {:?}", path.display(), row.group);
        }
        let slot = by_slot.entry(row.slot.clone()).or_default();
        if slot.insert(row.group.clone(), json!(row.delay_s)).is_some() {
            bail!(
                "{}: {} {} is there twice",
                path.display(),
                row.slot,
                row.group
            );
        }
    }
    let mut out = serde_json::Map::new();
    for slot in CONTROL_DELAY_SLOTS {
        let groups = by_slot
            .remove(slot)
            .ok_or_else(|| anyhow!("{}: no rows for slot {slot}", path.display()))?;
        if let Some(g) = CONTROL_DELAY_GROUPS
            .iter()
            .find(|g| !groups.contains_key(**g))
        {
            bail!("{}: no row for {slot} {g}", path.display());
        }
        out.insert(slot.to_owned(), Value::Object(groups));
    }
    Ok(Value::Object(out))
}

/// A row's time factors as a version 2 profile has them.
fn row_json(ratios: &[f64; TimeBin::COUNT]) -> Value {
    let day = |d: DayType| -> Vec<f64> {
        (0..24u8)
            .map(|h| TimeBin::from_parts(d, h).map_or(1.0, |b| round6(1.0 / ratios[b.index()])))
            .collect()
    };
    let (untimed, free_flow) = untimed_and_free_flow(ratios);
    json!({
        "kind": "hourly",
        "weekday": day(DayType::Weekday),
        "saturday": day(DayType::Saturday),
        "sunday": day(DayType::Sunday),
        "untimed": round6(untimed),
        "free_flow": round6(free_flow),
    })
}

#[expect(clippy::too_many_lines, reason = "the rows, then the file, in order")]
pub(crate) fn run(args: &Args) -> anyhow::Result<()> {
    if args.out.exists() {
        bail!("{} already exists; pick a new path", args.out.display());
    }
    let fit = read_fit(&args.fit)?;
    let congestion = read_class_ratios(&args.ratios)?;
    let bus = read_bus_speeds(&args.ratios)?;
    let area = service_area(&args.gtfs, args.margin_deg)?;
    let factor_classes = args
        .factor_classes
        .iter()
        .map(|c| class_of_debug_name(c))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let default_classes = args
        .default_classes
        .iter()
        .map(|c| class_of_debug_name(c))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let motorway_prior = args
        .motorway_r_norm
        .as_deref()
        .map(|p| motorway_prior_ratios(&read_r_norm(p)?, args.prior_congestion_gain))
        .transpose()?;
    let control_delays = args
        .control_delays
        .as_deref()
        .map(read_control_delays)
        .transpose()?;
    let calibration = calibrate(&args.tiles, &area, &bus, &factor_classes)?;
    tracing::info!("{} covered edges; area {area:?}", bus.len());

    let mut classes = serde_json::Map::new();
    let mut keep_default = Vec::new();
    for row in Row::ALL {
        let ratios = match row {
            Row::Class(class) if default_classes.contains(&class) => None,
            Row::Class(RoadClass::Motorway) if motorway_prior.is_some() => motorway_prior,
            Row::Class(class) => Some(class_ratios(
                class,
                &fit,
                calibration.get(&class.discriminant()),
                congestion.get(&format!("{class:?}")),
                factor_classes.contains(&class),
            )),
            // The prior is at most 1, so it is its own ramp bound (see the module docs).
            Row::MotorwayRamp if args.ramp_ratio_cap => motorway_prior,
            Row::MotorwayRamp => None,
        };
        match ratios {
            Some(r) => {
                classes.insert(row.name().to_owned(), row_json(&r));
            }
            None => keep_default.push(row.name()),
        }
    }
    let [west, south, east, north] = area;
    let mut region = json!({
        "name": args.name,
        "area": {"type": "Polygon", "coordinates": [[[west, south], [east, south], [east, north], [west, north], [west, south]]]},
        "taper_m": args.taper_m,
        "classes": classes,
        "keep_default": keep_default,
    });
    if let Some(d) = control_delays {
        region["control_delays"] = d;
    }
    let path = |p: Option<&Path>| p.map(|p| p.display().to_string());
    let profile = json!({
        "format": FORMAT,
        "version": PROFILE_VERSION,
        "description": "King County Metro priors-only model: running time by road class and \
            time of week, with controls charged by valinor_control_delays straight_through",
        "source": {
            "converter": "valinor-traffic speed-profile",
            "fit": args.fit.display().to_string(),
            "ratios": args.ratios.display().to_string(),
            "tiles": args.tiles.display().to_string(),
            "gtfs": args.gtfs.display().to_string(),
            "margin_deg": args.margin_deg,
            "factor_classes": args.factor_classes,
            "motorway_r_norm": path(args.motorway_r_norm.as_deref()),
            "prior_congestion_gain": args.motorway_r_norm.as_ref().map(|_| args.prior_congestion_gain),
            "ramp_ratio_cap": args.ramp_ratio_cap,
            "control_delays": path(args.control_delays.as_deref()),
        },
        "regions": [region],
    });
    let text = serde_json::to_string_pretty(&profile)?;
    // The profile must read back.
    SpeedProfile::from_json(&text).context("the written profile doesn't parse")?;
    std::fs::write(&args.out, &text).with_context(|| format!("writing {}", args.out.display()))?;
    tracing::info!("wrote {} ({} bytes)", args.out.display(), text.len());

    if let Some(baked) = &args.compare_baked {
        // Compare with the taper off: the baked tiles end at the area's edge.
        let mut hard = profile;
        hard["regions"][0]["taper_m"] = json!(0);
        let hard = SpeedProfile::from_json(&hard.to_string())?;
        let covered: HashSet<u64> = match &args.motorway_speeds {
            Some(p) => read_motorway_edges(p)?.into_keys().collect(),
            None => HashSet::new(),
        };
        compare(
            &hard,
            baked,
            &write_service_area(&args.gtfs, args.margin_deg)?,
            &covered,
        )?;
    }
    Ok(())
}

/// Six decimal places, so the file reads well and round trips to the same `f32`s.
fn round6(x: f64) -> f64 {
    (x * 1e6).round() / 1e6
}

/// Relative differences between baked and profile speeds, summarised.
#[derive(Default)]
struct Stats {
    n: u64,
    sum: f64,
    signed: f64,
    max: f64,
    over_1pct: u64,
}

impl Stats {
    fn add(&mut self, rel: f64) {
        self.n += 1;
        self.sum += rel.abs();
        self.signed += rel;
        self.max = self.max.max(rel.abs());
        if rel.abs() > 0.01 {
            self.over_1pct += 1;
        }
    }

    #[expect(clippy::cast_precision_loss, reason = "counts")]
    fn line(&self, name: &str) -> String {
        let n = self.n.max(1) as f64;
        format!(
            "  {name:<44} {:>11}  {:>+9.4}%  {:>9.4}%  {:>8.3}%  {:>9.4}%",
            self.n,
            self.signed / n * 100.0,
            self.sum / n * 100.0,
            self.max * 100.0,
            self.over_1pct as f64 / n * 100.0
        )
    }
}

/// Edge kinds the comparison reports apart from their row, which the profile can't match.
const BUS_COVERED: &str = "motorway mainline with bus data";
const RAMP_NEXT_TO_BUS: &str = "motorway_ramp bounded by mainline with bus data";

/// The motorway ramps whose `write-separated --ramp-ratio-cap` bound comes, at least in some
/// bin, from mainline with bus data (`covered`): `ramp_caps::ramp_bounds` with every such
/// mainline edge marked below any ratio, and every other at 1.
fn ramps_bounded_by(
    baked: &Path,
    area: &Bbox,
    covered: &HashSet<u64>,
) -> anyhow::Result<HashSet<u64>> {
    let cache = NonZeroUsize::new(64).unwrap_or(NonZeroUsize::MIN);
    let provider = DirectoryGraphTileProvider::new(baked.to_owned(), cache);
    let (bounds, _) = ramp_bounds(&provider, area, |edge_id, _| {
        [if covered.contains(&edge_id) {
            -1.0
        } else {
            1.0
        }; TimeBin::COUNT]
    })?;
    Ok(bounds
        .into_iter()
        .filter(|(_, b)| b.iter().any(|r| *r < 0.0))
        .map(|(e, _)| e)
        .collect())
}

/// Each hour's mean pace (hours per km) over its twelve buckets, from speeds by bucket.
fn hour_paces(speeds: &[f64; BUCKETS_PER_WEEK]) -> [f64; 168] {
    core::array::from_fn(|h| {
        speeds[h * 12..(h + 1) * 12]
            .iter()
            .map(|v| 1.0 / v.max(0.5))
            .sum::<f64>()
            / 12.0
    })
}

/// Compares every edge's baked speeds with the profile's: predicted speeds at each bucket's
/// centre (decoded, before rounding), and constrained and free flow speeds (integers).
///
/// Also compares each hour's mean time (the mean pace over its buckets), which is what
/// time-preserving profiles keep: bucket by bucket, the baked tiles' compression (and its
/// corrections) moves speeds more than it moves an hour's time.
///
/// Mainline motorway edges with bus data (`covered`), and motorway ramps whose bound comes from
/// them, are reported apart (the former by time of day too): their baked speeds are per-road
/// data the profile doesn't hold.
#[expect(clippy::too_many_lines, reason = "one pass, then the report")]
fn compare(
    hard: &SpeedProfile,
    baked: &Path,
    area: &Bbox,
    covered: &HashSet<u64>,
) -> anyhow::Result<()> {
    let provider = DirectoryGraphTileProvider::new(baked.to_owned(), NonZeroUsize::MIN);
    let near_bus = ramps_bounded_by(baked, area, covered)?;
    let mut hourly: BTreeMap<&'static str, Stats> = BTreeMap::new();
    let mut predicted: BTreeMap<&'static str, Stats> = BTreeMap::new();
    let mut by_slot: [Stats; DelaySlot::COUNT - 1] = Default::default();
    let mut flows: BTreeMap<&'static str, (u64, u64, u64)> = BTreeMap::new();
    let mut mismatched: BTreeMap<&'static str, (u64, u64)> = BTreeMap::new();
    let (mut baked_edges, mut over_cap) = (0u64, 0u64);
    for id in provider.tile_ids()? {
        let handle = read_tile(baked, id)?;
        for_each_edge(&handle, id, None, true, |i, edge_id, edge, (lon, lat)| {
            let Some(row) = Row::of_edge(edge) else {
                return Ok(());
            };
            let name = if covered.contains(&edge_id) {
                BUS_COVERED
            } else if row == Row::MotorwayRamp && near_bus.contains(&edge_id) {
                RAMP_NEXT_TO_BUS
            } else {
                row.name()
            };
            let has = edge.has_predicted_speed();
            // write-separated wrote speeds on an edge if it starts in the area and its row
            // isn't kept at its default: where the hard-edged profile gives it a weight.
            let in_profile = hard.weight(row, lon, lat) > 0.0;
            let m = mismatched.entry(name).or_default();
            match (has, in_profile) {
                (true, false) => m.0 += 1,
                (false, true) => m.1 += 1,
                _ => {}
            }
            if !(has && in_profile) {
                return Ok(());
            }
            baked_edges += 1;
            let base = f64::from(edge.speed());
            let stats = predicted.entry(name).or_default();
            let (mut baked_kph, mut profile_kph) =
                ([0.0; BUCKETS_PER_WEEK], [0.0; BUCKETS_PER_WEEK]);
            for k in 0..BUCKETS_PER_WEEK {
                #[expect(clippy::cast_possible_truncation, reason = "below a week")]
                let centre = (k as u32) * 300 + 150;
                let Some(b) = handle.get_predicted_speed(i, centre) else {
                    bail!("edge {i} of {id} has no decodable profile");
                };
                let p = base * f64::from(hard.ratio(row, lon, lat, Some(centre)));
                if p > MAX_KPH && row != Row::Class(RoadClass::Motorway) {
                    over_cap += 1;
                }
                (baked_kph[k], profile_kph[k]) = (f64::from(b), p);
                let rel = f64::from(b) / p - 1.0;
                stats.add(rel);
                if name == BUS_COVERED {
                    let slot = DelaySlot::of_seconds_of_week(Some(centre)) as usize;
                    by_slot[slot].add(rel);
                }
            }
            let time = hourly.entry(name).or_default();
            for (b, p) in hour_paces(&baked_kph).iter().zip(hour_paces(&profile_kph)) {
                time.add(p / b - 1.0);
            }
            let round = |r: f32| (base * f64::from(r)).round().clamp(1.0, 255.0);
            let f = flows.entry(name).or_default();
            f.0 += 1;
            if (f64::from(edge.constrained_flow_speed()) - round(hard.ratio(row, lon, lat, None)))
                .abs()
                > 0.5
            {
                f.1 += 1;
            }
            if (f64::from(edge.free_flow_speed()) - round(hard.free_flow_ratio(row, lon, lat)))
                .abs()
                > 0.5
            {
                f.2 += 1;
            }
            Ok(())
        })?;
    }
    println!("baked edges with predicted speeds, in the profile: {baked_edges}");
    println!("edges baked but not in the profile, and in the profile but not baked:");
    for (name, (b, p)) in &mismatched {
        if *b > 0 || *p > 0 {
            println!("  {name:<44} {b:>8} {p:>8}");
        }
    }
    println!("predicted speeds at bucket centres, baked / profile - 1:");
    println!(
        "  {:<44} {:>11}  {:>10}  {:>10}  {:>9}  {:>10}",
        "row", "edge-bkts", "mean", "mean |rel|", "max |rel|", "share > 1%"
    );
    for (name, s) in &predicted {
        println!("{}", s.line(name));
    }
    println!("each hour's mean time, profile / baked - 1 (positive: baked is faster):");
    for (name, s) in &hourly {
        println!("{}", s.line(name));
    }
    if !covered.is_empty() {
        println!("{BUS_COVERED}, speeds by local time of day (every day):");
        for (slot, s) in CONTROL_DELAY_SLOTS.iter().zip(&by_slot) {
            println!("{}", s.line(slot));
        }
    }
    println!(
        "edge-buckets of non-motorway rows where the profile is above {MAX_KPH} km/h \
         (write-separated's cap): {over_cap}"
    );
    println!("constrained and free flow speeds (kph, integers) that differ by more than rounding:");
    for (name, (n, c, f)) in &flows {
        println!("  {name:<44} {n:>8} edges: constrained {c}, free flow {f}");
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use valinor_sif::control_delay::CONTROL_DELAYS;
    use valinor_traffic::predicted::{hours_of_week, time_preserving_bucket_speeds};

    use super::*;

    #[test]
    fn the_motorway_prior_is_a_ratio_of_the_default_speed() {
        let mut r_norm = [1.0; TimeBin::COUNT];
        r_norm[10] = 0.8;
        r_norm[11] = 0.5;
        let ratios = motorway_prior_ratios(&r_norm, 1.5).expect("ratios");
        assert!((ratios[0] - 1.0).abs() < 1e-12);
        assert!((ratios[10] - 0.7).abs() < 1e-12);
        assert!((ratios[11] - 0.25).abs() < 1e-12);
        // The same as the model gives any edge below its cap, with the same gain.
        let params = Params {
            prior_congestion_gain: 1.5,
            ..Params::default()
        };
        for kph in [50.0, 88.0, 113.0] {
            let v = prior_mps(kph, 0.8, &params) * 3.6;
            assert!((v / kph - ratios[10]).abs() < 1e-12);
        }
        // A prior that stops traffic can't be a time factor.
        r_norm[12] = 0.0;
        assert!(motorway_prior_ratios(&r_norm, 1.5).is_err());
    }

    /// A control-delay table as the fit writes it, from a table's cells.
    fn delays_csv(dir: &Path, rows: &[(String, String, f64)]) -> PathBuf {
        let path = dir.join("delays.csv");
        let mut w = csv::Writer::from_path(&path).expect("writer");
        w.write_record(["slot", "group", "delay_s", "se_s", "count"])
            .expect("header");
        for (s, g, d) in rows {
            w.write_record([s.as_str(), g.as_str(), &d.to_string(), "0.1", "100"])
                .expect("row");
        }
        w.flush().expect("flush");
        path
    }

    /// The compiled-in table as the fit's rows.
    fn compiled_rows() -> Vec<(String, String, f64)> {
        let mut out = Vec::new();
        for (slot, s) in CONTROL_DELAY_SLOTS.iter().zip(&CONTROL_DELAYS.slots) {
            let v = [
                s.signal[0][0],
                s.signal[0][1],
                s.signal[0][2],
                s.signal[1][0],
                s.signal[1][1],
                s.signal[1][2],
                s.signal[2][0],
                s.signal[2][1],
                s.signal[2][2],
                s.stop_sign[0][0],
                s.stop_sign[0][1],
                s.stop_sign[1][0],
                s.stop_sign[1][1],
            ];
            for (g, x) in CONTROL_DELAY_GROUPS.iter().zip(v) {
                let x: f64 = x.to_string().parse().expect("a number");
                out.push(((*slot).to_owned(), (*g).to_owned(), x));
            }
        }
        out
    }

    /// A one-region version 2 profile over a unit square keeping every row, with `delays`.
    fn with_delays(delays: &Value) -> SpeedProfile {
        let v = json!({
            "format": FORMAT,
            "version": PROFILE_VERSION,
            "regions": [{
                "name": "test",
                "area": {"type": "Polygon", "coordinates": [[[0, 0], [1, 0], [1, 1], [0, 1], [0, 0]]]},
                "taper_m": 0,
                "classes": {},
                "keep_default": Row::ALL.iter().map(|r| r.name()).collect::<Vec<_>>(),
                "control_delays": delays,
            }],
        });
        SpeedProfile::from_json(&v.to_string()).expect("valid")
    }

    #[test]
    fn a_fitted_control_delay_table_goes_into_the_file_as_it_is() {
        let dir = tempfile::tempdir().expect("tempdir");
        let rows = compiled_rows();
        // The compiled table, written as the fit writes it, reads back to the bit.
        let delays = read_control_delays(&delays_csv(dir.path(), &rows)).expect("table");
        let p = with_delays(&delays);
        assert_eq!(
            p.control_delays(0.5, 0.5).map(|(t, _)| t),
            Some(&CONTROL_DELAYS)
        );
        // Other values are the file's.
        let mut other = rows.clone();
        other[0].2 = 9.25;
        let p = with_delays(&read_control_delays(&delays_csv(dir.path(), &other)).expect("table"));
        let table = p.control_delays(0.5, 0.5).expect("inside").0;
        assert!((table.slots[0].signal[0][0] - 9.25).abs() < f32::EPSILON);
        // Missing, repeated, and unknown rows are errors.
        assert!(read_control_delays(&delays_csv(dir.path(), &rows[1..])).is_err());
        let mut twice = rows.clone();
        twice.push(rows[3].clone());
        assert!(read_control_delays(&delays_csv(dir.path(), &twice)).is_err());
        let mut unknown = rows.clone();
        unknown.push(("night".to_owned(), "signal_minor_uturn".to_owned(), 30.0));
        assert!(read_control_delays(&delays_csv(dir.path(), &unknown)).is_err());
        let mut slot = rows;
        slot[0].0 = "dawn".to_owned();
        assert!(read_control_delays(&delays_csv(dir.path(), &slot)).is_err());
    }

    #[test]
    fn the_profile_keeps_time_as_write_separated_bakes_it() {
        // A weekday with morning and evening peaks, slower Saturdays: the profile's speed at
        // each bucket centre is the writer's time-preserving bucket, away from the week's ends
        // (which the writer holds flat and the profile wraps).
        let ratios: [f64; TimeBin::COUNT] = core::array::from_fn(|b| {
            let bin = TimeBin::from_index(b).expect("bin");
            let h = f64::from(bin.hour());
            let peak =
                (-(h - 8.0).powi(2) / 2.0).exp() * 0.35 + (-(h - 17.0).powi(2) / 3.0).exp() * 0.45;
            match bin.day_type() {
                DayType::Weekday => 1.0 - peak,
                DayType::Saturday => 1.0 - 0.4 * peak,
                DayType::Sunday => 1.0 - 0.2 * peak,
            }
        });
        let row = row_json(&ratios);
        let v = json!({
            "format": FORMAT,
            "version": PROFILE_VERSION,
            "regions": [{
                "name": "test",
                "area": {"type": "Polygon", "coordinates": [[[0, 0], [1, 0], [1, 1], [0, 1], [0, 0]]]},
                "taper_m": 0,
                "classes": {"primary": row},
                "keep_default": Row::ALL.iter().map(|r| r.name()).filter(|n| *n != "primary").collect::<Vec<_>>(),
            }],
        });
        let p = SpeedProfile::from_json(&v.to_string()).expect("valid");
        let base = 60.0;
        let hours = hours_of_week(&ratios.map(|r| base * r));
        let buckets = time_preserving_bucket_speeds(&hours);
        let mut worst: f64 = 0.0;
        // From Sunday 03:00 to Saturday 21:00: the ends' knots differ, and their pull fades.
        for (k, b) in buckets
            .iter()
            .enumerate()
            .take(BUCKETS_PER_WEEK - 36)
            .skip(36)
        {
            let centre = u32::try_from(k * 300 + 150).expect("seconds");
            let profile = base * f64::from(p.ratio(RoadClass::Primary, 0.5, 0.5, Some(centre)));
            worst = worst.max((f64::from(*b) / profile - 1.0).abs());
        }
        assert!(worst < 1e-4, "worst {worst}");
    }
}
