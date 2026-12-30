//! Sums of the request records, by hour or day in one time zone.

use jiff::{
    RoundMode, SignedDuration, Timestamp, Unit, ZonedDateTimeRound, civil::Date, tz::TimeZone,
};
use rusqlite::{Connection, Row, ToSql};
use serde::{Deserialize, Serialize};

use super::usage::COUNT_TOKENS;
use crate::error::ApiError;

/// The most hours or days one report covers: over ten years by day, or half a year by hour.
const MAX_BUCKETS: i64 = 4000;

/// The sums of tokens and cost, in the order of [`Bucket`]. `total` cannot overflow, and the cast
/// stops at the largest integer.
pub(super) const SUMS: &str = "CAST(total(tok_in) AS INTEGER), \
    CAST(total(tok_cache_read) AS INTEGER), CAST(total(tok_cache_write) AS INTEGER), \
    CAST(total(tok_out) AS INTEGER), CAST(total(cost_nusd) AS INTEGER)";

const RANGE_RULE: &str = "A report needs `from` before `to`, both in milliseconds since 1970, \
                          and covers at most 4000 hours or days.";

#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Step {
    Hour,
    Day,
}

/// The records from `from` to before `to`, in unix milliseconds.
#[derive(Debug, Clone, Copy, Deserialize)]
pub struct Range {
    pub from: i64,
    pub to: i64,
    pub bucket: Step,
}

/// What the sums are split by.
#[derive(Debug, Clone, Copy, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Group {
    User,
    Model,
    Provider,
}

/// The requests of one hour or day, and of one key if grouped. Empty ones are left out.
#[derive(Debug, PartialEq, Eq, Serialize)]
pub struct Bucket {
    /// The start of the hour or day, which may be before the range.
    pub ts: i64,
    /// The user, model or provider.
    pub key: Option<String>,
    pub requests: i64,
    pub tok_in: i64,
    pub tok_cache_read: i64,
    pub tok_cache_write: i64,
    pub tok_out: i64,
    pub cost_nusd: i64,
    pub queued_ms: i64,
}

/// The part of one hour or day that lies in the range.
pub(super) struct Span {
    /// The start of the whole hour or day.
    pub(super) ts: i64,
    pub(super) day: Date,
    from: i64,
    to: i64,
}

impl Bucket {
    /// Of a row with every column but `ts`.
    pub(super) fn from_row(ts: i64, row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            ts,
            key: row.get(0)?,
            requests: row.get(1)?,
            tok_in: row.get(2)?,
            tok_cache_read: row.get(3)?,
            tok_cache_write: row.get(4)?,
            tok_out: row.get(5)?,
            cost_nusd: row.get(6)?,
            queued_ms: row.get(7)?,
        })
    }
}

impl Range {
    /// The hours or days of `zone` that the range touches, oldest first.
    pub(super) fn spans(&self, zone: &TimeZone) -> Result<Vec<Span>, ApiError> {
        let invalid = || ApiError::InvalidRequest(RANGE_RULE);
        let millis = match self.bucket {
            Step::Hour => SignedDuration::from_hours(1),
            Step::Day => SignedDuration::from_hours(24),
        }
        .as_millis();
        let length = self.to.checked_sub(self.from).ok_or_else(invalid)?;
        if self.from < 0 || length <= 0 || i128::from(length) > millis * i128::from(MAX_BUCKETS) {
            return Err(invalid());
        }
        let from = Timestamp::from_millisecond(self.from).map_err(|_| invalid())?;
        Timestamp::from_millisecond(self.to).map_err(|_| invalid())?;
        let from = from.to_zoned_datetime(zone.clone());
        // The start of the first hour or day.
        let mut start = match self.bucket {
            Step::Hour => {
                let hour = ZonedDateTimeRound::new().smallest(Unit::Hour);
                from.round(hour.mode(RoundMode::Trunc))
            }
            Step::Day => from.start_of_day(),
        }
        .map_err(|_| invalid())?;
        let mut spans = Vec::new();
        loop {
            let next = match self.bucket {
                // By elapsed time, so that an hour which the clock repeats counts twice.
                Step::Hour => start.checked_add(SignedDuration::from_hours(1)),
                Step::Day => start.tomorrow().and_then(|next| next.start_of_day()),
            }
            .map_err(|_| invalid())?;
            let ts = start.timestamp().as_millisecond();
            let end = next.timestamp().as_millisecond();
            spans.push(Span {
                ts,
                day: start.date(),
                from: ts.max(self.from),
                to: end.min(self.to),
            });
            if end >= self.to {
                return Ok(spans);
            }
            start = next;
        }
    }
}

/// The sums of all requests, or of those of one user. Calls that only count tokens are recorded
/// for the audit and are no requests to a model.
pub fn read(
    conn: &Connection,
    zone: &TimeZone,
    range: &Range,
    user_id: Option<i64>,
    group: Option<Group>,
) -> Result<Vec<Bucket>, ApiError> {
    let key = match group {
        None => "NULL",
        Some(Group::User) => "username",
        Some(Group::Model) => "model_name",
        Some(Group::Provider) => "provider_name",
    };
    // Two statements: each uses its own index.
    let whose = user_id.map_or("", |_| "user_id = ?3 AND ");
    let mut statement = conn.prepare_cached(&format!(
        "SELECT {key}, count(*), {SUMS}, CAST(total(queued_ms) AS INTEGER) \
         FROM usage WHERE {whose}ts >= ?1 AND ts < ?2 AND api <> '{COUNT_TOKENS}' \
         GROUP BY 1 ORDER BY 1"
    ))?;
    let mut buckets = Vec::new();
    // One query per hour or day: the time zone's rules are not known to SQLite.
    for span in range.spans(zone)? {
        let mut values: Vec<&dyn ToSql> = vec![&span.from, &span.to];
        values.extend(user_id.as_ref().map(|id| id as &dyn ToSql));
        let mut rows = statement.query(&values[..])?;
        while let Some(row) = rows.next()? {
            buckets.push(Bucket::from_row(span.ts, row)?);
        }
    }
    Ok(buckets)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn millis(time: &str) -> i64 {
        time.parse::<Timestamp>()
            .expect("a valid time")
            .as_millisecond()
    }

    /// The start of each span and its length in minutes.
    fn spans(from: &str, to: &str, bucket: Step, zone: &str) -> Vec<(String, i64)> {
        let range = Range {
            from: millis(from),
            to: millis(to),
            bucket,
        };
        let zone = TimeZone::get(zone).expect("known");
        let spans = range.spans(&zone).expect("a valid range");
        let shown = |span: &Span| {
            let ts = Timestamp::from_millisecond(span.ts).expect("valid");
            (ts.to_string(), (span.to - span.from) / 60_000)
        };
        spans.iter().map(shown).collect()
    }

    #[test]
    fn hours_and_days_follow_the_local_clock() {
        let day = |ts: &str, minutes| (ts.to_owned(), minutes);
        // Berlin sets its clock back on 2026-10-25: a day of 25 hours.
        assert_eq!(
            spans(
                "2026-10-24T12:00:00Z",
                "2026-10-26T00:00:00Z",
                Step::Day,
                "Europe/Berlin"
            ),
            [
                day("2026-10-23T22:00:00Z", 10 * 60),
                day("2026-10-24T22:00:00Z", 25 * 60),
                day("2026-10-25T23:00:00Z", 60),
            ]
        );
        // The hour from 02:00 to 03:00 is there twice.
        assert_eq!(
            spans(
                "2026-10-25T00:30:00Z",
                "2026-10-25T02:00:00Z",
                Step::Hour,
                "Europe/Berlin"
            ),
            [
                day("2026-10-25T00:00:00Z", 30),
                day("2026-10-25T01:00:00Z", 60),
            ]
        );
        assert_eq!(
            spans(
                "2026-10-25T01:30:00Z",
                "2026-10-25T02:00:00Z",
                Step::Hour,
                "Europe/Berlin"
            ),
            [day("2026-10-25T01:00:00Z", 30)],
            "from within the second of the two"
        );
        // Hours of a zone that is half an hour off start at half past.
        assert_eq!(
            spans(
                "2026-12-01T10:00:00Z",
                "2026-12-01T11:00:00Z",
                Step::Hour,
                "Asia/Kolkata"
            ),
            [
                day("2026-12-01T09:30:00Z", 30),
                day("2026-12-01T10:30:00Z", 30),
            ]
        );
    }

    #[test]
    fn a_range_is_bounded_in_every_direction() {
        const HOUR: i64 = 3_600_000;
        let zone = TimeZone::UTC;
        for (case, from, to, bucket, is_valid) in [
            ("the most hours", 0, 4000 * HOUR, Step::Hour, true),
            ("one hour more", 0, 4000 * HOUR + 1, Step::Hour, false),
            ("the most days", 0, 4000 * 24 * HOUR, Step::Day, true),
            ("one day more", 0, 4000 * 24 * HOUR + 1, Step::Day, false),
            ("empty", 5, 5, Step::Hour, false),
            ("backwards", 5, 4, Step::Hour, false),
            ("before 1970", -1, 5, Step::Hour, false),
            ("overflow", i64::MIN, i64::MAX, Step::Day, false),
            ("too late", i64::MAX - 1, i64::MAX, Step::Day, false),
        ] {
            let range = Range { from, to, bucket };
            assert_eq!(range.spans(&zone).is_ok(), is_valid, "{case}");
        }
    }
}
