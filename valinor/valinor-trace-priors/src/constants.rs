//! The job's provisional constants, in one place.
//!
//! The design leaves most of these open ("Not yet decided"); each is a first guess, with its
//! reason. `k` for tiles and districts is not here: it is estimated from the data on every run
//! (see [`crate::shrink`]); only its candidates and its fallback are.

/// How many weeks of rows the job reads, the run's own week included. Provisional.
///
/// A year: every season, school term, and holiday is in the data once, so a priors file never
/// forgets what a time of year looks like, while [`HALF_LIFE_WEEKS`] keeps the recent weeks in
/// charge. Older rows can be dropped from storage by prefix.
pub const RETENTION_WEEKS: u32 = 52;

/// How many weeks it takes a week's rows to count half as much. Provisional.
///
/// A quarter of a year: roads change (works, new roads, a school opening) on a scale of
/// months, so the last three months lead, and the effective window (the sum of the weights,
/// `12 / ln 2`, about 17 weeks) still holds a few months of driving for sparse cells.
/// A row a year old counts 5%.
pub const HALF_LIFE_WEEKS: f64 = 12.0;

/// Kilometres at an hour of the week before a curve region's own curve counts as much as its
/// parent's (the bus-based seed's, else the global curve) at that hour. Provisional.
///
/// The trial found one curve carries between cities (Seattle's fitted Minneapolis), so the
/// parent is a good curve and a region needs a lot of driving to earn its own: 50 km at each
/// of 168 hours is about 8400 km a week.
pub const K_CURVE_HOUR_KM: f64 = 50.0;

/// Kilometres before a curve region's class values count as much as the global ones.
/// Provisional.
///
/// Regions are 4° squares and differ a great deal (a city, a desert), so the global value is a
/// weak parent: 100 km of a class (a few dozen sessions) and the region's own data leads.
pub const K_REGION_KM: f64 = 100.0;

/// Kilometres before a curve region's class values count as much as the bus-based seed's.
/// Provisional.
///
/// The seed is a real measurement of the region's traffic, but from buses, which stop, use bus
/// lanes, and pull away slowly, so it is a weaker source than users' driving: 300 km of users'
/// driving of a class in the region outweighs it.
pub const K_SEED_KM: f64 = 300.0;

/// How much of a class group's deviation from its parent carries to a class of the group that
/// has little data of its own. Provisional.
///
/// The parent of a class's values is its area's parent's values for the class, moved by this
/// share of how the area's other classes of the same group differ from theirs (in log level and
/// in depths). In the trial (`classes.py`), a district's deviation in one arterial class rose
/// by 0.3 to 0.6 of the other two's mean deviation, in level and in depths; motorways and
/// arterials didn't move together (about 0), so nothing carries between groups.
/// The trial's arterials were primary, secondary, and tertiary roads; trunk roads, most of which
/// have stops, signals, and crossings like them, are taken to carry the same.
pub const GROUP_CARRY: f64 = 0.5;

/// The candidate `k` for tiles, in kilometres, around the trial's 30 km.
///
/// Steps of about three: the trial found a factor of three either way costs little, so a finer
/// grid would chase noise.
pub const K_TILE_CANDIDATES_KM: [f64; 5] = [3.0, 10.0, 30.0, 100.0, 300.0];
/// The tiles' `k` when the data can't estimate it (the trial's).
pub const K_TILE_FALLBACK_KM: f64 = 30.0;
/// The candidate `k` for districts, in kilometres, around the trial's 10 km.
pub const K_DISTRICT_CANDIDATES_KM: [f64; 5] = [1.0, 3.0, 10.0, 30.0, 100.0];
/// The districts' `k` when the data can't estimate it (the trial's).
pub const K_DISTRICT_FALLBACK_KM: f64 = 10.0;

/// Kilometres of a class group in a curve region, with no seed there, before the file covers
/// the group in the region. Provisional.
///
/// Where the file covers a region and group, costing takes the grid's values for every road of
/// the group in the 4° square, and no polygon region or default speed applies. A few kilometres
/// of driving would put the global values over a whole region that might be nothing like where
/// the global values were learned, so a region needs half of [`K_REGION_KM`] of its own first.
pub const MIN_REGION_GROUP_KM: f64 = 50.0;

/// How much a cell's values must differ from its parent's to be written, as the largest
/// relative difference of their travel time over the hours of the week. Provisional.
///
/// A cell without values takes its parent's (a district its tile's, a tile its curve
/// region's), so leaving out a cell within 2% changes no travel time by more than 2%: well
/// under the trial's best errors (about 5%), and under a whole km/h at most speeds.
pub const MIN_DIFFERENCE: f64 = 0.02;

/// Approaches before a tile's control-delay multiplier counts as much as its curve region's,
/// and a region's as much as 1 (the standard table). Provisional.
///
/// One approach's queue is very noisy (a signal's wait runs from nothing to a whole red phase),
/// so twenty approaches, a few sessions' worth, before a tile leads.
pub const K_CONTROL_APPROACHES: f64 = 20.0;

/// Kilometres of held-out driving below which the check before publishing doesn't run.
/// Provisional: under 20 km, an error score is mostly the noise of a few sessions.
pub const MIN_CHECK_KM: f64 = 20.0;

/// Decimals values are written with: `serde_json` reads short decimals back exactly
/// (see `valinor_sif::speed_profile::SpeedProfile::to_json`), and a millionth of a time factor
/// is far below anything a speed can show.
pub const DECIMALS: i32 = 6;

/// A value rounded to [`DECIMALS`] (and never `-0`, which would write as `-0.0`).
#[inline]
#[must_use]
pub fn round(value: f64) -> f64 {
    let scale = 10f64.powi(DECIMALS);
    (value * scale).round() / scale + 0.0
}

/// A value rounded down to [`DECIMALS`].
#[inline]
#[must_use]
pub fn round_down(value: f64) -> f64 {
    let scale = 10f64.powi(DECIMALS);
    (value * scale).floor() / scale
}
