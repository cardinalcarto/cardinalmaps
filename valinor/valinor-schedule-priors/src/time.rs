//! GTFS times and dates.
//!
//! Dates are kept as [`Day`]s, a count of days since 1970-01-01, so calendars can be counted
//! with arithmetic; [`jiff`] checks that a date exists and names its weekday.

use jiff::civil::Date;
use serde::{Deserialize, Deserializer, Serialize, Serializer};

/// A civil date, as days since 1970-01-01.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Day(pub i32);

/// 1970-01-01, a Thursday: three days after a Monday.
const EPOCH_WEEKDAY: i32 = 3;

impl Day {
    /// The weekday, Monday 0 to Sunday 6.
    #[inline]
    pub fn weekday(self) -> usize {
        // rem_euclid of 7 is in 0..7, so the cast is exact.
        usize::try_from((self.0 + EPOCH_WEEKDAY).rem_euclid(7)).unwrap_or(0)
    }

    /// The date as a civil date, if it is one jiff can represent.
    pub fn to_date(self) -> Option<Date> {
        // `try_days`, since `days` panics past a span's range (about 20,000 years).
        let span = jiff::Span::new().try_days(i64::from(self.0)).ok()?;
        Date::constant(1970, 1, 1).checked_add(span).ok()
    }

    /// Whether the date is one of Monday to Friday.
    #[inline]
    pub fn is_weekday(self) -> bool {
        self.weekday() < 5
    }
}

impl core::fmt::Display for Day {
    /// `YYYY-MM-DD`, or the count of days for a date jiff can't represent.
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self.to_date() {
            Some(date) => write!(f, "{date}"),
            None => write!(f, "day{}", self.0),
        }
    }
}

impl Serialize for Day {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.to_date() {
            Some(date) => serializer.collect_str(&date),
            None => serializer.serialize_i32(self.0),
        }
    }
}

impl<'de> Deserialize<'de> for Day {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let text = String::deserialize(deserializer)?;
        text.parse::<Date>()
            .map(day_of)
            .map_err(serde::de::Error::custom)
    }
}

/// Parses `HH:MM:SS` or `H:MM:SS`, where hours may be 24 or more, into seconds.
///
/// `None` means the text isn't a GTFS time or is too large for an `i32` of seconds.
pub fn parse_time(text: &str) -> Option<i32> {
    let mut parts = text.trim().split(':');
    let hours = digits(parts.next()?)?;
    let minutes = digits(parts.next()?)?;
    let seconds = digits(parts.next()?)?;
    if parts.next().is_some() || minutes >= 60 || seconds >= 60 {
        return None;
    }
    hours
        .checked_mul(3600)?
        .checked_add(minutes * 60)?
        .checked_add(seconds)
}

fn digits(text: &str) -> Option<i32> {
    if text.is_empty() || text.len() > 9 || !text.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    text.parse().ok()
}

/// Parses a GTFS `YYYYMMDD` date.
pub fn parse_date(text: &str) -> Option<Day> {
    let bytes = text.trim().as_bytes();
    if bytes.len() != 8 || !bytes.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let number = |range: core::ops::Range<usize>| -> i32 {
        bytes[range]
            .iter()
            .fold(0, |n, &b| n * 10 + i32::from(b - b'0'))
    };
    let date = Date::new(
        i16::try_from(number(0..4)).ok()?,
        i8::try_from(number(4..6)).ok()?,
        i8::try_from(number(6..8)).ok()?,
    )
    .ok()?;
    Some(day_of(date))
}

/// The [`Day`] of a civil date.
///
/// Howard Hinnant's `days_from_civil`, since calendars of national feeds hold millions of
/// dates and jiff's spans are built for generality, not speed.
/// The `days_agree_with_jiff` test checks the two agree.
pub fn day_of(date: Date) -> Day {
    let month = i32::from(date.month());
    let day = i32::from(date.day());
    let year = i32::from(date.year()) - i32::from(month <= 2);
    let era = year.div_euclid(400);
    let year_of_era = year - era * 400;
    let day_of_year = (153 * (month + if month > 2 { -3 } else { 9 }) + 2) / 5 + day - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Day(era * 146_097 + day_of_era - 719_468)
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn times_past_midnight() {
        assert_eq!(parse_time("08:15:30"), Some(8 * 3600 + 15 * 60 + 30));
        assert_eq!(parse_time("8:15:30"), Some(8 * 3600 + 15 * 60 + 30));
        assert_eq!(parse_time("29:30:00"), Some(29 * 3600 + 30 * 60));
        assert_eq!(parse_time(" 24:00:00 "), Some(86_400));
    }

    #[test]
    fn invalid_times() {
        for text in [
            "",
            "1:2",
            "1:2:3:4",
            "08:60:00",
            "08:00:60",
            "a:00:00",
            "-1:00:00",
            "99999999999:00:00",
        ] {
            assert_eq!(parse_time(text), None, "{text}");
        }
    }

    #[test]
    fn dates_and_weekdays() {
        assert_eq!(parse_date("19700101"), Some(Day(0)));
        assert_eq!(parse_date("19691231"), Some(Day(-1)));
        // 2026-12-05 is a Saturday.
        let day = parse_date("20261205").expect("a date");
        assert_eq!(day.weekday(), 5);
        assert!(!day.is_weekday());
        assert_eq!(day.to_date(), Some(Date::constant(2026, 12, 5)));
        assert_eq!(day.to_string(), "2026-12-05");
        // Past jiff's dates, and past its spans.
        assert_eq!(Day(7_000_000).to_string(), "day7000000");
        assert_eq!(Day(i32::MAX).to_string(), format!("day{}", i32::MAX));
        assert_eq!(parse_date("2026111"), None);
        assert_eq!(parse_date("20261310"), None);
        assert_eq!(parse_date("20260230"), None);
    }

    proptest! {
        #[test]
        fn time_round_trip(hours in 0_i32..1_000, minutes in 0_i32..60, seconds in 0_i32..60) {
            let text = format!("{hours:02}:{minutes:02}:{seconds:02}");
            prop_assert_eq!(parse_time(&text), Some(hours * 3600 + minutes * 60 + seconds));
        }

        #[test]
        fn days_agree_with_jiff(offset in -40_000_i32..40_000) {
            let day = Day(offset);
            let date = day.to_date().expect("in range");
            prop_assert_eq!(day_of(date), day);
            let weekday = usize::try_from(date.weekday().to_monday_zero_offset()).expect("0..7");
            prop_assert_eq!(day.weekday(), weekday);
        }
    }
}
