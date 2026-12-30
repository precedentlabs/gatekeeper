//! What is limited per calendar month, and the months.

use std::{fmt, num::NonZeroU64, str::FromStr};

use jiff::{Timestamp, ZonedDateTime, civil::Date, tz::TimeZone};
use serde::Serialize;

/// The API has budgets in micro-USD, spending is counted in nano-USD.
const NANO_PER_MICRO: NonZeroU64 = NonZeroU64::new(1000).unwrap();

/// One value for each thing that is limited per month.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Monthly<T> {
    pub budget: T,
    pub tokens_in: T,
    pub tokens_out: T,
}

/// Nano-USD and tokens.
pub type Spent = Monthly<u64>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum MonthlyKind {
    Budget,
    TokensIn,
    TokensOut,
}

impl MonthlyKind {
    pub const ALL: [Self; 3] = [Self::Budget, Self::TokensIn, Self::TokensOut];

    /// A counted amount in the units of the API: micro-USD for the budget, else tokens.
    pub const fn in_api_units(self, amount: u64) -> u64 {
        match self {
            Self::Budget => amount / NANO_PER_MICRO.get(),
            Self::TokensIn | Self::TokensOut => amount,
        }
    }
}

/// A budget in micro-USD, as the API has it, in nano-USD, as it is counted.
pub const fn counted_budget(micro_usd: NonZeroU64) -> NonZeroU64 {
    micro_usd.saturating_mul(NANO_PER_MICRO)
}

impl<T> Monthly<T> {
    pub const fn get(&self, kind: MonthlyKind) -> &T {
        match kind {
            MonthlyKind::Budget => &self.budget,
            MonthlyKind::TokensIn => &self.tokens_in,
            MonthlyKind::TokensOut => &self.tokens_out,
        }
    }

    pub const fn get_mut(&mut self, kind: MonthlyKind) -> &mut T {
        match kind {
            MonthlyKind::Budget => &mut self.budget,
            MonthlyKind::TokensIn => &mut self.tokens_in,
            MonthlyKind::TokensOut => &mut self.tokens_out,
        }
    }

    pub(crate) fn map<U>(self, mut f: impl FnMut(T) -> U) -> Monthly<U> {
        Monthly {
            budget: f(self.budget),
            tokens_in: f(self.tokens_in),
            tokens_out: f(self.tokens_out),
        }
    }
}

/// Whether `used` is `percent` of `limit` or more: at 100 the limit is used up, below that it is at
/// its warning level.
pub fn is_reached(used: u64, limit: u64, percent: u8) -> bool {
    u128::from(used) * 100 >= u128::from(limit) * u128::from(percent)
}

/// A calendar month, as text `2027-01`. The default is before every real one.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Month {
    pub year: i16,
    pub month: i8,
}

impl Month {
    pub fn of(now: Timestamp, zone: &TimeZone) -> Self {
        zone.to_datetime(now).date().into()
    }

    /// When the next month begins in `zone`; the end of time after the last supported month.
    pub(crate) fn end(self, zone: &TimeZone) -> ZonedDateTime {
        Date::new(self.year, self.month, 1)
            .and_then(|first| first.last_of_month().tomorrow())
            .and_then(|next| next.to_zoned_datetime(zone.clone()))
            .unwrap_or_else(|_| Timestamp::MAX.to_zoned_datetime(zone.clone()))
    }
}

impl From<Date> for Month {
    fn from(date: Date) -> Self {
        Self {
            year: date.year(),
            month: date.month(),
        }
    }
}

impl fmt::Display for Month {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{:04}-{:02}", self.year, self.month)
    }
}

impl FromStr for Month {
    type Err = jiff::Error;

    fn from_str(text: &str) -> Result<Self, Self::Err> {
        let month: Self = format!("{text}-01").parse::<Date>()?.into();
        // A date may be written in other ways too, and with a time.
        if month.to_string() == text {
            Ok(month)
        } else {
            Err(jiff::Error::from_args(format_args!("not a month")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_month_is_written_as_it_is_read() {
        for (text, year, month) in [("2027-01", 2027, 1), ("0999-12", 999, 12)] {
            let parsed: Month = text.parse().expect("a month");
            assert_eq!(parsed, Month { year, month });
            assert_eq!(parsed.to_string(), text);
        }
        for text in [
            "",
            "2027",
            "2027-13",
            "2027-1",
            "2027-01-01",
            "2027-01-05T10",
            "2027-01-05 10:00",
            "+002027-01",
        ] {
            assert!(text.parse::<Month>().is_err(), "{text:?}");
        }
    }
}
