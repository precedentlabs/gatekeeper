//! How long to wait before each new attempt, or between two lists of limits.

use std::ops::RangeInclusive;

/// Counts the pauses since it was created.
#[derive(Default)]
pub(super) struct Backoff {
    attempt: u32,
}

impl Backoff {
    /// The number of the next pause, from 1, and its length in milliseconds.
    pub(super) fn advance(&mut self) -> (u32, u64) {
        self.attempt = self.attempt.saturating_add(1);
        (self.attempt, rand::random_range(delay_ms(self.attempt)))
    }
}

/// 1, 2, 4 … 30 s, less up to half of it so that clients do not return in step.
fn delay_ms(attempt: u32) -> RangeInclusive<u64> {
    let full = (1000 << (attempt - 1).min(5)).min(30_000);
    full / 2..=full
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn delays_double_up_to_30_seconds() {
        let mut backoff = Backoff::default();
        for (attempt, full) in (1..).zip([1000, 2000, 4000, 8000, 16_000, 30_000, 30_000]) {
            assert_eq!(delay_ms(attempt), full / 2..=full, "attempt {attempt}");
            let (number, delay) = backoff.advance();
            assert_eq!(number, attempt);
            assert!((full / 2..=full).contains(&delay), "attempt {attempt}");
        }
        assert_eq!(delay_ms(u32::MAX), 15_000..=30_000);
    }
}
