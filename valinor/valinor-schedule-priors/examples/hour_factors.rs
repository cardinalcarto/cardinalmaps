//! Prints the time factor a priors file gives at points, by hour of week, as costing reads it:
//! an evaluation aid for the end-to-end check, not part of the job.
//!
//! Reads `lon,lat,class_code` lines (class codes in `RoadClass::ALL` order) from standard input
//! and writes one line per point: 168 factors, Sunday 00:00 first, each the mean over the hour of
//! the time factor at a quarter past and a quarter to (as `valinor_trace_priors::score::predict`
//! takes it, but at the point rather than at a cell's centre).
//!
//! ```sh
//! cargo run --release -p valinor-schedule-priors --example hour_factors -- PRIORS.json < points
//! ```

use std::io::{BufRead, BufWriter, Write};

use anyhow::{Context, Result, bail};
use valhalla_graphtile::RoadClass as TileClass;
use valinor_sif::speed_profile::{Row, SpeedProfile};
use valinor_trace_report::RoadClass;

fn main() -> Result<()> {
    let Some(path) = std::env::args().nth(1) else {
        bail!("usage: hour_factors PRIORS.json < lon,lat,class_code lines");
    };
    let json = std::fs::read_to_string(&path).with_context(|| format!("reading {path}"))?;
    let profile = SpeedProfile::from_json(&json).context("loading the priors file")?;
    let mut out = BufWriter::new(std::io::stdout().lock());
    for line in std::io::stdin().lock().lines() {
        let line = line?;
        let mut parts = line.split(',');
        let (Some(lon), Some(lat), Some(code)) = (parts.next(), parts.next(), parts.next()) else {
            bail!("bad line {line:?}");
        };
        let lon: f64 = lon.trim().parse()?;
        let lat: f64 = lat.trim().parse()?;
        let code: usize = code.trim().parse()?;
        let class = *RoadClass::ALL.get(code).context("class code")?;
        let row = Row::from(TileClass::from(class));
        let at = |s: u32| 1.0 / f64::from(profile.ratio(row, lon, lat, Some(s)));
        let factors: Vec<String> = (0..168u32)
            .map(|h| {
                format!(
                    "{:.5}",
                    f64::midpoint(at(h * 3600 + 900), at(h * 3600 + 2700))
                )
            })
            .collect();
        writeln!(out, "{}", factors.join(","))?;
    }
    Ok(())
}
