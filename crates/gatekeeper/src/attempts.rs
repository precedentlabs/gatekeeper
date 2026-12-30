//! A limit on how often something may happen per key, in bounded memory.

use std::{
    collections::VecDeque,
    hash::Hash,
    net::{IpAddr, Ipv6Addr},
    sync::Arc,
    time::Duration,
};

use moka::sync::Cache;
use parking_lot::Mutex;
use tokio::time::Instant;

/// How many keys are watched at once; beyond it the longest unused ones are forgotten.
const MAX_KEYS: u64 = 10_000;

/// Allows `limit` attempts per key within any `window`.
pub struct Attempts<K> {
    limit: usize,
    window: Duration,
    /// When the attempts that count within the last `window` were made, oldest first.
    counted: Cache<K, Arc<Mutex<VecDeque<Instant>>>>,
}

impl<K: Clone + Eq + Hash + Send + Sync + 'static> Attempts<K> {
    pub fn new(limit: usize, window: Duration) -> Self {
        Self {
            limit,
            window,
            counted: Cache::builder()
                .max_capacity(MAX_KEYS)
                .eviction_policy(moka::policy::EvictionPolicy::lru())
                .time_to_idle(window)
                .build(),
        }
    }

    /// Whether the attempt is allowed. One that is not does not count.
    pub fn allow(&self, key: &K, now: Instant) -> bool {
        let counted = self.counted.get_with_by_ref(key, Arc::default);
        let mut counted = counted.lock();
        self.forget_old(&mut counted, now);
        let is_allowed = counted.len() < self.limit;
        if is_allowed {
            counted.push_back(now);
        }
        is_allowed
    }

    /// Whether [`Self::allow`] would refuse an attempt. For one whose outcome decides whether it
    /// counts: ask before it, and call [`Self::allow`] afterwards.
    pub fn is_full(&self, key: &K, now: Instant) -> bool {
        self.counted.get(key).is_some_and(|counted| {
            let mut counted = counted.lock();
            self.forget_old(&mut counted, now);
            counted.len() >= self.limit
        })
    }

    fn forget_old(&self, counted: &mut VecDeque<Instant>, now: Instant) {
        while counted
            .pop_front_if(|at| now.duration_since(*at) >= self.window)
            .is_some()
        {}
    }
}

/// What limits per IP count by. An IPv6 host can use every address of its /64.
pub const fn network(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(_) => ip,
        IpAddr::V6(ip) => IpAddr::V6(Ipv6Addr::from_bits(ip.to_bits() >> 64 << 64)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn allows_the_limit_within_any_window() {
        let attempts = Attempts::new(2, Duration::from_secs(60));
        let start = Instant::now();
        for (key, second, expected) in [
            ("a", 0, true),
            ("a", 30, true),
            ("a", 59, false),
            ("b", 59, true),
            ("a", 60, true),
            ("a", 89, false),
            ("a", 90, true),
        ] {
            let now = start + Duration::from_secs(second);
            let is_full = attempts.is_full(&key, now);
            assert_eq!(is_full, !expected, "{key} at {second} s, only asked");
            assert_eq!(attempts.allow(&key, now), expected, "{key} at {second} s");
        }
    }
}
