//! Prices and the cost formula: what reports show and what a monthly budget counts. The only place
//! that knows "not priced" from "free".

use gk_policy::Spent;
use serde::Serialize;

/// Tokens of one request, each counted in exactly one field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Usage {
    pub input_uncached: u64,
    pub cache_read: u64,
    pub cache_write: u64,
    pub output: u64,
}

impl Usage {
    /// What a request with this cost, never negative, counts toward monthly limits.
    pub const fn spent(&self, cost_nusd: i64) -> Spent {
        Spent {
            budget: cost_nusd.unsigned_abs(),
            tokens_in: self
                .input_uncached
                .saturating_add(self.cache_read)
                .saturating_add(self.cache_write),
            tokens_out: self.output,
        }
    }
}

/// Micro-USD per 1M tokens, never negative. `None` is not priced, `Some(0)` is free.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize)]
pub struct Prices {
    #[serde(rename = "price_in")]
    pub input: Option<i64>,
    #[serde(rename = "price_cache_read")]
    pub cache_read: Option<i64>,
    #[serde(rename = "price_cache_write")]
    pub cache_write: Option<i64>,
    #[serde(rename = "price_out")]
    pub output: Option<i64>,
}

impl Prices {
    /// Whether input or output has no price, so that the reported cost is too low.
    pub const fn unpriced(&self) -> bool {
        self.input.is_none() || self.output.is_none()
    }

    /// The cost in nano-USD, rounded up. A missing price counts as 0.
    pub fn cost_nusd(&self, usage: &Usage) -> i64 {
        let thousandths = [
            (usage.input_uncached, self.input),
            (usage.cache_read, self.cache_read),
            (usage.cache_write, self.cache_write),
            (usage.output, self.output),
        ]
        .into_iter()
        // One product is below 2^127, the sum of four may not be.
        .map(|(tokens, price)| i128::from(tokens) * i128::from(price.unwrap_or(0)))
        .fold(0, i128::saturating_add);
        i64::try_from(thousandths.saturating_add(999) / 1000).unwrap_or(i64::MAX)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const fn usage(input_uncached: u64, cache_read: u64, cache_write: u64, output: u64) -> Usage {
        Usage {
            input_uncached,
            cache_read,
            cache_write,
            output,
        }
    }

    const fn prices(all: [Option<i64>; 4]) -> Prices {
        let [input, cache_read, cache_write, output] = all;
        Prices {
            input,
            cache_read,
            cache_write,
            output,
        }
    }

    #[test]
    fn cost() {
        // 3 USD in, 0.30 USD cache read, 3.75 USD cache write, 15 USD out per 1M tokens.
        let priced = prices([
            Some(3_000_000),
            Some(300_000),
            Some(3_750_000),
            Some(15_000_000),
        ]);
        let most = prices([Some(i64::MAX); 4]);
        for (case, prices, usage, expected) in [
            ("nothing used", priced, usage(0, 0, 0, 0), 0),
            (
                "1M of each",
                priced,
                usage(1_000_000, 1_000_000, 1_000_000, 1_000_000),
                22_050_000_000,
            ),
            (
                "each field has its own price",
                priced,
                usage(1, 10, 100, 1000),
                3_000 + 3_000 + 375_000 + 15_000_000,
            ),
            (
                "exact",
                prices([Some(1000), None, None, None]),
                usage(1, 0, 0, 0),
                1,
            ),
            (
                "rounds up",
                prices([Some(1001), None, None, None]),
                usage(1, 0, 0, 0),
                2,
            ),
            (
                "rounds the sum, not each part",
                prices([Some(1), Some(1), Some(1), Some(1)]),
                usage(1, 1, 1, 1),
                1,
            ),
            (
                "missing prices are 0",
                prices([None, None, None, Some(2000)]),
                usage(9, 9, 9, 1),
                2,
            ),
            ("free", prices([Some(0); 4]), usage(9, 9, 9, 9), 0),
            (
                "largest input",
                most,
                usage(u64::MAX, u64::MAX, u64::MAX, u64::MAX),
                i64::MAX,
            ),
        ] {
            assert_eq!(prices.cost_nusd(&usage), expected, "{case}");
        }
    }

    #[test]
    fn unpriced() {
        for (all, expected) in [
            ([Some(1), None, None, Some(1)], false),
            ([Some(0), None, None, Some(0)], false),
            ([None, Some(1), Some(1), Some(1)], true),
            ([Some(1), Some(1), Some(1), None], true),
        ] {
            assert_eq!(prices(all).unpriced(), expected, "{all:?}");
        }
    }
}
