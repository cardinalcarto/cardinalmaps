//! The parts of a row's key besides its cell, and the coarser labels derived from them.
//!
//! Every enum here serializes by name (`snake_case`), and every number by value,
//! both in uploads and in stored rows.

use core::fmt;
use core::num::NonZeroU8;

use nutype::nutype;
use serde::{Deserialize, Serialize};

/// A road class: Valhalla's eight, in tile order, with Valhalla's JSON names
/// (as `trace_attributes` writes them, and as `valinor_sif::speed_profile` names its rows).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RoadClass {
    Motorway,
    Trunk,
    Primary,
    Secondary,
    Tertiary,
    Unclassified,
    Residential,
    ServiceOther,
}

impl RoadClass {
    /// Every class, in tile order.
    pub const ALL: [Self; 8] = [
        Self::Motorway,
        Self::Trunk,
        Self::Primary,
        Self::Secondary,
        Self::Tertiary,
        Self::Unclassified,
        Self::Residential,
        Self::ServiceOther,
    ];

    /// The class's JSON name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Motorway => "motorway",
            Self::Trunk => "trunk",
            Self::Primary => "primary",
            Self::Secondary => "secondary",
            Self::Tertiary => "tertiary",
            Self::Unclassified => "unclassified",
            Self::Residential => "residential",
            Self::ServiceOther => "service_other",
        }
    }

    /// A class by its JSON name.
    #[must_use]
    pub fn by_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|c| c.name() == name)
    }

    /// The group the class shares depths and a weekly curve with.
    #[inline]
    #[must_use]
    pub const fn group(self) -> ClassGroup {
        match self {
            Self::Motorway => ClassGroup::Motorway,
            Self::Trunk | Self::Primary | Self::Secondary | Self::Tertiary => ClassGroup::Arterial,
            Self::Unclassified | Self::Residential | Self::ServiceOther => ClassGroup::Local,
        }
    }
}

impl fmt::Display for RoadClass {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(feature = "valhalla-graphtile")]
impl From<valhalla_graphtile::RoadClass> for RoadClass {
    #[inline]
    fn from(class: valhalla_graphtile::RoadClass) -> Self {
        match class {
            valhalla_graphtile::RoadClass::Motorway => Self::Motorway,
            valhalla_graphtile::RoadClass::Trunk => Self::Trunk,
            valhalla_graphtile::RoadClass::Primary => Self::Primary,
            valhalla_graphtile::RoadClass::Secondary => Self::Secondary,
            valhalla_graphtile::RoadClass::Tertiary => Self::Tertiary,
            valhalla_graphtile::RoadClass::Unclassified => Self::Unclassified,
            valhalla_graphtile::RoadClass::Residential => Self::Residential,
            valhalla_graphtile::RoadClass::ServiceOther => Self::ServiceOther,
        }
    }
}

#[cfg(feature = "valhalla-graphtile")]
impl From<RoadClass> for valhalla_graphtile::RoadClass {
    #[inline]
    fn from(class: RoadClass) -> Self {
        match class {
            RoadClass::Motorway => Self::Motorway,
            RoadClass::Trunk => Self::Trunk,
            RoadClass::Primary => Self::Primary,
            RoadClass::Secondary => Self::Secondary,
            RoadClass::Tertiary => Self::Tertiary,
            RoadClass::Unclassified => Self::Unclassified,
            RoadClass::Residential => Self::Residential,
            RoadClass::ServiceOther => Self::ServiceOther,
        }
    }
}

/// A group of road classes, the parent of a class (see "Borrowing from larger areas"):
/// classes in a group share a weekly curve, and their depths move together.
///
/// Motorways are a group of their own because a bus cannot stop on a motorway:
/// bus times there need no stop or dwell correction,
/// and behave differently from those on every road a bus can stop on.
/// Arterial and motorway depths also did not move together in the trial, so they are apart.
/// Most trunk roads have stops, signals, and crossings like a primary road,
/// so trunk is an arterial class.
/// Trunk roads built as expressways have none, and take the arterial curve all the same:
/// the road class alone does not tell them apart.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ClassGroup {
    /// Motorways.
    Motorway,
    /// Trunk, primary, secondary, and tertiary roads.
    Arterial,
    /// Unclassified and residential roads, and service and other roads.
    Local,
}

impl ClassGroup {
    /// Every group.
    pub const ALL: [Self; 3] = [Self::Motorway, Self::Arterial, Self::Local];

    /// The group's JSON name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Motorway => "motorway",
            Self::Arterial => "arterial",
            Self::Local => "local",
        }
    }

    /// The classes in the group, in tile order.
    #[must_use]
    pub const fn classes(self) -> &'static [RoadClass] {
        match self {
            Self::Motorway => &[RoadClass::Motorway],
            Self::Arterial => &[
                RoadClass::Trunk,
                RoadClass::Primary,
                RoadClass::Secondary,
                RoadClass::Tertiary,
            ],
            Self::Local => &[
                RoadClass::Unclassified,
                RoadClass::Residential,
                RoadClass::ServiceOther,
            ],
        }
    }
}

impl fmt::Display for ClassGroup {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// An edge's default speed: its speed in the tiles, in whole km/h, as `DirectedEdge::speed`
/// gives it, from 1 to 255.
///
/// It is reported exactly, not binned: costing applies a prior to an edge's own default speed,
/// so the nightly job needs each row's default travel time, and a 10 km/h bin left it a guess of
/// up to 12% at 40 km/h. It is a map attribute, the same for everyone who drives the road, and
/// Valhalla's default speeds are whole numbers taken from few values (speed limits and the
/// defaults by class and density), so it says nothing about the driver.
/// An edge with a default speed of 0 has no default travel time and is never reported.
#[nutype(
    const_fn,
    validate(greater = 0),
    derive(
        Debug,
        Clone,
        Copy,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct DefaultKph(u8);

impl DefaultKph {
    /// A default speed from a nonzero km/h.
    #[inline]
    #[must_use]
    pub const fn of(kph: NonZeroU8) -> Self {
        match Self::try_new(kph.get()) {
            Ok(k) => k,
            Err(_) => unreachable!(),
        }
    }

    /// The speed in metres per second.
    #[inline]
    #[must_use]
    pub fn metres_per_second(self) -> f64 {
        f64::from(self.into_inner()) / 3.6
    }
}

/// Hours in a week.
pub const HOURS_PER_WEEK: u8 = 168;
/// Seconds in a week.
pub const SECONDS_PER_WEEK: u32 = 7 * 86_400;

/// A day of the week, numbered as costing numbers them: Sunday is 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Weekday {
    Sunday,
    Monday,
    Tuesday,
    Wednesday,
    Thursday,
    Friday,
    Saturday,
}

impl Weekday {
    /// Every day, from Sunday.
    pub const ALL: [Self; 7] = [
        Self::Sunday,
        Self::Monday,
        Self::Tuesday,
        Self::Wednesday,
        Self::Thursday,
        Self::Friday,
        Self::Saturday,
    ];

    /// Whether the day is a Saturday or a Sunday.
    #[inline]
    #[must_use]
    pub const fn is_weekend(self) -> bool {
        matches!(self, Self::Saturday | Self::Sunday)
    }
}

/// An hour of the week in local time, from 0 (Sunday 00:00 to 00:59) to 167 (Saturday 23:00).
///
/// This is costing's convention (`seconds_of_week` in `valinor_sif`, from Valhalla's
/// `DateTime::second_of_week`): Sunday first. The trial's Python (`common.py`) put Monday first;
/// this convention wins everywhere, rows included.
#[nutype(
    const_fn,
    validate(less = 168),
    derive(
        Debug,
        Clone,
        Copy,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct HourOfWeek(u8);

/// The first hour of a weekday's afternoon period; earlier hours are the morning period.
///
/// Provisional: the trial's split, where the trial found the exact hour didn't matter.
pub const PERIOD_SPLIT_HOUR: u8 = 13;

/// The periods depths are estimated for: a coarser label for an hour, worked out on the
/// server so that it can change without an app release (see "What the phone uploads").
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Period {
    /// Monday to Friday, before [`PERIOD_SPLIT_HOUR`]: the morning peak and the night before it.
    WeekdayAm,
    /// Monday to Friday, from [`PERIOD_SPLIT_HOUR`]: the afternoon peak and the evening.
    WeekdayPm,
    /// Saturday and Sunday.
    Weekend,
}

impl Period {
    /// Every period.
    pub const ALL: [Self; 3] = [Self::WeekdayAm, Self::WeekdayPm, Self::Weekend];

    /// The period's JSON name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::WeekdayAm => "weekday_am",
            Self::WeekdayPm => "weekday_pm",
            Self::Weekend => "weekend",
        }
    }
}

impl fmt::Display for Period {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

impl HourOfWeek {
    /// The hour of a local time of week, in seconds from Sunday 00:00, as costing is given it.
    /// Seconds past the end of the week wrap, as costing's speed lookups wrap them.
    #[inline]
    #[must_use]
    pub const fn of_seconds_of_week(seconds_of_week: u32) -> Self {
        let hour = (seconds_of_week % SECONDS_PER_WEEK) / 3600;
        // Below 168, so it fits in a `u8`.
        #[expect(clippy::cast_possible_truncation, reason = "below 168")]
        let hour = hour as u8;
        match Self::try_new(hour) {
            Ok(h) => h,
            Err(_) => unreachable!(),
        }
    }

    /// The hour of a day of the week at a local hour of the day (0 to 23).
    #[inline]
    #[must_use]
    pub const fn from_day_hour(day: Weekday, hour: u8) -> Option<Self> {
        if hour >= 24 {
            return None;
        }
        match Self::try_new(day as u8 * 24 + hour) {
            Ok(h) => Some(h),
            Err(_) => None,
        }
    }

    /// The day of the week.
    #[inline]
    #[must_use]
    pub const fn day(self) -> Weekday {
        Weekday::ALL[(self.into_inner() / 24) as usize]
    }

    /// The local hour of the day, 0 to 23.
    #[inline]
    #[must_use]
    pub const fn hour_of_day(self) -> u8 {
        self.into_inner() % 24
    }

    /// The period the hour is in.
    #[inline]
    #[must_use]
    pub const fn period(self) -> Period {
        if self.day().is_weekend() {
            Period::Weekend
        } else if self.hour_of_day() < PERIOD_SPLIT_HOUR {
            Period::WeekdayAm
        } else {
            Period::WeekdayPm
        }
    }

    /// Every hour of the week, from Sunday 00:00.
    pub fn all() -> impl Iterator<Item = Self> {
        (0..HOURS_PER_WEEK).filter_map(|h| Self::try_new(h).ok())
    }
}

/// The lower bound of each pace bin: a drive's travel time over its default travel time.
/// Bin `i` holds the ratios from `PACE_BIN_LOWER_BOUNDS[i]` up to, but not including,
/// the next bound; the last bin has no upper bound.
///
/// Provisional (the design's "Bins" in "Not yet decided"). Each bound is compared as the `f64`
/// nearest its decimal, so a ratio computed as exactly `1.1` is in the second bin.
pub const PACE_BIN_LOWER_BOUNDS: [f64; 7] = [1.0, 1.1, 1.25, 1.5, 2.0, 3.0, 5.0];

/// How slow a drive was against its default speed: its travel time over its default travel
/// time, binned (see [`PACE_BIN_LOWER_BOUNDS`]). Bin 0 is [1, 1.1), bin 6 is 5 and over.
///
/// Ratios below 1 never reach a bin: they are censored to 1 first
/// (see [`crate::drive::Pace::censored`]).
#[nutype(
    const_fn,
    validate(less = 7),
    derive(
        Debug,
        Clone,
        Copy,
        PartialEq,
        Eq,
        PartialOrd,
        Ord,
        Hash,
        Display,
        Serialize,
        Deserialize
    )
)]
pub struct PaceBin(u8);

impl PaceBin {
    /// The bin of a ratio of travel time over default travel time,
    /// or `None` for a ratio below 1, infinite, or NaN.
    #[must_use]
    pub fn of_ratio(ratio: f64) -> Option<Self> {
        if !ratio.is_finite() || ratio < PACE_BIN_LOWER_BOUNDS[0] {
            return None;
        }
        // The number of bounds at or below the ratio is at least 1, since the first is.
        let above = PACE_BIN_LOWER_BOUNDS.partition_point(|&b| b <= ratio);
        u8::try_from(above - 1)
            .ok()
            .and_then(|i| Self::try_new(i).ok())
    }

    /// The bin's ratios: from the lower bound, inclusive, to the upper bound, exclusive
    /// (`None` for the last bin, which has no upper bound).
    #[inline]
    #[must_use]
    pub fn ratio_range(self) -> (f64, Option<f64>) {
        let i = usize::from(self.into_inner());
        (
            PACE_BIN_LOWER_BOUNDS[i],
            PACE_BIN_LOWER_BOUNDS.get(i + 1).copied(),
        )
    }

    /// Every bin, from the fastest.
    pub fn all() -> impl Iterator<Item = Self> {
        (0..7).filter_map(|i| Self::try_new(i).ok())
    }
}

/// The traffic control at the end of an approach.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Control {
    /// A traffic signal.
    Signal,
    /// A stop sign (and no signal).
    StopSign,
}

impl Control {
    /// Every control.
    pub const ALL: [Self; 2] = [Self::Signal, Self::StopSign];

    /// The control's JSON name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Signal => "signal",
            Self::StopSign => "stop_sign",
        }
    }
}

impl fmt::Display for Control {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

/// What the car did at a control, classified as costing classifies it
/// (`valinor_sif::control_delay::Movement`, from the node's headings).
///
/// Costing also has U-turns, which take a left's delay. The phone leaves U-turns out
/// (provisional): they are rare, and counting them as lefts would make lefts look slower.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Movement {
    Straight,
    Right,
    Left,
}

impl Movement {
    /// Every movement.
    pub const ALL: [Self; 3] = [Self::Straight, Self::Right, Self::Left];

    /// The movement's JSON name.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Straight => "straight",
            Self::Right => "right",
            Self::Left => "left",
        }
    }
}

impl fmt::Display for Movement {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.name())
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn kph(k: u8) -> NonZeroU8 {
        NonZeroU8::new(k).expect("nonzero")
    }

    fn hour(h: u8) -> HourOfWeek {
        HourOfWeek::try_new(h).expect("in range")
    }

    #[test]
    fn class_names_and_groups() {
        let names: Vec<_> = RoadClass::ALL.iter().map(|c| c.name()).collect();
        assert_eq!(
            names,
            [
                "motorway",
                "trunk",
                "primary",
                "secondary",
                "tertiary",
                "unclassified",
                "residential",
                "service_other"
            ]
        );
        for class in RoadClass::ALL {
            assert_eq!(
                serde_json::to_value(class).expect("serializes"),
                serde_json::json!(class.name())
            );
            assert_eq!(RoadClass::by_name(class.name()), Some(class));
            assert!(class.group().classes().contains(&class));
        }
        assert_eq!(RoadClass::by_name("Motorway"), None);
        assert!(serde_json::from_str::<RoadClass>("\"motorway_ramp\"").is_err());
        // The groups partition the classes, in order.
        let all: Vec<_> = ClassGroup::ALL
            .iter()
            .flat_map(|g| g.classes().iter().copied())
            .collect();
        assert_eq!(all, RoadClass::ALL);
        assert_eq!(RoadClass::Motorway.group(), ClassGroup::Motorway);
        assert_eq!(ClassGroup::Motorway.classes(), [RoadClass::Motorway]);
        // Most trunk roads have stops, signals, and crossings, like a primary road.
        assert_eq!(RoadClass::Trunk.group(), ClassGroup::Arterial);
        assert_eq!(RoadClass::Tertiary.group(), ClassGroup::Arterial);
        assert_eq!(RoadClass::Unclassified.group(), ClassGroup::Local);
        // Tile order is Valhalla's.
        let tile_classes = [
            valhalla_graphtile::RoadClass::Motorway,
            valhalla_graphtile::RoadClass::Trunk,
            valhalla_graphtile::RoadClass::Primary,
            valhalla_graphtile::RoadClass::Secondary,
            valhalla_graphtile::RoadClass::Tertiary,
            valhalla_graphtile::RoadClass::Unclassified,
            valhalla_graphtile::RoadClass::Residential,
            valhalla_graphtile::RoadClass::ServiceOther,
        ];
        for (tile_class, class) in tile_classes.into_iter().zip(RoadClass::ALL) {
            assert_eq!(tile_class as u8, class as u8, "{class}");
            #[cfg(feature = "valhalla-graphtile")]
            {
                assert_eq!(RoadClass::from(tile_class), class);
                assert_eq!(valhalla_graphtile::RoadClass::from(class), tile_class);
            }
        }
    }

    #[test]
    fn default_speeds() {
        assert_eq!(DefaultKph::of(kph(1)).into_inner(), 1);
        assert_eq!(DefaultKph::of(kph(255)).into_inner(), 255);
        assert!(DefaultKph::try_new(0).is_err());
        assert!((DefaultKph::of(kph(36)).metres_per_second() - 10.0).abs() < 1e-12);
        assert!(serde_json::from_str::<DefaultKph>("0").is_err());
        assert!(serde_json::from_str::<DefaultKph>("256").is_err());
        assert_eq!(
            serde_json::from_str::<DefaultKph>("56").ok(),
            Some(DefaultKph::of(kph(56)))
        );
    }

    #[test]
    fn hours_start_on_sunday() {
        assert_eq!(HourOfWeek::of_seconds_of_week(0), hour(0));
        assert_eq!(hour(0).day(), Weekday::Sunday);
        assert_eq!(HourOfWeek::of_seconds_of_week(3599), hour(0));
        assert_eq!(HourOfWeek::of_seconds_of_week(3600), hour(1));
        // Valinor-sif's `time_info` test: 115 227 s is Monday 08:00:27.
        let h = HourOfWeek::of_seconds_of_week(115_227);
        assert_eq!((h.day(), h.hour_of_day()), (Weekday::Monday, 8));
        assert_eq!(
            HourOfWeek::of_seconds_of_week(SECONDS_PER_WEEK - 1),
            hour(167)
        );
        assert_eq!(hour(167).day(), Weekday::Saturday);
        // Wrapping, as costing's lookups wrap.
        assert_eq!(HourOfWeek::of_seconds_of_week(SECONDS_PER_WEEK), hour(0));
        assert_eq!(HourOfWeek::of_seconds_of_week(u32::MAX), {
            hour(u8::try_from((u32::MAX % SECONDS_PER_WEEK) / 3600).expect("small"))
        });
        assert_eq!(
            HourOfWeek::from_day_hour(Weekday::Tuesday, 17),
            Some(hour(2 * 24 + 17))
        );
        assert_eq!(
            HourOfWeek::from_day_hour(Weekday::Saturday, 23),
            Some(hour(167))
        );
        assert_eq!(HourOfWeek::from_day_hour(Weekday::Monday, 24), None);
        assert!(HourOfWeek::try_new(168).is_err());
        assert!(serde_json::from_str::<HourOfWeek>("168").is_err());
        assert_eq!(HourOfWeek::all().count(), 168);
    }

    #[test]
    fn periods() {
        let p = |day, h| HourOfWeek::from_day_hour(day, h).expect("hour").period();
        assert_eq!(p(Weekday::Sunday, 8), Period::Weekend);
        assert_eq!(p(Weekday::Saturday, 17), Period::Weekend);
        assert_eq!(p(Weekday::Monday, 0), Period::WeekdayAm);
        assert_eq!(p(Weekday::Monday, 12), Period::WeekdayAm);
        assert_eq!(p(Weekday::Monday, 13), Period::WeekdayPm);
        assert_eq!(p(Weekday::Friday, 23), Period::WeekdayPm);
        let counts =
            Period::ALL.map(|period| HourOfWeek::all().filter(|h| h.period() == period).count());
        assert_eq!(counts, [5 * 13, 5 * 11, 2 * 24]);
        for period in Period::ALL {
            assert_eq!(
                serde_json::to_value(period).expect("serializes"),
                serde_json::json!(period.name())
            );
        }
    }

    #[test]
    fn pace_bin_boundaries() {
        let bin = |r: f64| PaceBin::of_ratio(r).map(PaceBin::into_inner);
        assert_eq!(bin(f64::NAN), None);
        assert_eq!(bin(f64::INFINITY), None);
        assert_eq!(bin(0.999_999), None);
        assert_eq!(bin(-1.0), None);
        assert_eq!(bin(1.0), Some(0));
        assert_eq!(bin(1.1f64.next_down()), Some(0));
        assert_eq!(bin(1.1), Some(1));
        assert_eq!(bin(11.0 / 10.0), Some(1));
        assert_eq!(bin(1.25f64.next_down()), Some(1));
        assert_eq!(bin(1.25), Some(2));
        assert_eq!(bin(1.5f64.next_down()), Some(2));
        assert_eq!(bin(1.5), Some(3));
        assert_eq!(bin(2.0f64.next_down()), Some(3));
        assert_eq!(bin(2.0), Some(4));
        assert_eq!(bin(3.0f64.next_down()), Some(4));
        assert_eq!(bin(3.0), Some(5));
        assert_eq!(bin(5.0f64.next_down()), Some(5));
        assert_eq!(bin(5.0), Some(6));
        assert_eq!(bin(1e300), Some(6));
        assert!(PaceBin::try_new(7).is_err());
        assert_eq!(PaceBin::all().count(), 7);
        let last = PaceBin::try_new(6).expect("bin");
        assert_eq!(last.ratio_range(), (5.0, None));
        let first = PaceBin::try_new(0).expect("bin");
        assert_eq!(first.ratio_range(), (1.0, Some(1.1)));
    }

    #[test]
    fn control_and_movement_names() {
        assert_eq!(
            serde_json::to_string(&Control::StopSign).expect("serializes"),
            "\"stop_sign\""
        );
        assert_eq!(
            serde_json::to_string(&Movement::Left).expect("serializes"),
            "\"left\""
        );
        assert!(serde_json::from_str::<Movement>("\"reverse\"").is_err());
        for c in Control::ALL {
            assert_eq!(c.to_string(), c.name());
        }
        for m in Movement::ALL {
            assert_eq!(m.to_string(), m.name());
        }
    }

    proptest! {
        #[test]
        fn a_ratio_is_inside_its_bin(ratio in 1.0f64..100.0) {
            let bin = PaceBin::of_ratio(ratio).expect("a bin");
            let (low, high) = bin.ratio_range();
            prop_assert!(low <= ratio);
            prop_assert!(high.is_none_or(|h| ratio < h));
        }

        #[test]
        fn hours_of_seconds_match_days_and_hours(s in 0u32..SECONDS_PER_WEEK) {
            let h = HourOfWeek::of_seconds_of_week(s);
            prop_assert_eq!(h.day() as u32, s / 86_400);
            prop_assert_eq!(u32::from(h.hour_of_day()), (s % 86_400) / 3600);
            prop_assert_eq!(HourOfWeek::from_day_hour(h.day(), h.hour_of_day()), Some(h));
        }
    }
}
