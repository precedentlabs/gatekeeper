//! Time windows on the clock of a time zone.

use std::iter;

use jiff::{
    Timestamp, ZonedDateTime,
    civil::{self, DateTime},
    tz::{AmbiguousOffset, TimeZone},
};

use crate::document::{Weekday, Window};

/// Yesterday, whose windows may cross midnight, to two weeks ahead: a clock change can skip a
/// weekly window once.
const DAYS: usize = 16;

/// The windows of a block in the timezone of its policy.
#[derive(Debug)]
pub struct Schedule {
    /// Each names a day at most once.
    pub windows: Vec<Window>,
    /// IANA name.
    pub timezone: String,
    /// `None` if the name is unknown: such a schedule is never open.
    zone: Option<TimeZone>,
}

impl Schedule {
    pub(crate) fn new(windows: &[Window], timezone: &str) -> Self {
        Self {
            windows: windows.iter().map(with_days_once).collect(),
            timezone: timezone.to_owned(),
            zone: TimeZone::get(timezone).ok(),
        }
    }

    /// The error is the next opening, if any.
    pub(crate) fn check_open(&self, now: Timestamp) -> Result<(), Option<ZonedDateTime>> {
        let zone = self.zone.as_ref().ok_or(None)?;
        let yesterday = zone.to_datetime(now).date().yesterday().ok();
        for day in iter::successors(yesterday, |day| day.tomorrow().ok()).take(DAYS) {
            if self
                .spans(day, zone)
                .any(|(from, to)| (from..to).contains(&now))
            {
                return Ok(());
            }
            let opens = self
                .spans(day, zone)
                .map(|(from, _)| from)
                .filter(|&from| from > now)
                .min();
            if let Some(opens) = opens {
                return Err(Some(opens.to_zoned_datetime(zone.clone())));
            }
        }
        Err(None)
    }

    /// Start and end of the windows that start on `day`, without those a clock change skips.
    fn spans(
        &self,
        day: civil::Date,
        zone: &TimeZone,
    ) -> impl Iterator<Item = (Timestamp, Timestamp)> {
        let weekday = Weekday::from(day.weekday());
        self.windows
            .iter()
            .filter(move |window| window.days.contains(&weekday))
            .filter_map(move |window| span(window, day, zone))
            .filter(|(from, to)| from < to)
    }
}

/// A policy may repeat days without limit, and each path looks at all that are kept.
fn with_days_once(window: &Window) -> Window {
    let mut days = Vec::new();
    for &day in &window.days {
        if !days.contains(&day) {
            days.push(day);
        }
    }
    Window { days, ..*window }
}

/// Start and end of the window that starts on `day`; `None` past the last supported date.
fn span(window: &Window, day: civil::Date, zone: &TimeZone) -> Option<(Timestamp, Timestamp)> {
    let last_day = if window.to <= window.from {
        day.tomorrow().ok()?
    } else {
        day
    };
    Some((
        first_reaching(day.to_datetime(window.from), zone)?,
        first_reaching(last_day.to_datetime(window.to), zone)?,
    ))
}

/// The first instant at which the clock shows `time` or, where it jumps over `time`, a later time.
fn first_reaching(time: DateTime, zone: &TimeZone) -> Option<Timestamp> {
    let instant = zone.to_ambiguous_timestamp(time);
    let skipped = matches!(instant.offset(), AmbiguousOffset::Gap { .. });
    let earlier = instant.earlier().ok()?;
    if skipped {
        // `earlier` lies before the jump.
        zone.following(earlier).next().map(|jump| jump.timestamp())
    } else {
        Some(earlier)
    }
}

impl From<civil::Weekday> for Weekday {
    fn from(day: civil::Weekday) -> Self {
        match day {
            civil::Weekday::Monday => Self::Mon,
            civil::Weekday::Tuesday => Self::Tue,
            civil::Weekday::Wednesday => Self::Wed,
            civil::Weekday::Thursday => Self::Thu,
            civil::Weekday::Friday => Self::Fri,
            civil::Weekday::Saturday => Self::Sat,
            civil::Weekday::Sunday => Self::Sun,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const WEEKDAYS: &str =
        r#"[{"days":["mon","tue","wed","thu","fri"],"from":"08:00","to":"18:00"}]"#;
    const MONDAY_NIGHT: &str = r#"[{"days":["mon"],"from":"22:00","to":"06:00"}]"#;
    const SUNDAY: &str = r#"[{"days":["sun"],"from":"00:00","to":"00:00"}]"#;
    const EARLY_SUNDAY: &str = r#"[{"days":["sun"],"from":"02:30","to":"04:00"}]"#;
    const SKIPPED_HOUR: &str = r#"[{"days":["sun"],"from":"02:15","to":"02:45"}]"#;
    const TWO: &str = r#"[{"days":["mon"],"from":"14:00","to":"15:00"},{"days":["mon"],"from":"08:00","to":"09:00"}]"#;

    /// `"open"`, `"never"` or the next opening.
    fn state(windows: &str, timezone: &str, now: &str) -> String {
        let windows: Vec<Window> = serde_json::from_str(windows).expect("valid windows");
        let now: Timestamp = now.parse().expect("a valid time");
        match Schedule::new(&windows, timezone).check_open(now) {
            Ok(()) => "open".to_owned(),
            Err(Some(opens)) => opens.to_string(),
            Err(None) => "never".to_owned(),
        }
    }

    #[test]
    fn a_day_is_kept_once() {
        let read = |days: &str| {
            let json = format!(r#"[{{"days":[{days}],"from":"08:00","to":"18:00"}}]"#);
            serde_json::from_str::<Vec<Window>>(&json).expect("valid windows")
        };
        for (days, expected) in [
            (r#""fri","mon","mon","fri","tue""#, r#""fri","mon","tue""#),
            ("", ""),
        ] {
            let schedule = Schedule::new(&read(days), "UTC");
            assert_eq!(schedule.windows, read(expected), "{days}");
        }
    }

    /// 2027-01-04 is a Monday. Berlin changes its clocks on Sundays: 2027-03-28 from 02:00 to
    /// 03:00 and 2027-10-31 from 03:00 back to 02:00.
    #[test]
    fn windows_follow_the_local_clock() {
        for (windows, now, expected) in [
            // plain days
            (
                WEEKDAYS,
                "2027-01-04T07:59:59+01",
                "2027-01-04T08:00:00+01:00[Europe/Berlin]",
            ),
            (WEEKDAYS, "2027-01-04T08:00+01", "open"),
            (WEEKDAYS, "2027-01-04T17:59:59+01", "open"),
            (
                WEEKDAYS,
                "2027-01-04T18:00+01",
                "2027-01-05T08:00:00+01:00[Europe/Berlin]",
            ),
            // closed for days
            (
                WEEKDAYS,
                "2027-01-08T18:00+01",
                "2027-01-11T08:00:00+01:00[Europe/Berlin]",
            ),
            // across midnight; belongs to the day it starts on
            (
                MONDAY_NIGHT,
                "2027-01-04T05:00+01",
                "2027-01-04T22:00:00+01:00[Europe/Berlin]",
            ),
            (MONDAY_NIGHT, "2027-01-05T05:59+01", "open"),
            (
                MONDAY_NIGHT,
                "2027-01-05T06:00+01",
                "2027-01-11T22:00:00+01:00[Europe/Berlin]",
            ),
            // the whole day, also when it has 23 or 25 hours
            (
                SUNDAY,
                "2027-03-27T23:59:59+01",
                "2027-03-28T00:00:00+01:00[Europe/Berlin]",
            ),
            (SUNDAY, "2027-03-28T23:59:59+02", "open"),
            (
                SUNDAY,
                "2027-03-29T00:00+02",
                "2027-04-04T00:00:00+02:00[Europe/Berlin]",
            ),
            (SUNDAY, "2027-10-31T23:59:59+01", "open"),
            (
                SUNDAY,
                "2027-11-01T00:00+01",
                "2027-11-07T00:00:00+01:00[Europe/Berlin]",
            ),
            // the opening offset is the one after the change
            (
                WEEKDAYS,
                "2027-03-26T18:00+01",
                "2027-03-29T08:00:00+02:00[Europe/Berlin]",
            ),
            // 02:30 does not exist: opens when the clock jumps to 03:00
            (
                EARLY_SUNDAY,
                "2027-03-28T01:59:59+01",
                "2027-03-28T03:00:00+02:00[Europe/Berlin]",
            ),
            (EARLY_SUNDAY, "2027-03-28T03:00+02", "open"),
            (
                EARLY_SUNDAY,
                "2027-03-28T04:00+02",
                "2027-04-04T02:30:00+02:00[Europe/Berlin]",
            ),
            // wholly skipped: next week, also when seen from the week before
            (
                SKIPPED_HOUR,
                "2027-03-21T03:00+01",
                "2027-04-04T02:15:00+02:00[Europe/Berlin]",
            ),
            // 02:15 to 02:45 happens twice: only the first one counts
            (SKIPPED_HOUR, "2027-10-31T02:30+02", "open"),
            (
                SKIPPED_HOUR,
                "2027-10-31T02:30+01",
                "2027-11-07T02:15:00+01:00[Europe/Berlin]",
            ),
            // the earliest of several, whatever their order
            (
                TWO,
                "2027-01-04T07:00+01",
                "2027-01-04T08:00:00+01:00[Europe/Berlin]",
            ),
            (
                TWO,
                "2027-01-04T10:00+01",
                "2027-01-04T14:00:00+01:00[Europe/Berlin]",
            ),
            (TWO, "2027-01-04T14:30+01", "open"),
            ("[]", "2027-01-04T10:00+01", "never"),
            (
                r#"[{"days":[],"from":"08:00","to":"18:00"}]"#,
                "2027-01-04T10:00+01",
                "never",
            ),
        ] {
            assert_eq!(
                state(windows, "Europe/Berlin", now),
                expected,
                "{windows} at {now}"
            );
        }
    }

    #[test]
    fn an_unknown_timezone_is_never_open() {
        assert_eq!(state(SUNDAY, "Mars/Olympus", "2027-01-03T12:00Z"), "never");
    }
}
