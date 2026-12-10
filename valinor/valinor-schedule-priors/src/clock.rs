//! Local hours of the week: a stop's scheduled time as the hour of the week where the stop is.
//!
//! GTFS gives a trip's times in its agency's time zone (`agency_timezone`), counted from noon
//! minus 12 hours on the service date. A stop may be in another zone (`stop_timezone`, set on
//! the stop or on its parent station): a coach crossing a border, or a feed whose agency zone is
//! no stop's at all (`FlixBus`'s feeds declare UTC and give the real zones only on stops). Traffic
//! keeps the clock where the road is, so a stretch's hour of the week is the local hour at its
//! first timepoint: the agency's time converted to the stop's zone where the stop has one, and
//! the agency's time as given otherwise.
//!
//! The conversion is done date by date, since the two zones' offsets differ by different amounts
//! across a year (daylight saving time starts and ends on other dates, or not at all), and the
//! local date can be another day than the service date: a trip of a Tuesday's service leaving
//! 02:00 UTC is in New York at 21:00 on Monday. Hours with no conversion are counted by weekday,
//! as the survey always has ([`trip_hours`]).
//!
//! Zones are read from the time zone database built into the binary, never the machine's own.
//! Machines differ in which names they know (Ubuntu ships the older names, such as `US/Eastern`,
//! in a separate package), and the same feeds must give the same hours wherever the job runs.

use std::collections::HashMap;

use jiff::Timestamp;
use jiff::tz::{TimeZone, TimeZoneDatabase};

use crate::calendar::{Service, SurveyWindow};
use crate::feed::FeedData;
use crate::patterns::{HourOfWeek, trip_hours};
use crate::time::Day;

/// Seconds in a day.
const DAY_S: i64 = 86_400;

/// Each date a service runs, and the instant its service day starts (Unix seconds), if the time
/// zone database can place it.
type Days = Vec<(Day, Option<i64>)>;

/// The time zones of a feed, read: its agencies' and its stops'.
#[derive(Debug)]
pub struct FeedClock<'a> {
    /// Each of the feed's zone names ([`FeedData::zone_names`]) as a zone, or `None` for a name
    /// the time zone database doesn't know.
    zones: Vec<Option<TimeZone>>,
    agency_zones: &'a [Option<u32>],
    stop_zones: &'a [Option<u32>],
}

impl<'a> FeedClock<'a> {
    /// The zones of a feed.
    #[must_use]
    pub fn new(feed: &'a FeedData) -> Self {
        // The bundled database only: see the module documentation.
        let database = TimeZoneDatabase::bundled();
        Self {
            zones: feed
                .zone_names
                .iter()
                .map(|name| database.get(name).ok())
                .collect(),
            agency_zones: &feed.agency_zones,
            stop_zones: &feed.stop_zones,
        }
    }

    /// The zone names the time zone database doesn't know, by index into
    /// [`FeedData::zone_names`]. Times in or into them are left in the agency's zone.
    pub fn unknown(&self) -> impl Iterator<Item = usize> + '_ {
        self.zones
            .iter()
            .enumerate()
            .filter(|(_, zone)| zone.is_none())
            .map(|(index, _)| index)
    }

    /// An agency's zone, if it has one the database knows.
    fn agency_zone(&self, agency: u32) -> Option<u32> {
        self.agency_zones
            .get(agency as usize)
            .copied()
            .flatten()
            .filter(|&zone| self.zone(zone).is_some())
    }

    fn zone(&self, index: u32) -> Option<&TimeZone> {
        self.zones.get(index as usize).and_then(Option::as_ref)
    }

    /// The zone a stop's times convert into from an agency zone: the stop's own (or its parent
    /// station's), when it has one the database knows and it isn't the agency zone itself.
    fn foreign_zone(&self, agency_zone: Option<u32>, stop: u32) -> Option<&TimeZone> {
        let agency_zone = agency_zone?;
        let stop_zone = self.stop_zones.get(stop as usize).copied().flatten()?;
        if stop_zone == agency_zone {
            return None;
        }
        self.zone(stop_zone)
    }
}

/// The service days a service runs in a feed's survey window, in one agency zone: each date and
/// the instant its service day starts (noon minus 12 hours, as Unix seconds), kept per service
/// and zone as they are first needed.
#[derive(Debug)]
pub struct ServiceDays {
    window: Option<SurveyWindow>,
    days: HashMap<(u32, u32), Days>,
}

impl ServiceDays {
    /// None kept yet, for a feed whose window (if any) is `window`.
    #[must_use]
    pub fn new(window: Option<SurveyWindow>) -> Self {
        Self {
            window,
            days: HashMap::new(),
        }
    }

    fn of(
        &mut self,
        service: u32,
        services: &[Service],
        zone: (u32, &TimeZone),
    ) -> &[(Day, Option<i64>)] {
        let window = self.window;
        self.days.entry((service, zone.0)).or_insert_with(|| {
            let (Some(window), Some(service)) = (window, services.get(service as usize)) else {
                return Vec::new();
            };
            (window.start.0..=window.end.0)
                .map(Day)
                .filter(|&day| service.runs(day))
                .map(|day| (day, service_day_start(day, zone.1)))
                .collect()
        })
    }
}

/// The instant a service day starts in `zone`: noon minus 12 hours on its date, as Unix seconds.
///
/// `None` for a date the time zone database can't place (none in a real feed's window).
fn service_day_start(day: Day, zone: &TimeZone) -> Option<i64> {
    let noon = day.to_date()?.at(12, 0, 0, 0).to_zoned(zone.clone()).ok()?;
    Some(i64::from(day.0) * DAY_S - i64::from(noon.offset().seconds()))
}

/// The hour of the week in `zone` at an instant (Unix seconds).
fn local_hour(zone: &TimeZone, at: i64) -> Option<HourOfWeek> {
    let offset = zone.to_offset(Timestamp::from_second(at).ok()?).seconds();
    let local = at + i64::from(offset);
    let day = Day(i32::try_from(local.div_euclid(DAY_S)).ok()?);
    let hour = local.rem_euclid(DAY_S) / 3_600;
    // weekday is in 0..7 and hour in 0..24, so the hour of the week is in 0..168.
    let weekday = i64::try_from(day.weekday()).ok()?;
    Some(HourOfWeek(u8::try_from(weekday * 24 + hour).ok()?))
}

/// What converting a trip's times moved, in trip-dates.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Shift {
    /// Trip-dates at a stop in another zone than the agency's, converted.
    pub converted: u64,
    /// Of those, the trip-dates whose hour of the week the conversion changed.
    pub moved: u64,
}

/// How one trip's times become hours of the week at its stops: its service's dates in the
/// survey window, the trips its row stands for, and its agency's zone.
#[derive(Clone, Copy, Debug)]
pub struct TripClock<'a> {
    feed: &'a FeedClock<'a>,
    /// The dates its service runs in the survey window, by weekday (Monday first).
    weekday_dates: [u32; 7],
    /// Each trip the row stands for, as an offset in seconds from the trip's own times (`[0]` for
    /// a trip not given by frequency).
    offsets: &'a [i64],
    agency_zone: Option<u32>,
    /// Each date its service runs in the window and the start of that service day in the agency's
    /// zone; empty unless some stop of the trip is in another zone.
    days: &'a [(Day, Option<i64>)],
}

impl<'a> TripClock<'a> {
    /// The clock of a trip of `agency` on `service`, whose stops are `stops` (stop indices),
    /// running on `weekday_dates` (its service's dates in the window, by weekday) at `offsets`.
    ///
    /// `days` keeps the service's days in the agency's zone, which are needed only when some stop
    /// of the trip is in another zone. [`TripClock::hours`] must be asked only about the trip's
    /// own stops.
    #[must_use]
    pub fn new(
        feed: &'a FeedClock<'a>,
        days: &'a mut ServiceDays,
        services: &[Service],
        (agency, service): (u32, u32),
        stops: impl IntoIterator<Item = u32>,
        weekday_dates: [u32; 7],
        offsets: &'a [i64],
    ) -> Self {
        let agency_zone = feed.agency_zone(agency);
        let converts = agency_zone.is_some()
            && stops
                .into_iter()
                .any(|stop| feed.foreign_zone(agency_zone, stop).is_some());
        let days: &[(Day, Option<i64>)] = match agency_zone {
            Some(zone) if converts => match feed.zone(zone) {
                Some(tz) => days.of(service, services, (zone, tz)),
                None => &[],
            },
            _ => &[],
        };
        Self {
            feed,
            weekday_dates,
            offsets,
            agency_zone,
            days,
        }
    }

    /// The dates its service runs in the survey window, by weekday (Monday first).
    #[inline]
    #[must_use]
    pub fn weekday_dates(&self) -> [u32; 7] {
        self.weekday_dates
    }

    /// Each trip the row stands for, as an offset in seconds from the trip's own times.
    #[inline]
    #[must_use]
    pub fn offsets(&self) -> &'a [i64] {
        self.offsets
    }

    /// The hours of the week the trip leaves stop `stop` (one of its own) at `leaves` (seconds
    /// since its service day began, in the agency's zone), with the trip-dates at each: once for
    /// each date its service runs and each trip its row stands for, at the local hour at the
    /// stop (see the module documentation). Returns what the conversion moved.
    ///
    /// The survey counts a trip at a pattern this way, and stage 3 times it this way, so both
    /// weigh the same trips at the same hours.
    pub fn hours(&self, stop: u32, leaves: i32, mut add: impl FnMut(HourOfWeek, u64)) -> Shift {
        let Some(zone) = self.feed.foreign_zone(self.agency_zone, stop) else {
            trip_hours(&self.weekday_dates, self.offsets, leaves, add);
            return Shift::default();
        };
        debug_assert_eq!(
            self.days.len(),
            self.weekday_dates
                .iter()
                .map(|&n| n as usize)
                .sum::<usize>(),
            "a stop in another zone that the trip's clock was not made for"
        );
        let mut counts = [0_u64; 168];
        let mut shift = Shift::default();
        for &(day, start) in self.days {
            for &offset in self.offsets {
                let seconds = i64::from(leaves) + offset;
                let given = HourOfWeek::new(day.weekday(), seconds);
                let local = start
                    .and_then(|start| local_hour(zone, start + seconds))
                    .unwrap_or(given);
                counts[usize::from(local.0)] += 1;
                shift.converted += 1;
                shift.moved += u64::from(local != given);
            }
        }
        for (hour, &count) in (0_u8..).zip(&counts) {
            if count > 0 {
                add(HourOfWeek(hour), count);
            }
        }
        shift
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calendar::Weekly;
    use crate::time::parse_date;

    fn day(text: &str) -> Day {
        parse_date(text).expect("a date")
    }

    /// A feed's zones: `agency` for agency 0, and `stops` by stop index.
    fn feed(names: &[&str], agency: Option<u32>, stops: &[Option<u32>]) -> FeedData {
        FeedData {
            zone_names: names.iter().map(|&n| n.to_owned()).collect(),
            agency_zones: vec![agency],
            stop_zones: stops.to_vec(),
            ..FeedData::default()
        }
    }

    /// One service running on the given dates only.
    fn on(dates: &[&str]) -> Vec<Service> {
        let mut service = Service {
            weekly: None,
            exceptions: dates.iter().map(|&d| (day(d), true)).collect(),
        };
        service.normalise();
        vec![service]
    }

    fn window(first: &str, last: &str) -> SurveyWindow {
        SurveyWindow {
            start: day(first),
            end: day(last),
        }
    }

    /// The hours a trip of agency 0 on service 0 leaves `stop` at `leaves`, and the shift.
    fn hours(
        data: &FeedData,
        services: &[Service],
        window: SurveyWindow,
        stop: u32,
        leaves: i32,
    ) -> (Vec<(HourOfWeek, u64)>, Shift) {
        let clock = FeedClock::new(data);
        let mut days = ServiceDays::new(Some(window));
        let weekday_dates = services[0].weekday_counts(window);
        let stops = 0..u32::try_from(data.stop_zones.len()).expect("few stops");
        let trip = TripClock::new(
            &clock,
            &mut days,
            services,
            (0, 0),
            stops,
            weekday_dates,
            &[0],
        );
        let mut got = Vec::new();
        let shift = trip.hours(stop, leaves, |hour, weight| got.push((hour, weight)));
        got.sort_unstable();
        (got, shift)
    }

    /// Monday-first hour of the week.
    fn how(weekday: u8, hour: u8) -> HourOfWeek {
        HourOfWeek(weekday * 24 + hour)
    }

    #[test]
    fn utc_times_become_local_on_the_same_or_the_previous_day() {
        // A UTC agency; stop 0 in New York, stop 1 with no zone.
        let data = feed(&["UTC", "America/New_York"], Some(0), &[Some(1), None]);
        // Tuesday 2026-12-08 (EST, UTC-5).
        let services = on(&["20261208"]);
        let w = window("20261205", "20271203");
        // 23:30 UTC is 18:30 in New York, the same service day.
        let (got, shift) = hours(&data, &services, w, 0, 23 * 3_600 + 1_800);
        assert_eq!(got, [(how(1, 18), 1)]);
        assert_eq!(
            shift,
            Shift {
                converted: 1,
                moved: 1
            }
        );
        // 02:00 UTC is 21:00 the previous day (Monday).
        let (got, _) = hours(&data, &services, w, 0, 2 * 3_600);
        assert_eq!(got, [(how(0, 21), 1)]);
        // A time past midnight of the service day: 25:00 UTC on Tuesday's service is Wednesday
        // 01:00 UTC, Tuesday 20:00 in New York.
        let (got, _) = hours(&data, &services, w, 0, 25 * 3_600);
        assert_eq!(got, [(how(1, 20), 1)]);
        // The stop with no zone keeps the agency's hours.
        let (got, shift) = hours(&data, &services, w, 1, 23 * 3_600 + 1_800);
        assert_eq!(got, [(how(1, 23), 1)]);
        assert_eq!(shift, Shift::default());
    }

    #[test]
    fn utc_times_can_move_to_the_next_day_and_follow_daylight_saving_time() {
        // East of UTC: Kolkata (UTC+5:30). Tuesday 2026-12-08 at 20:00 UTC is Wednesday 01:30.
        let data = feed(&["UTC", "Asia/Kolkata"], Some(0), &[Some(1)]);
        let services = on(&["20261208"]);
        let w = window("20261205", "20271203");
        let (got, _) = hours(&data, &services, w, 0, 20 * 3_600);
        assert_eq!(got, [(how(2, 1), 1)]);
        // New York in summer is UTC-4: Tuesday 2027-07-06 at 23:30 UTC is 19:30 there, and in
        // winter (Tuesday 2026-12-08) 18:30.
        let data = feed(&["UTC", "America/New_York"], Some(0), &[Some(1)]);
        let services = on(&["20261208", "20270706"]);
        let (got, shift) = hours(&data, &services, w, 0, 23 * 3_600 + 1_800);
        assert_eq!(got, [(how(1, 18), 1), (how(1, 19), 1)]);
        assert_eq!(
            shift,
            Shift {
                converted: 2,
                moved: 2
            }
        );
    }

    #[test]
    fn a_local_agency_converts_into_a_neighbouring_zone() {
        // A New York agency with a stop in Chicago (one hour behind all year): 08:10 in New York
        // is 07:10 in Chicago, on every date the service runs.
        let data = feed(
            &["America/New_York", "America/Chicago"],
            Some(0),
            &[Some(1)],
        );
        let mut services = vec![Service {
            weekly: Some(Weekly {
                start: day("20261207"),
                end: day("20261211"),
                days: [true, true, true, true, true, false, false],
            }),
            exceptions: Vec::new(),
        }];
        services[0].normalise();
        let (got, shift) = hours(
            &data,
            &services,
            window("20261205", "20271203"),
            0,
            8 * 3_600 + 600,
        );
        assert_eq!(got, (0..5).map(|d| (how(d, 7), 1)).collect::<Vec<_>>());
        assert_eq!(
            shift,
            Shift {
                converted: 5,
                moved: 5
            }
        );
    }

    #[test]
    fn the_same_zone_or_an_unknown_one_is_not_converted() {
        let services = on(&["20261208"]);
        let w = window("20261205", "20271203");
        // The stop names the agency's zone.
        let data = feed(&["Europe/Berlin"], Some(0), &[Some(0)]);
        assert_eq!(
            hours(&data, &services, w, 0, 9 * 3_600),
            (vec![(how(1, 9), 1)], Shift::default())
        );
        // A zone the database doesn't know, on the stop or on the agency.
        let data = feed(&["UTC", "Mars/Olympus"], Some(0), &[Some(1)]);
        assert_eq!(
            hours(&data, &services, w, 0, 9 * 3_600),
            (vec![(how(1, 9), 1)], Shift::default())
        );
        let data = feed(&["Mars/Olympus", "UTC"], Some(0), &[Some(1)]);
        assert_eq!(
            hours(&data, &services, w, 0, 9 * 3_600),
            (vec![(how(1, 9), 1)], Shift::default())
        );
        assert_eq!(FeedClock::new(&data).unknown().collect::<Vec<_>>(), [0]);
        // No agency zone at all.
        let data = feed(&["America/New_York"], None, &[Some(0)]);
        assert_eq!(
            hours(&data, &services, w, 0, 9 * 3_600),
            (vec![(how(1, 9), 1)], Shift::default())
        );
    }

    #[test]
    fn equivalent_zones_convert_without_moving_anything() {
        // US/Eastern is a link to America/New_York: converted, and nothing moves.
        let data = feed(&["US/Eastern", "America/New_York"], Some(0), &[Some(1)]);
        let services = on(&["20261208", "20270315", "20270706"]);
        let (got, shift) = hours(
            &data,
            &services,
            window("20261205", "20271203"),
            0,
            7 * 3_600 + 1_800,
        );
        assert_eq!(got, [(how(0, 7), 1), (how(1, 7), 2)]);
        assert_eq!(
            shift,
            Shift {
                converted: 3,
                moved: 0
            }
        );
    }
}
