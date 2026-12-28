//! What limits have been used: running requests and the requests of the last minute.

use std::{
    collections::{HashMap, VecDeque},
    num::NonZeroU32,
    sync::Arc,
};

use jiff::{SignedDuration, Timestamp};
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{Denial, compile::Path, document::Qos};

const MINUTE: SignedDuration = SignedDuration::from_mins(1);

/// Shared by all clones. Keyed by block, so a recompiled policy goes on counting.
#[derive(Clone, Default)]
pub struct Counters(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    uses: HashMap<Key, Use>,
    /// When unused entries were last removed.
    swept: Timestamp,
}

/// The block that sets a limit and who shares it.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct Key {
    pub(crate) block: Uuid,
    pub(crate) scope: Scope,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Scope {
    User(i64),
    Group(i64),
}

#[derive(Default)]
struct Use {
    running: usize,
    /// Times of the admitted requests, oldest first.
    recent: VecDeque<Timestamp>,
}

/// An admitted request. Dropping it frees its running slot.
#[must_use = "dropping the permit ends the request"]
pub struct Permit {
    qos: Qos,
    _slot: Option<Slot>,
}

impl Permit {
    pub const fn qos(&self) -> Qos {
        self.qos
    }
}

struct Slot {
    counters: Counters,
    key: Key,
}

impl Drop for Slot {
    fn drop(&mut self) {
        if let Some(usage) = self.counters.0.lock().uses.get_mut(&self.key) {
            usage.running -= 1;
        }
    }
}

impl Counters {
    /// Checks the limits of `path` and counts the request, or counts nothing.
    pub(crate) fn take(&self, path: &Path, user: i64, now: Timestamp) -> Result<Permit, Denial> {
        let concurrency = path.concurrency.map(|cap| (path.key(cap, user), cap.max));
        let rpm = path.rpm.map(|cap| (path.key(cap, user), cap.max));
        {
            let mut inner = self.0.lock();
            inner.sweep(now);
            if let Some((key, max)) = concurrency
                && inner
                    .uses
                    .get(&key)
                    .is_some_and(|usage| usage.running >= max.get() as usize)
            {
                return Err(Denial::Concurrency);
            }
            if let Some((key, max)) = rpm {
                inner.uses.entry(key).or_default().count(max, now)?;
            }
            if let Some((key, _)) = concurrency {
                inner.uses.entry(key).or_default().running += 1;
            }
        }
        Ok(Permit {
            qos: path.qos,
            _slot: concurrency.map(|(key, _)| Slot {
                counters: self.clone(),
                key,
            }),
        })
    }

    pub(crate) fn running(&self, key: Key) -> usize {
        self.0
            .lock()
            .uses
            .get(&key)
            .map_or(0, |usage| usage.running)
    }

    /// Requests in the minute before `now`.
    pub(crate) fn recent(&self, key: Key, now: Timestamp) -> usize {
        self.0.lock().uses.get_mut(&key).map_or(0, |usage| {
            usage.forget_old(now);
            usage.recent.len()
        })
    }
}

impl Inner {
    /// Once a minute, removes the entries that count nothing.
    fn sweep(&mut self, now: Timestamp) {
        if now.duration_since(self.swept).abs() < MINUTE {
            return;
        }
        self.swept = now;
        self.uses.retain(|_, usage| {
            usage.forget_old(now);
            usage.running > 0 || !usage.recent.is_empty()
        });
    }
}

impl Use {
    fn count(&mut self, max: NonZeroU32, now: Timestamp) -> Result<(), Denial> {
        self.forget_old(now);
        // The request whose end of minute leaves room for one more; not the oldest if the limit
        // was lowered.
        let blocking = self
            .recent
            .len()
            .checked_sub(max.get() as usize)
            .and_then(|index| self.recent.get(index));
        if let Some(&blocking) = blocking {
            return Err(Denial::Rate {
                retry_in: (MINUTE - now.duration_since(blocking)).unsigned_abs(),
            });
        }
        // Callers read the clock before they get the lock, so `now` can be slightly old.
        let newest = self.recent.back().map_or(now, |&newest| newest.max(now));
        self.recent.push_back(newest);
        Ok(())
    }

    /// Times far ahead are left over from a clock that was set back; keeping them would lock the
    /// user out until the clock catches up.
    fn forget_old(&mut self, now: Timestamp) {
        while let Some(&oldest) = self.recent.front()
            && now.duration_since(oldest).abs() >= MINUTE
        {
            self.recent.pop_front();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        Compiled,
        compile::tests::{at, compile, direct, max},
        graph::tests::{ALICE, GPT},
    };

    fn entries(counters: &Counters) -> usize {
        counters.0.lock().uses.len()
    }

    fn admit(compiled: &Compiled, counters: &Counters, second: i64) -> Result<Permit, Denial> {
        compiled.admit(counters, 1, 100, at(second))
    }

    #[test]
    fn idle_entries_go_away() {
        let mut policy = direct(ALICE, GPT);
        policy.blocks[0].settings.concurrency = Some(max(5));
        policy.blocks[2].settings.rpm = Some(max(5));
        let limited = compile(vec![policy]);
        let unlimited = compile(vec![direct(ALICE, GPT)]);
        let counters = Counters::default();

        let running = admit(&limited, &counters, 0).expect("admitted");
        assert_eq!(entries(&counters), 2);
        drop(admit(&unlimited, &counters, 60));
        assert_eq!(entries(&counters), 1, "the running request is kept");
        drop(running);
        drop(admit(&unlimited, &counters, 120));
        assert_eq!(entries(&counters), 0);

        drop(admit(&limited, &counters, 170));
        drop(admit(&unlimited, &counters, 180));
        assert_eq!(entries(&counters), 1, "a request 10 s ago is kept");
    }

    #[test]
    fn a_clock_set_back_does_not_lock_users_out() {
        let mut policy = direct(ALICE, GPT);
        policy.blocks[0].settings.rpm = Some(max(1));
        let compiled = compile(vec![policy]);
        let counters = Counters::default();
        drop(admit(&compiled, &counters, 3600).expect("admitted"));
        drop(admit(&compiled, &counters, 0).expect("the later request is forgotten"));
        assert!(admit(&compiled, &counters, 1).is_err());
    }
}
