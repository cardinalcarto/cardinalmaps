//! The conflator's tunable numbers, in one place.
//!
//! Every default here is provisional: none has been calibrated against measured speeds.
//! They can all be overridden from a JSON settings file
//! (any subset of the fields of [`Settings`]), and the level fractions from flags as well.
//! [`Settings::check`] refuses numbers out of their range.

use serde::{Deserialize, Serialize};
use thiserror::Error;
use valinor_live_traffic::{FeedKind, FlowLevel};

use crate::carriageway::LineSettings;
use crate::line_placement::PlacementSettings;

/// The share of an edge's free-flow speed that "free flow" means. Provisional, uncalibrated.
pub const FREE_FLOW_FRACTION: f64 = 1.0;
/// The share of an edge's free-flow speed that "moderate" means. Provisional, uncalibrated.
pub const MODERATE_FRACTION: f64 = 0.75;
/// The share of an edge's free-flow speed that "heavy" means. Provisional, uncalibrated.
pub const HEAVY_FRACTION: f64 = 0.5;
/// The share of an edge's free-flow speed that "stop and go" means. Provisional, uncalibrated.
pub const STOP_AND_GO_FRACTION: f64 = 0.2;
/// How far along its chain's matched path a station governs, each way, in meters,
/// whatever its neighbors say. Provisional.
pub const REACH_M: f64 = 1_500.0;
/// The longest matched gap between two consecutive stations that is filled whole
/// when the two agree, in meters. Provisional.
pub const AGREEING_GAP_MAX_M: f64 = 10_000.0;
/// How far apart two speeds may be and still agree, in km/h. Provisional.
pub const AGREEING_SPEED_TOLERANCE_KPH: f64 = 10.0;
/// The oldest reading that is still written, in seconds. Provisional.
pub const READING_MAX_AGE_S: i64 = 15 * 60;
/// The oldest document that is still used, in seconds:
/// the GTFS-realtime cache's client expiry, which this mirrors.
pub const DOCUMENT_MAX_AGE_S: i64 = 5 * 60;

/// The congestion value of no congestion at all
/// (a traffic record's own scale; 0, which is never written with a speed, means unknown).
pub const CONGESTION_NONE: u8 = 1;
/// The steps of the scale above [`CONGESTION_NONE`]: the top of the scale is 63.
pub const CONGESTION_STEPS: u8 = 62;
/// The most congestion written with a speed.
/// The top of the scale, 63, is never written: a reader takes a stretch with it as closed.
pub const CONGESTION_MOST: u8 = 62;

/// The congestion value written with a speed: how far the speed is below the speed the road
/// has without live traffic (`basis_kph`: the basis of the level fractions), on the record's
/// scale: `1 + round(62 × (1 − min(speed / basis, 1)))`, and never above [`CONGESTION_MOST`]
/// (which only a speed under 1/124 of the basis would be).
///
/// It is the same for every provider, whether the speed came from a level or was measured.
/// With the provisional fractions, free flow is 1, moderate 17, heavy 32,
/// and stop and go 51.
/// Provisional and uncalibrated, as the fractions are.
/// (A reader may band the values: 1 to 15 low, 16 to 31 moderate, 32 to 47 heavy,
/// and 48 to 63 severe.)
pub fn congestion_of(speed_kph: f64, basis_kph: f64) -> u8 {
    if speed_kph.is_nan() || basis_kph.is_nan() || basis_kph <= 0.0 {
        return CONGESTION_NONE;
    }
    let ratio = (speed_kph / basis_kph).clamp(0.0, 1.0);
    let steps = (f64::from(CONGESTION_STEPS) * (1.0 - ratio)).round();
    #[expect(
        clippy::cast_possible_truncation,
        clippy::cast_sign_loss,
        reason = "0 to 62, by the clamp above"
    )]
    let steps = steps as u8;
    (CONGESTION_NONE + steps).min(CONGESTION_MOST)
}

/// What each [`FlowLevel`] means as a share of an edge's free-flow speed.
///
/// Provisional and uncalibrated: a level is a provider's own judgment of congestion,
/// and nothing here has been fitted to measured speeds.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct LevelFractions {
    pub free_flow: f64,
    pub moderate: f64,
    pub heavy: f64,
    pub stop_and_go: f64,
}

impl Default for LevelFractions {
    fn default() -> Self {
        Self {
            free_flow: FREE_FLOW_FRACTION,
            moderate: MODERATE_FRACTION,
            heavy: HEAVY_FRACTION,
            stop_and_go: STOP_AND_GO_FRACTION,
        }
    }
}

impl LevelFractions {
    /// The fraction for a level.
    #[inline]
    pub const fn of(&self, level: FlowLevel) -> f64 {
        match level {
            FlowLevel::FreeFlow => self.free_flow,
            FlowLevel::Moderate => self.moderate,
            FlowLevel::Heavy => self.heavy,
            FlowLevel::StopAndGo => self.stop_and_go,
        }
    }
}

/// How stations and events are matched to the graph.
/// Changing any of these invalidates the cached static match.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MatchSettings {
    /// See [`REACH_M`].
    pub reach_m: f64,
    /// See [`AGREEING_GAP_MAX_M`].
    pub agreeing_gap_max_m: f64,
    /// A gap between two consecutive stations governed as one stretch
    /// ([`crate::extent::chain_extents`]), or a closure between two points, whose length
    /// differs from what its mileposts imply by more than this many meters and by more than
    /// [`Self::gap_length_tolerance_fraction`] of it is treated as a break.
    pub gap_length_tolerance_m: f64,
    /// See [`Self::gap_length_tolerance_m`].
    pub gap_length_tolerance_fraction: f64,
    /// A station placed by its milepost is refused if its coordinates are farther than this
    /// from where its milepost puts it on its line, in meters.
    /// Farther, the coordinates and the milepost disagree too much to say which is wrong.
    /// (WSDOT's SR 99 tunnel stations are up to 210 m off; ODOT's I-84 station at 67th,
    /// whose coordinates are on NE Halsey Street, 568 m.) Provisional.
    pub milepost_max_offset_m: f64,
    /// How the carriageway lines are built ([`crate::carriageway`]).
    pub lines: LineSettings,
    /// How stations are calibrated and placed on the lines ([`crate::line_placement`]).
    pub placement: PlacementSettings,
    /// A chain is dropped unless the cosine of the angle between its net displacement
    /// (in milepost order of travel) and its signed direction is at least this.
    /// A closure at a point in one signed direction, with no feed's line of the road there
    /// and nothing else to tell the direction by, takes a line through the point whose edge
    /// there isn't signed for a direction to run that way when the cosine of the angle
    /// between its course ([`crate::closure::COURSE_SPAN_M`] each way) and the direction is
    /// at least this.
    pub min_direction_cosine: f64,
    /// An edge gets live data only if stations govern at least this share of its length,
    /// since a router applies an edge's overall speed to the whole edge.
    pub min_edge_coverage: f64,
    /// How far from an event's point edges of its road are looked for, in meters.
    pub closure_search_radius_m: f64,
    /// How far along the closed carriageway, each way from an event's point, an off-ramp
    /// signed with the exit number of the event's milepost is looked for, in meters.
    /// A provider gives a closed exit the milepost of its interchange, and the ramp leaves the
    /// carriageway up to about a kilometer before that (I-205's exit 9 southbound leaves 900 m
    /// before ODOT's point for it).
    pub closure_exit_search_m: f64,
    /// A closure between two points is dropped if its path's length differs from what the
    /// mileposts imply by more than this share of it (and by more than
    /// [`Self::gap_length_tolerance_m`]).
    pub closure_length_tolerance_fraction: f64,
    /// A closure between two points is dropped if its path is longer than this many times
    /// the straight line between them.
    pub closure_max_detour_factor: f64,
}

impl Default for MatchSettings {
    fn default() -> Self {
        Self {
            reach_m: REACH_M,
            agreeing_gap_max_m: AGREEING_GAP_MAX_M,
            gap_length_tolerance_m: 400.0,
            gap_length_tolerance_fraction: 0.25,
            milepost_max_offset_m: 300.0,
            lines: LineSettings::default(),
            placement: PlacementSettings::default(),
            min_direction_cosine: 0.3,
            min_edge_coverage: 0.5,
            closure_search_radius_m: 50.0,
            closure_exit_search_m: 3000.0,
            closure_length_tolerance_fraction: 0.25,
            closure_max_detour_factor: 4.0,
        }
    }
}

/// Everything tunable.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Settings {
    pub levels: LevelFractions,
    pub matching: MatchSettings,
    pub staleness: Staleness,
    /// See [`AGREEING_SPEED_TOLERANCE_KPH`].
    pub agreeing_speed_tolerance_kph: f64,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            levels: LevelFractions::default(),
            matching: MatchSettings::default(),
            staleness: Staleness::default(),
            agreeing_speed_tolerance_kph: AGREEING_SPEED_TOLERANCE_KPH,
        }
    }
}

/// Why settings were refused.
#[derive(Debug, Error, PartialEq)]
pub enum SettingsError {
    #[error("{name} must be {}, not {value}", range.describe())]
    OutOfRange {
        name: &'static str,
        range: Range,
        value: f64,
    },
    #[error("an age in seconds must be above 0: {name} is {value}")]
    Age { name: &'static str, value: i64 },
    #[error(
        "the level fractions must not rise from free flow to stop and go: \
         free flow {free_flow}, moderate {moderate}, heavy {heavy}, stop and go {stop_and_go}"
    )]
    LevelOrder {
        free_flow: f64,
        moderate: f64,
        heavy: f64,
        stop_and_go: f64,
    },
}

/// The values a setting may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Range {
    /// A level's share of the free-flow speed: above 0, at most 1.
    LevelFraction,
    /// A share of a whole: 0 to 1.
    Share,
    /// 0 or more: a distance, a speed, a tolerance or a cost.
    NonNegative,
    /// At least 1: how many times longer than the straight line.
    Factor,
    /// A cosine: -1 to 1.
    Cosine,
    /// An angle in degrees: 0 to 180.
    Degrees,
}

impl Range {
    /// Whether `value` is in the range. NaN never is.
    pub fn holds(self, value: f64) -> bool {
        match self {
            Self::LevelFraction => value > 0.0 && value <= 1.0,
            Self::Share => (0.0..=1.0).contains(&value),
            Self::NonNegative => value >= 0.0 && value.is_finite(),
            Self::Factor => value >= 1.0 && value.is_finite(),
            Self::Cosine => (-1.0..=1.0).contains(&value),
            Self::Degrees => (0.0..=180.0).contains(&value),
        }
    }

    /// The range in a few words, for errors.
    pub const fn describe(self) -> &'static str {
        match self {
            Self::LevelFraction => "above 0 and at most 1",
            Self::Share => "from 0 to 1",
            Self::NonNegative => "0 or more",
            Self::Factor => "at least 1",
            Self::Cosine => "from -1 to 1",
            Self::Degrees => "from 0 to 180",
        }
    }
}

impl Settings {
    /// Checks that every number is in its range and that the level fractions don't rise
    /// from free flow to stop and go, so that a typo in a settings file or a flag is refused
    /// instead of written as traffic.
    ///
    /// # Errors
    ///
    /// The first setting out of its range, or the level fractions out of order.
    pub fn check(&self) -> Result<(), SettingsError> {
        use Range::{Cosine, Degrees, Factor, LevelFraction, NonNegative, Share};
        // A setting's name in a settings file, and its value.
        macro_rules! setting {
            ($first:ident $(. $rest:ident)*) => {
                (concat!(stringify!($first) $(, ".", stringify!($rest))*), self.$first$(.$rest)*)
            };
        }
        let numbers = [
            (LevelFraction, setting!(levels.free_flow)),
            (LevelFraction, setting!(levels.moderate)),
            (LevelFraction, setting!(levels.heavy)),
            (LevelFraction, setting!(levels.stop_and_go)),
            (NonNegative, setting!(matching.reach_m)),
            (NonNegative, setting!(matching.agreeing_gap_max_m)),
            (NonNegative, setting!(matching.gap_length_tolerance_m)),
            (
                NonNegative,
                setting!(matching.gap_length_tolerance_fraction),
            ),
            (NonNegative, setting!(matching.milepost_max_offset_m)),
            (Cosine, setting!(matching.min_direction_cosine)),
            (Share, setting!(matching.min_edge_coverage)),
            (NonNegative, setting!(matching.closure_search_radius_m)),
            (NonNegative, setting!(matching.closure_exit_search_m)),
            (
                NonNegative,
                setting!(matching.closure_length_tolerance_fraction),
            ),
            (Factor, setting!(matching.closure_max_detour_factor)),
            (NonNegative, setting!(matching.lines.candidate_radius_m)),
            (Degrees, setting!(matching.lines.max_turn_deg)),
            (NonNegative, setting!(matching.lines.max_bridge_m)),
            (Degrees, setting!(matching.lines.max_bridge_turn_deg)),
            (Factor, setting!(matching.lines.max_bridge_detour)),
            (
                NonNegative,
                setting!(matching.lines.bridge_detour_allowance_m),
            ),
            (NonNegative, setting!(matching.lines.bridge_cost_factor)),
            (NonNegative, setting!(matching.lines.bridge_cost_m)),
            (
                NonNegative,
                setting!(matching.lines.join_tolerance_fraction),
            ),
            (NonNegative, setting!(matching.lines.join_tolerance_m)),
            (NonNegative, setting!(matching.lines.extension_margin_m)),
            (NonNegative, setting!(matching.lines.max_extension_m)),
            (NonNegative, setting!(matching.lines.turn_span_m)),
            (NonNegative, setting!(matching.lines.bridge_heading_span_m)),
            (NonNegative, setting!(matching.lines.max_stitch_slack_m)),
            (NonNegative, setting!(matching.lines.max_parallel_m)),
            (NonNegative, setting!(matching.placement.anchor_radius_m)),
            (
                NonNegative,
                setting!(matching.placement.calibration_tolerance_m),
            ),
            (
                NonNegative,
                setting!(matching.placement.calibration_tolerance_fraction),
            ),
            (NonNegative, setting!(matching.placement.order_slack_m)),
            (NonNegative, setting!(agreeing_speed_tolerance_kph)),
        ];
        if let Some(&(range, (name, value))) = numbers
            .iter()
            .find(|&&(range, (_, value))| !range.holds(value))
        {
            return Err(SettingsError::OutOfRange { name, range, value });
        }
        let ages = [
            setting!(staleness.reading_max_age_s),
            setting!(staleness.document_max_age_s),
            setting!(staleness.closure_document_max_age_s),
        ];
        if let Some(&(name, value)) = ages.iter().find(|&&(_, value)| value <= 0) {
            return Err(SettingsError::Age { name, value });
        }
        let levels = &self.levels;
        let in_order = [
            levels.free_flow,
            levels.moderate,
            levels.heavy,
            levels.stop_and_go,
        ]
        .windows(2)
        .all(|pair| pair[0] >= pair[1]);
        if !in_order {
            return Err(SettingsError::LevelOrder {
                free_flow: levels.free_flow,
                moderate: levels.moderate,
                heavy: levels.heavy,
                stop_and_go: levels.stop_and_go,
            });
        }
        Ok(())
    }
}

/// How old a document of events may be, by its `fetched_at`, before its closures are no
/// longer in force, in seconds. Longer than for readings: a road closed half an hour ago is
/// far more likely still closed than a speed is still right, and reopening every closed road
/// because a feed stalled for a few minutes is the worse error.
/// It mirrors the 30-minute limit of the GTFS-RT cache on alerts.
pub const CLOSURE_DOCUMENT_MAX_AGE_S: i64 = 1800;

/// When data is too old to write.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Staleness {
    /// See [`READING_MAX_AGE_S`].
    pub reading_max_age_s: i64,
    /// See [`DOCUMENT_MAX_AGE_S`].
    pub document_max_age_s: i64,
    /// See [`CLOSURE_DOCUMENT_MAX_AGE_S`].
    pub closure_document_max_age_s: i64,
}

impl Staleness {
    /// How old a document of a feed of `kind`, refreshed every `interval_s`, may be and still
    /// be used, in seconds: the age for its kind, or twice its refresh interval if that is
    /// longer, so that a feed refreshed less often doesn't expire between its refreshes.
    pub fn document_expiry_s(&self, kind: FeedKind, interval_s: u64) -> i64 {
        let max_age_s = match kind {
            // Corridors aren't conflated; they expire as readings do.
            FeedKind::Readings | FeedKind::Corridors => self.document_max_age_s,
            FeedKind::Events => self.closure_document_max_age_s,
        };
        max_age_s.max(i64::try_from(interval_s.saturating_mul(2)).unwrap_or(i64::MAX))
    }
}

impl Default for Staleness {
    fn default() -> Self {
        Self {
            reading_max_age_s: READING_MAX_AGE_S,
            document_max_age_s: DOCUMENT_MAX_AGE_S,
            closure_document_max_age_s: CLOSURE_DOCUMENT_MAX_AGE_S,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settings_file_may_name_any_subset() {
        let settings: Settings =
            serde_json::from_str(r#"{"levels": {"heavy": 0.4}, "matching": {"reach_m": 1000}}"#)
                .unwrap();
        assert!((settings.levels.heavy - 0.4).abs() < 1e-12);
        assert!((settings.levels.moderate - MODERATE_FRACTION).abs() < 1e-12);
        assert!((settings.matching.reach_m - 1000.0).abs() < 1e-12);
        assert_eq!(settings.staleness, Staleness::default());
        assert!(serde_json::from_str::<Settings>(r#"{"level": {}}"#).is_err());
        let settings: Settings = serde_json::from_str(
            r#"{"matching": {"lines": {"max_bridge_m": 1000}, "placement": {"order_slack_m": 5}}}"#,
        )
        .unwrap();
        assert!((settings.matching.lines.max_bridge_m - 1000.0).abs() < 1e-12);
        assert!((settings.matching.lines.candidate_radius_m - 100.0).abs() < 1e-12);
        assert!((settings.matching.placement.order_slack_m - 5.0).abs() < 1e-12);
    }

    #[test]
    fn the_defaults_are_the_documented_constants() {
        let settings = Settings::default();
        assert!((settings.levels.of(FlowLevel::FreeFlow) - 1.0).abs() < 1e-12);
        assert!((settings.levels.of(FlowLevel::Moderate) - 0.75).abs() < 1e-12);
        assert!((settings.levels.of(FlowLevel::Heavy) - 0.5).abs() < 1e-12);
        assert!((settings.levels.of(FlowLevel::StopAndGo) - 0.2).abs() < 1e-12);
        assert!((settings.matching.reach_m - 1500.0).abs() < 1e-12);
        assert!((settings.matching.agreeing_gap_max_m - 10_000.0).abs() < 1e-12);
        assert_eq!(settings.staleness.reading_max_age_s, 900);
        assert_eq!(settings.staleness.document_max_age_s, 300);
        assert_eq!(settings.staleness.closure_document_max_age_s, 1800);
    }

    #[test]
    fn numbers_out_of_their_range_are_refused() {
        assert_eq!(Settings::default().check(), Ok(()));
        let refused = |change: fn(&mut Settings)| {
            let mut settings = Settings::default();
            change(&mut settings);
            settings.check().unwrap_err().to_string()
        };
        // Heavy faster than moderate.
        assert_eq!(
            refused(|settings| settings.levels.heavy = 0.9),
            "the level fractions must not rise from free flow to stop and go: \
             free flow 1, moderate 0.75, heavy 0.9, stop and go 0.2"
        );
        // Coverage meant as a percentage.
        assert_eq!(
            refused(|settings| settings.matching.min_edge_coverage = 50.0),
            "matching.min_edge_coverage must be from 0 to 1, not 50"
        );
        assert_eq!(
            refused(|settings| settings.levels.stop_and_go = 0.0),
            "levels.stop_and_go must be above 0 and at most 1, not 0"
        );
        assert_eq!(
            refused(|settings| settings.matching.lines.max_bridge_m = -1.0),
            "matching.lines.max_bridge_m must be 0 or more, not -1"
        );
        assert_eq!(
            refused(|settings| settings.matching.placement.order_slack_m = f64::NAN),
            "matching.placement.order_slack_m must be 0 or more, not NaN"
        );
        assert_eq!(
            refused(|settings| settings.matching.closure_max_detour_factor = 0.5),
            "matching.closure_max_detour_factor must be at least 1, not 0.5"
        );
        assert_eq!(
            refused(|settings| settings.staleness.closure_document_max_age_s = 0),
            "an age in seconds must be above 0: staleness.closure_document_max_age_s is 0"
        );
        // Levels may be equal, a cosine negative, and a tolerance 0.
        let mut settings = Settings::default();
        settings.levels.moderate = 1.0;
        settings.matching.min_direction_cosine = -0.5;
        settings.matching.lines.join_tolerance_m = 0.0;
        assert_eq!(settings.check(), Ok(()));
    }

    #[test]
    fn a_document_expires_after_its_age_or_two_refreshes() {
        let staleness = Staleness::default();
        assert_eq!(staleness.document_expiry_s(FeedKind::Readings, 60), 300);
        assert_eq!(staleness.document_expiry_s(FeedKind::Readings, 600), 1200);
        assert_eq!(staleness.document_expiry_s(FeedKind::Events, 60), 1800);
        assert_eq!(staleness.document_expiry_s(FeedKind::Events, 3600), 7200);
        assert_eq!(
            staleness.document_expiry_s(FeedKind::Events, u64::MAX),
            i64::MAX
        );
    }

    #[test]
    fn congestion_follows_the_share_of_the_roads_own_speed() {
        // The four levels at their provisional fractions, on any basis.
        for basis in [35.0, 97.0, 113.0] {
            let levels = LevelFractions::default();
            assert_eq!(congestion_of(basis * levels.free_flow, basis), 1);
            assert_eq!(congestion_of(basis * levels.moderate, basis), 17);
            assert_eq!(congestion_of(basis * levels.heavy, basis), 32);
            assert_eq!(congestion_of(basis * levels.stop_and_go, basis), 51);
        }
        // A measured speed takes the same scale; above the basis is no congestion,
        // and a standstill is the most. Never 0, which means unknown,
        // and never 63, which a reader takes as closed.
        assert_eq!(congestion_of(120.0, 100.0), 1);
        assert_eq!(congestion_of(90.0, 100.0), 7);
        assert_eq!(congestion_of(2.0, 100.0), 62);
        assert_eq!(congestion_of(2.0, 250.0), 62);
        assert_eq!(congestion_of(0.0, 100.0), 62);
        assert_eq!(congestion_of(50.0, 0.0), 1);
    }
}
