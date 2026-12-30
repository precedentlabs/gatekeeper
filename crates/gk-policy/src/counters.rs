//! What limits have been used: running requests, the requests of the last minute, and the money and
//! tokens of the calendar month.

use std::{
    collections::VecDeque,
    num::{NonZeroU32, NonZeroU64},
    ops::Range,
    sync::Arc,
};

use foldhash::HashMap;
use jiff::{SignedDuration, Timestamp, tz::TimeZone};
use parking_lot::Mutex;
use uuid::Uuid;

use crate::{
    Denial,
    compile::Path,
    document::Qos,
    month::{Month, Monthly, MonthlyKind, Spent, is_reached},
};

const MINUTE: SignedDuration = SignedDuration::from_mins(1);

/// How long after its month an entry is kept: longer than a clock is plausibly ahead, so that
/// setting it back begins no month again.
const MONTHS_KEPT: SignedDuration = SignedDuration::from_hours(400 * 24);

/// Shared by all clones. Keyed by block, so a recompiled policy goes on counting.
#[derive(Clone, Default)]
pub struct Counters(Arc<Mutex<Inner>>);

#[derive(Default)]
struct Inner {
    uses: HashMap<Counted, Use>,
    /// When unused entries were last removed.
    swept: Timestamp,
}

/// What has counters of its own.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Counted {
    /// The block that sets a limit and who shares it.
    Block { block: Uuid, scope: Scope },
    /// The assignment of a global provider, by the service's id of the provider: withdrawing and
    /// assigning again resets nothing.
    Assigned { provider: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Scope {
    User(i64),
    Group(i64),
}

impl Counted {
    /// Whether several users count toward it.
    pub const fn is_shared(self) -> bool {
        match self {
            Self::Block { scope, .. } => matches!(scope, Scope::Group(_)),
            Self::Assigned { .. } => true,
        }
    }
}

/// What a tenant may use of a global provider, all its users together. `None` is unlimited.
#[derive(Debug, Clone)]
pub struct Assigned {
    /// The service's id.
    pub provider: i64,
    pub rpm: Option<NonZeroU32>,
    pub concurrency: Option<NonZeroU32>,
    /// The budget in nano-USD.
    pub monthly: Monthly<Option<NonZeroU64>>,
    /// In which its months begin.
    pub zone: TimeZone,
    /// From how many percent of a monthly limit on to warn.
    pub warn_percent: u8,
}

/// A path's or an assignment's limits, each with what counts toward it.
pub(crate) struct Limits {
    pub(crate) concurrency: Option<(Counted, NonZeroU32)>,
    pub(crate) rpm: Option<(Counted, NonZeroU32)>,
    pub(crate) monthly: Monthly<Option<Charge>>,
    /// `None` for a path: its level is a setting of the tenant.
    warn_percent: Option<u8>,
}

/// Where a request's money or tokens are counted.
#[derive(Clone, Copy)]
pub(crate) struct Charge {
    pub(crate) of: Counted,
    month: Month,
    pub(crate) max: Option<NonZeroU64>,
}

impl Charge {
    /// The warning level and the limit, if `used` was below before and is not after.
    fn crossed(
        self,
        kind: MonthlyKind,
        warn_percent: u8,
        used: Range<u64>,
    ) -> impl Iterator<Item = Crossed> {
        let levels = [(warn_percent, false), (100, true)].into_iter();
        levels.filter_map(move |(percent, used_up)| {
            let limit = self.max?.get();
            let is_reached = |used| is_reached(used, limit, percent);
            (!is_reached(used.start) && is_reached(used.end)).then_some(Crossed {
                of: self.of,
                kind,
                used_up,
                limit,
                used: used.end,
                month: self.month,
            })
        })
    }
}

impl Path {
    pub(crate) fn limits(&self, user: i64, now: Timestamp) -> Limits {
        let scope = self.scope(user);
        let counted = |block| Counted::Block { block, scope };
        let mut month = None;
        Limits {
            concurrency: self.concurrency.map(|cap| (counted(cap.block), cap.max)),
            rpm: self.rpm.map(|cap| (counted(cap.block), cap.max)),
            monthly: self.monthly.map(|cap| {
                cap.map(|cap| Charge {
                    of: counted(cap.block),
                    month: *month.get_or_insert_with(|| Month::of(now, &self.zone)),
                    max: Some(cap.max),
                })
            }),
            warn_percent: None,
        }
    }
}

impl Assigned {
    /// The month is counted also without a limit, so that one set later covers all of it.
    pub(crate) fn limits(&self, now: Timestamp) -> Limits {
        let of = Counted::Assigned {
            provider: self.provider,
        };
        let month = Month::of(now, &self.zone);
        Limits {
            concurrency: self.concurrency.map(|max| (of, max)),
            rpm: self.rpm.map(|max| (of, max)),
            monthly: self.monthly.map(|max| Some(Charge { of, month, max })),
            warn_percent: Some(self.warn_percent),
        }
    }
}

#[derive(Default)]
struct Use {
    running: usize,
    /// Times of the admitted requests, oldest first.
    recent: VecDeque<Timestamp>,
    /// The latest month something was spent in, and how much.
    month: Month,
    spent: Spent,
}

/// An admitted request. Dropping it frees its running slots.
#[must_use = "dropping the permit ends the request"]
pub struct Permit {
    qos: Qos,
    counters: Counters,
    path: Limits,
    assigned: Option<Limits>,
}

/// A charge that reached the warning level or, if `used_up`, the limit. One that reaches both is
/// reported as both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Crossed {
    pub of: Counted,
    pub kind: MonthlyKind,
    pub used_up: bool,
    /// Nano-USD or tokens, like `used`.
    pub limit: u64,
    pub used: u64,
    /// Of the charge.
    pub month: Month,
}

impl Permit {
    pub const fn qos(&self) -> Qos {
        self.qos
    }

    /// Adds what the request has used to the month it was admitted in, and returns the limits that
    /// this brought to their warning level or used up. `warn_percent` is the level of policies.
    pub fn charge(&self, spent: Spent, warn_percent: u8) -> Vec<Crossed> {
        let mut inner = self.counters.0.lock();
        let mut crossed = Vec::new();
        let kinds = |limits| MonthlyKind::ALL.map(|kind| (limits, kind));
        for (limits, kind) in self.limits().flat_map(kinds) {
            if let Some(charge) = *limits.monthly.get(kind)
                && let usage = inner.uses.entry(charge.of).or_default()
                && let Some(used) = usage.add(charge.month, kind, *spent.get(kind))
            {
                let warn_percent = limits.warn_percent.unwrap_or(warn_percent);
                crossed.extend(charge.crossed(kind, warn_percent, used));
            }
        }
        drop(inner);
        crossed
    }

    /// Where what the path limits is counted; `None` if it is not limited.
    pub fn charges(&self) -> Monthly<Option<(Counted, Month)>> {
        let monthly = self.path.monthly;
        monthly.map(|charge| charge.map(|charge| (charge.of, charge.month)))
    }

    /// The path's limits, then the assignment's.
    fn limits(&self) -> impl Iterator<Item = &Limits> {
        [Some(&self.path), self.assigned.as_ref()]
            .into_iter()
            .flatten()
    }
}

impl Drop for Permit {
    fn drop(&mut self) {
        for limits in self.limits() {
            if let Some((of, _)) = limits.concurrency
                && let Some(usage) = self.counters.0.lock().uses.get_mut(&of)
            {
                usage.running -= 1;
            }
        }
    }
}

impl Counters {
    /// Checks the limits of `path`, then those of `assigned`, and counts the request on both or on
    /// neither. The outer error is a refusal by the path, the inner one by the assignment.
    pub(crate) fn take(
        &self,
        path: &Path,
        user: i64,
        assigned: Option<&Assigned>,
        now: Timestamp,
    ) -> Result<Result<Permit, Denial>, Denial> {
        let mut own = path.limits(user, now);
        let mut assignment = assigned.map(|assigned| (assigned.limits(now), &assigned.zone));
        {
            let mut inner = self.0.lock();
            inner.sweep(now);
            inner.check(&mut own, &path.zone, now)?;
            if let Some((limits, zone)) = &mut assignment
                && let Err(denial) = inner.check(limits, zone, now)
            {
                return Ok(Err(denial));
            }
            inner.count(&own, now);
            if let Some((limits, _)) = &assignment {
                inner.count(limits, now);
            }
        }
        Ok(Ok(Permit {
            qos: path.qos,
            counters: self.clone(),
            path: own,
            assigned: assignment.map(|(limits, _)| limits),
        }))
    }

    /// Sets what was spent in `month`, as stored before a restart. Of several months the latest
    /// counts.
    pub fn restore(&self, of: Counted, month: Month, spent: Spent) {
        let mut inner = self.0.lock();
        let usage = inner.uses.entry(of).or_default();
        if month >= usage.month {
            (usage.month, usage.spent) = (month, spent);
        }
        drop(inner);
    }

    /// The month that a request with this charge counts in, and what was spent in it.
    pub(crate) fn spent(&self, charge: Charge) -> (Month, Spent) {
        self.0.lock().uses.get(&charge.of).map_or_else(
            || (charge.month, Spent::default()),
            |usage| usage.spent_in(charge.month),
        )
    }

    pub(crate) fn running(&self, of: Counted) -> usize {
        self.0.lock().uses.get(&of).map_or(0, |usage| usage.running)
    }

    /// Requests in the minute before `now`.
    pub(crate) fn recent(&self, of: Counted, now: Timestamp) -> usize {
        self.0.lock().uses.get_mut(&of).map_or(0, |usage| {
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
        // Older months are over in every timezone, by far more than a clock is wrong.
        let oldest = now.saturating_sub(MONTHS_KEPT).unwrap_or(now);
        let oldest = Month::of(oldest, &TimeZone::UTC);
        self.uses.retain(|_, usage| {
            usage.forget_old(now);
            usage.running > 0 || !usage.recent.is_empty() || usage.month >= oldest
        });
    }

    /// Whether `limits` let one more request through. Also sets the months it will count in.
    fn check(
        &mut self,
        limits: &mut Limits,
        zone: &TimeZone,
        now: Timestamp,
    ) -> Result<(), Denial> {
        if let Some((of, max)) = limits.concurrency
            && self
                .uses
                .get(&of)
                .is_some_and(|usage| usage.running >= max.get() as usize)
        {
            return Err(Denial::Concurrency);
        }
        for kind in MonthlyKind::ALL {
            let Some(charge) = limits.monthly.get_mut(kind) else {
                continue;
            };
            let Some(usage) = self.uses.get(&charge.of) else {
                continue;
            };
            let (month, spent) = usage.spent_in(charge.month);
            charge.month = month;
            if charge.max.is_some_and(|max| *spent.get(kind) >= max.get()) {
                return Err(Denial::Monthly {
                    kind,
                    resets: month.end(zone),
                    by_assignment: matches!(charge.of, Counted::Assigned { .. }),
                });
            }
        }
        if let Some((of, max)) = limits.rpm
            && let Some(usage) = self.uses.get_mut(&of)
        {
            usage.check_rate(max, now)?;
        }
        Ok(())
    }

    /// Money and tokens are not known yet: [`Permit::charge`] counts them.
    fn count(&mut self, limits: &Limits, now: Timestamp) {
        if let Some((of, _)) = limits.concurrency {
            self.uses.entry(of).or_default().running += 1;
        }
        if let Some((of, _)) = limits.rpm {
            self.uses.entry(of).or_default().push(now);
        }
    }
}

impl Use {
    fn check_rate(&mut self, max: NonZeroU32, now: Timestamp) -> Result<(), Denial> {
        self.forget_old(now);
        // The request whose end of minute leaves room for one more; not the oldest if the limit
        // was lowered.
        let blocking = self
            .recent
            .len()
            .checked_sub(max.get() as usize)
            .and_then(|index| self.recent.get(index));
        blocking.map_or(Ok(()), |&blocking| {
            Err(Denial::Rate {
                retry_in: (MINUTE - now.duration_since(blocking)).unsigned_abs(),
            })
        })
    }

    /// Callers read the clock before they get the lock, so `now` can be slightly old.
    fn push(&mut self, now: Timestamp) {
        let newest = self.recent.back().map_or(now, |&newest| newest.max(now));
        self.recent.push_back(newest);
    }

    /// The month that counts when the calendar says `month`, and what was spent in it. After a
    /// later one was counted, a clock that is set back does not begin it again.
    fn spent_in(&self, month: Month) -> (Month, Spent) {
        if self.month < month {
            (month, Spent::default())
        } else {
            (self.month, self.spent)
        }
    }

    /// What was used before and after, or `None` if a later month has begun here.
    fn add(&mut self, month: Month, kind: MonthlyKind, amount: u64) -> Option<Range<u64>> {
        if month < self.month {
            return None;
        }
        (self.month, self.spent) = self.spent_in(month);
        let used = self.spent.get_mut(kind);
        let before = *used;
        *used = before.saturating_add(amount);
        Some(before..*used)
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
pub mod tests {
    use std::{sync::Barrier, thread};

    use super::*;
    use crate::{
        Compiled, Engine, PolicySet,
        compile::tests::{OPS, at, compile, direct, max, monthly_max, placed},
        document::{BlockSettings, Counting, Limit, Policy},
        graph::tests::{ALICE, GPT, GPT_MINI, OPENAI, TEAM, policy},
    };

    const FIRST: i64 = 100;
    const MINI: i64 = 101;
    const ASSIGNED: Counted = Counted::Assigned { provider: 7 };
    const ALONE: Scope = Scope::User(1);
    const JANUARY: Month = Month {
        year: 2027,
        month: 1,
    };

    /// Of provider 7, warning at 50 percent, with months in UTC.
    pub fn assigned_without_limits() -> Assigned {
        Assigned {
            provider: 7,
            rpm: None,
            concurrency: None,
            monthly: Monthly::default(),
            zone: TimeZone::UTC,
            warn_percent: 50,
        }
    }

    fn entries(counters: &Counters) -> usize {
        counters.0.lock().uses.len()
    }

    fn admit(compiled: &Compiled, counters: &Counters, second: i64) -> Result<Permit, Denial> {
        compiled.admit(counters, 1, FIRST, None, at(second))
    }

    fn time(text: &str) -> Timestamp {
        text.parse().expect("a valid time")
    }

    pub const fn spent(budget: u64, tokens_in: u64, tokens_out: u64) -> Spent {
        Monthly {
            budget,
            tokens_in,
            tokens_out,
        }
    }

    /// The first of a month at midnight in `resets`.
    fn used_up(kind: MonthlyKind, resets: &str, by_assignment: bool) -> Denial {
        Denial::Monthly {
            kind,
            resets: resets.parse().expect("a valid time"),
            by_assignment,
        }
    }

    /// Alice may use `GPT` with at most `limit` output tokens a month.
    fn tokens_out(limit: u64) -> Policy {
        let mut policy = direct(ALICE, GPT);
        policy.blocks[0].settings.tokens_out = monthly_max(limit);
        policy
    }

    const fn block(id: u128, scope: Scope) -> Counted {
        Counted::Block {
            block: Uuid::from_u128(id),
            scope,
        }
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

        let monthly = admit(&compile(vec![tokens_out(5)]), &counters, 300).expect("admitted");
        monthly.charge(spent(0, 0, 1), 80);
        // Kept for 400 days after its month, should the clock be ahead.
        for (now, expected) in [("2028-03-06T23:59:00Z", 1), ("2028-03-07T00:01:00Z", 0)] {
            drop(unlimited.admit(&counters, 1, FIRST, None, time(now)));
            assert_eq!(entries(&counters), expected, "{now}");
        }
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

    type MonthlyLimit = Option<Limit<NonZeroU64>>;

    /// A kind, how to set its limit, and the unit of a setting in what is counted.
    type Kind = (
        MonthlyKind,
        fn(&mut BlockSettings) -> &mut MonthlyLimit,
        u64,
    );

    const KINDS: [Kind; 3] = [
        (MonthlyKind::Budget, |s| &mut s.budget, 1000),
        (MonthlyKind::TokensIn, |s| &mut s.tokens_in, 1),
        (MonthlyKind::TokensOut, |s| &mut s.tokens_out, 1),
    ];

    /// What counts a kind and up to which limit, given those of subject, provider and model. The
    /// other kinds are limited by the subject.
    fn nearest((kind, set, _): Kind, limits: [MonthlyLimit; 3]) -> Option<(Counted, u64)> {
        let mut policy = direct(ALICE, GPT);
        for (_, set_other, _) in KINDS.into_iter().filter(|&(other, ..)| other != kind) {
            *set_other(&mut policy.blocks[0].settings) = monthly_max(1);
        }
        for (block, limit) in policy.blocks.iter_mut().zip(limits) {
            *set(&mut block.settings) = limit;
        }
        let compiled = compile(vec![policy]);
        let counters = Counters::default();
        let permit = admit(&compiled, &counters, 0).expect("nothing is used");
        let mut one = Spent::default();
        *one.get_mut(kind) = 1;
        permit.charge(one, 80);

        let access = compiled.describe(&counters, 1, at(0));
        let mut uses = access[0].paths[0].monthly.iter();
        let found = uses.find(|usage| usage.kind == kind);
        let charge = *permit.charges().get(kind);
        assert_eq!(charge, found.map(|usage| (usage.of, JANUARY)));
        assert!(found.is_none_or(|usage| usage.used == 1), "{found:?}");
        found.map(|usage| (usage.of, usage.limit))
    }

    #[test]
    fn the_nearest_monthly_limit_applies_for_each_kind() {
        let [five, seven, nine] = [5, 7, 9].map(monthly_max);
        let unlimited = Some(Limit::Unlimited);
        // (limits of subject, provider and model, the block that counts and its limit)
        let cases = [
            ([None, None, None], None),
            ([five, None, None], Some((0, 5))),
            ([five, seven, None], Some((1, 7))),
            ([five, seven, nine], Some((2, 9))),
            ([five, unlimited, None], None),
            ([five, unlimited, nine], Some((2, 9))),
        ];
        for kind in KINDS {
            for (limits, expected) in cases {
                let expected = expected.map(|(id, limit)| (block(id, ALONE), limit * kind.2));
                assert_eq!(nearest(kind, limits), expected, "{:?} {limits:?}", kind.0);
            }
        }
    }

    #[test]
    fn a_kind_counts_only_on_the_block_that_limits_it() {
        // Both models share the provider's input tokens; GPT has a limit of its own.
        let mut policy = policy(&[ALICE, OPENAI, GPT, GPT_MINI], &[(0, 1), (1, 2), (1, 3)]);
        policy.blocks[1].settings.budget = monthly_max(1000);
        policy.blocks[1].settings.tokens_in = monthly_max(10);
        policy.blocks[2].settings.tokens_in = monthly_max(100);
        let compiled = compile(vec![policy]);
        let counters = Counters::default();
        let ask = |model| {
            let permit = compiled.admit(&counters, 1, model, None, at(0))?;
            permit.charge(spent(1, 10, 0), 80);
            Ok(())
        };
        assert_eq!(ask(FIRST), Ok(()));
        assert_eq!(
            ask(MINI),
            Ok(()),
            "the tokens of GPT are not the provider's"
        );
        let resets = "2027-02-01T00:00[UTC]";
        assert_eq!(
            ask(MINI),
            Err(used_up(MonthlyKind::TokensIn, resets, false))
        );
        assert_eq!(ask(FIRST), Ok(()));
    }

    /// The limits of a path and an assignment, in the order they are checked: running, monthly and
    /// rate, for each. One request that has spent 10 uses up those from `first` on.
    fn limited_from(first: usize) -> (Compiled, Assigned) {
        let requests = |check| NonZeroU32::new(if check < first { 9 } else { 1 });
        let tokens = |check| NonZeroU64::new(if check < first { 11 } else { 10 });
        let mut policy = direct(ALICE, GPT);
        let settings = &mut policy.blocks[0].settings;
        settings.concurrency = requests(0).map(Limit::Max);
        settings.tokens_out = tokens(1).map(Limit::Max);
        settings.rpm = requests(2).map(Limit::Max);
        let assigned = Assigned {
            concurrency: requests(3),
            monthly: Monthly {
                tokens_out: tokens(4),
                ..Monthly::default()
            },
            rpm: requests(5),
            ..assigned_without_limits()
        };
        (compile(vec![policy]), assigned)
    }

    /// Running requests, those of the last minute, and what was spent.
    fn counts(counters: &Counters, of: Counted) -> (usize, usize, Spent) {
        let charge = Charge {
            of,
            month: JANUARY,
            max: None,
        };
        let (_, spent) = counters.spent(charge);
        (counters.running(of), counters.recent(of, at(0)), spent)
    }

    #[test]
    fn everything_is_checked_in_order_before_anything_is_counted() {
        let monthly = |by_assignment| {
            let resets = "2027-02-01T00:00[UTC]";
            Some(used_up(MonthlyKind::TokensOut, resets, by_assignment))
        };
        let running = Some(Denial::Concurrency);
        let rate = Some(Denial::Rate {
            retry_in: MINUTE.unsigned_abs(),
        });
        // (whether there is an assignment, the first limit that is used up, the refusal)
        for (is_assigned, first, denial) in [
            (false, 0, running.clone()),
            (false, 1, monthly(false)),
            (false, 2, rate.clone()),
            (false, 3, None),
            (true, 0, running.clone()),
            (true, 1, monthly(false)),
            (true, 2, rate.clone()),
            (true, 3, running),
            (true, 4, monthly(true)),
            (true, 5, rate),
            (true, 6, None),
        ] {
            let case = format!("assignment {is_assigned}, used up from {first} on");
            let counters = Counters::default();
            let (compiled, assigned) = limited_from(6);
            let running = compiled.admit(&counters, 1, FIRST, Some(&assigned), at(0));
            let running = running.expect("nothing is used");
            running.charge(spent(10, 10, 10), 80);
            let counted = || [block(0, ALONE), ASSIGNED].map(|of| counts(&counters, of));
            let one = (1, 1, spent(0, 0, 10));
            let ten_each = (1, 1, spent(10, 10, 10));
            assert_eq!(counted(), [one, ten_each], "{case}");

            let (compiled, assigned) = limited_from(first);
            let assigned = is_assigned.then_some(&assigned);
            let asked = compiled.admit(&counters, 1, FIRST, assigned, at(0));
            let more = usize::from(denial.is_none());
            let more_assigned = if is_assigned { more } else { 0 };
            let expected = [(one, more), (ten_each, more_assigned)]
                .map(|((running, recent, spent), more)| (running + more, recent + more, spent));
            assert_eq!(counted(), expected, "{case}");
            assert_eq!(asked.err(), denial, "{case}");
            drop(running);
            assert_eq!(counted().map(|(running, ..)| running), [0, 0], "{case}");
        }
    }

    #[test]
    fn a_refusal_by_the_assignment_ends_the_search() {
        let mut second = placed(direct(OPS, GPT), 1, 10);
        second.blocks[0].settings.concurrency = Some(max(1));
        let compiled = compile(vec![direct(TEAM, GPT), second.clone()]);
        let counters = Counters::default();
        let _running = compile(vec![second]).admit(&counters, 1, FIRST, None, at(0));
        let assigned = Assigned {
            monthly: Monthly {
                budget: NonZeroU64::new(5),
                ..Monthly::default()
            },
            ..assigned_without_limits()
        };
        counters.restore(ASSIGNED, JANUARY, spent(5, 0, 0));
        // The second path would refuse with a shorter wait.
        assert_eq!(
            compiled
                .admit(&counters, 1, FIRST, Some(&assigned), at(0))
                .map(drop),
            Err(used_up(MonthlyKind::Budget, "2027-02-01T00:00[UTC]", true))
        );
    }

    #[test]
    fn a_group_spends_per_member_or_together() {
        for (counting, scope, is_admitted) in [
            (Counting::Shared, Scope::Group(1), false),
            (Counting::PerMember, ALONE, true),
        ] {
            let mut policy = direct(TEAM, GPT);
            policy.blocks[0].settings.counting = counting;
            policy.blocks[1].settings.tokens_out = monthly_max(10);
            let compiled = compile(vec![policy]);
            let counters = Counters::default();
            let permit = admit(&compiled, &counters, 0).expect("nothing is used");
            let crossed = permit.charge(spent(0, 0, 10), 80);
            assert_eq!(crossed[0].of, block(1, scope));
            assert!(admit(&compiled, &counters, 0).is_err(), "{counting:?}");
            let other = compiled.admit(&counters, 2, FIRST, None, at(0));
            assert_eq!(other.is_ok(), is_admitted, "{counting:?}");
        }
    }

    #[test]
    fn a_month_begins_at_midnight_of_the_policy_or_assignment() {
        const LAST: &str = "2027-01-31T22:59:59.999999999Z";
        const BERLIN: &str = "2027-01-31T23:00:00Z";
        const LAST_UTC: &str = "2027-01-31T23:59:59.999999999Z";
        const UTC: &str = "2027-02-01T00:00:00Z";
        let mut policy = tokens_out(10);
        "Europe/Berlin".clone_into(&mut policy.timezone);
        let limited = compile(vec![policy]);
        let unlimited = compile(vec![direct(ALICE, GPT)]);
        let assigned = Assigned {
            monthly: Monthly {
                tokens_out: NonZeroU64::new(10),
                ..Monthly::default()
            },
            warn_percent: 95,
            ..assigned_without_limits()
        };
        let kind = MonthlyKind::TokensOut;
        let own = used_up(kind, "2027-02-01T00:00[Europe/Berlin]", false);
        let theirs = used_up(kind, "2027-02-01T00:00[UTC]", true);
        for (compiled, assigned, last, next, denial) in [
            (&limited, None, LAST, BERLIN, own),
            (&unlimited, Some(&assigned), LAST_UTC, UTC, theirs),
        ] {
            let counters = Counters::default();
            let ask = |now| compiled.admit(&counters, 1, FIRST, assigned, time(now));
            let [first, late, too_late] = [(); 3].map(|()| ask(last).expect("nothing is used"));
            assert_eq!(first.charge(spent(0, 0, 9), 95).len(), 0);
            let february = ask(next).expect("a new month");
            // Its month is over, and no request of the next one was charged so far.
            let crossed = late.charge(spent(0, 0, 1), 95);
            assert_eq!(
                crossed.last().map(|c| (c.used_up, c.used)),
                Some((true, 10))
            );
            assert_eq!(ask(last).map(drop), Err(denial));
            assert_eq!(ask(next).map(drop), Ok(()));

            assert_eq!(february.charge(spent(0, 0, 9), 95).len(), 0);
            assert_eq!(too_late.charge(spent(0, 0, 9), 95), []);
            assert_eq!(ask(next).map(drop), Ok(()), "only 9 were used in February");
            if assigned.is_none() {
                let months = [&too_late, &february].map(|permit| permit.charges().tokens_out);
                let months = months.map(|charge| charge.expect("limited").1.to_string());
                assert_eq!(months, ["2027-01", "2027-02"]);
            }
        }
    }

    #[test]
    fn limits_hold_in_a_policy_whose_timezone_is_gone() {
        let mut policy = tokens_out(1);
        "Mars/Olympus".clone_into(&mut policy.timezone);
        // `compile` would refuse it.
        let compiled = Engine::compile(&PolicySet {
            policies: vec![policy],
            published: HashMap::from_iter([(FIRST, 10)]),
            ..PolicySet::default()
        });
        let counters = Counters::default();
        let permit = admit(&compiled, &counters, 0).expect("nothing is used");
        permit.charge(spent(0, 0, 1), 80);
        let resets = "2027-02-01T00:00[UTC]";
        assert_eq!(
            admit(&compiled, &counters, 0).map(drop),
            Err(used_up(MonthlyKind::TokensOut, resets, false))
        );
    }

    #[test]
    fn a_used_up_month_opens_by_a_raise_but_not_by_the_clock_or_the_timezone() {
        let compiled = |limit, zone: &str| {
            let mut policy = tokens_out(limit);
            zone.clone_into(&mut policy.timezone);
            compile(vec![policy])
        };
        let counters = Counters::default();
        let ask = |limit, zone, now| {
            let permit = compiled(limit, zone).admit(&counters, 1, FIRST, None, time(now))?;
            Ok::<_, Denial>(permit)
        };
        let february = "2027-02-01T00:00:00Z";
        let permit = ask(10, "UTC", february).expect("nothing is used");
        permit.charge(spent(0, 0, 10), 80);
        for (case, limit, zone, now, resets) in [
            ("same", 10, "UTC", february, Some("2027-03-01T00:00[UTC]")),
            (
                "clock set back",
                10,
                "UTC",
                "2027-01-15T00:00:00Z",
                Some("2027-03-01T00:00[UTC]"),
            ),
            (
                "zone ahead",
                10,
                "Asia/Tokyo",
                february,
                Some("2027-03-01T00:00[Asia/Tokyo]"),
            ),
            (
                "still January in the new zone",
                10,
                "America/New_York",
                february,
                Some("2027-03-01T00:00[America/New_York]"),
            ),
            ("clock far ahead", 10, "UTC", "2027-04-01T00:00:00Z", None),
            (
                "and set back",
                10,
                "UTC",
                february,
                Some("2027-03-01T00:00[UTC]"),
            ),
            ("raised", 11, "UTC", february, None),
        ] {
            let expected = resets.map_or(Ok(()), |resets| {
                Err(used_up(MonthlyKind::TokensOut, resets, false))
            });
            assert_eq!(ask(limit, zone, now).map(drop), expected, "{case}");
        }
        // What is spent while the clock is wrong counts in the month that has begun.
        let permit = ask(20, "UTC", "2027-01-15T00:00:00Z").expect("raised");
        permit.charge(spent(0, 0, 10), 80);
        let charged = permit.charges().tokens_out.expect("limited").1;
        assert_eq!(charged.to_string(), "2027-02");
        assert!(ask(20, "UTC", february).is_err());
    }

    /// What was reached, whether that is the limit, and what is used.
    type Reached = (Counted, bool, u64);

    #[test]
    fn warning_level_and_limit_are_reported_when_they_are_crossed() {
        let compiled = compile(vec![tokens_out(10)]);
        let assigned = Assigned {
            monthly: Monthly {
                tokens_out: NonZeroU64::new(20),
                ..Monthly::default()
            },
            ..assigned_without_limits()
        };
        let counters = Counters::default();
        let permits = [(); 7].map(|()| {
            let permit = compiled.admit(&counters, 1, FIRST, Some(&assigned), at(0));
            permit.expect("nothing is used")
        });
        let policy = block(0, ALONE);
        // The policy warns at 8 of 10, the assignment at 10 of 20.
        let steps: [(u64, &[Reached]); 7] = [
            (7, &[]),
            (1, &[(policy, false, 8)]),
            (0, &[]),
            (2, &[(policy, true, 10), (ASSIGNED, false, 10)]),
            (9, &[]),
            (5, &[(ASSIGNED, true, 24)]),
            (1, &[]),
        ];
        for (step, (permit, (tokens, expected))) in permits.iter().zip(steps).enumerate() {
            let crossed = permit.charge(spent(3, 3, tokens), 80);
            let expected: Vec<Crossed> = expected
                .iter()
                .map(|&(of, used_up, used)| Crossed {
                    of,
                    kind: MonthlyKind::TokensOut,
                    used_up,
                    limit: if of == policy { 10 } else { 20 },
                    used,
                    month: JANUARY,
                })
                .collect();
            assert_eq!(crossed, expected, "step {step}");
        }

        // One charge can reach both.
        let permit = admit(&compiled, &Counters::default(), 0).expect("nothing is used");
        let crossed = permit.charge(spent(0, 0, 10), 80);
        assert_eq!(
            crossed.iter().map(|c| c.used_up).collect::<Vec<_>>(),
            [false, true]
        );
    }

    #[test]
    fn an_assignment_counts_everyone_also_without_a_limit() {
        let compiled = compile(vec![direct(TEAM, GPT)]);
        let counters = Counters::default();
        let unlimited = assigned_without_limits();
        for user in [1, 2] {
            let permit = compiled.admit(&counters, user, FIRST, Some(&unlimited), at(0));
            let permit = permit.expect("unlimited");
            assert_eq!(permit.charge(spent(3, 0, 0), 80), []);
            let charges = permit.charges();
            assert_eq!(charges, Monthly::default(), "the policy limits nothing");
        }
        for (budget, is_admitted) in [(6, false), (7, true)] {
            let limited = Assigned {
                monthly: Monthly {
                    budget: NonZeroU64::new(budget),
                    ..Monthly::default()
                },
                ..assigned_without_limits()
            };
            let asked = compiled.admit(&counters, 1, FIRST, Some(&limited), at(0));
            assert_eq!(asked.is_ok(), is_admitted, "{budget}");
        }
    }

    #[test]
    fn a_restored_month_goes_on() {
        let policy = block(0, ALONE);
        let compiled = compile(vec![tokens_out(10)]);
        let [december, january] =
            [(2026, 12), (2027, 1)].map(|(year, month)| Month { year, month });
        let (old, current) = ((december, spent(0, 0, 50)), (january, spent(0, 0, 9)));
        for months in [[old, current], [current, old]] {
            let counters = Counters::default();
            for (month, spent) in months {
                counters.restore(policy, month, spent);
            }
            let permit = admit(&compiled, &counters, 0).expect("9 of 10 are used");
            let crossed = permit.charge(spent(0, 0, 1), 80);
            assert_eq!(
                crossed.len(),
                1,
                "the level was reached before: {crossed:?}"
            );
            assert!(admit(&compiled, &counters, 0).is_err(), "{months:?}");
        }
        let counters = Counters::default();
        counters.restore(policy, december, spent(0, 0, 50));
        assert!(admit(&compiled, &counters, 0).is_ok(), "December is over");
    }

    #[test]
    fn a_model_without_a_price_is_stopped_by_its_tokens() {
        let mut policy = tokens_out(10);
        policy.blocks[0].settings.budget = monthly_max(1);
        let compiled = compile(vec![policy]);
        let counters = Counters::default();
        for tokens in [9, 5] {
            let permit = admit(&compiled, &counters, 0).expect("below the limit");
            permit.charge(spent(0, 1000, tokens), 80);
        }
        let resets = "2027-02-01T00:00[UTC]";
        assert_eq!(
            admit(&compiled, &counters, 0).map(drop),
            Err(used_up(MonthlyKind::TokensOut, resets, false))
        );
    }

    #[test]
    fn only_one_of_two_threads_uses_up_the_month() {
        let compiled = compile(vec![tokens_out(2)]);
        for _ in 0..200 {
            let counters = Counters::default();
            let barrier = Barrier::new(2);
            let last = || {
                let permit = admit(&compiled, &counters, 0).expect("nothing is used");
                barrier.wait();
                permit.charge(spent(0, 0, 1), 100)
            };
            let crossed = thread::scope(|scope| {
                [scope.spawn(last), scope.spawn(last)]
                    .map(|thread| thread.join().expect("no panic"))
            });
            // The level is the limit here, so the one that crosses them reports both.
            assert_eq!(crossed.iter().map(Vec::len).max(), Some(2));
            assert_eq!(crossed.iter().map(Vec::len).min(), Some(0));
            assert!(admit(&compiled, &counters, 0).is_err());
        }
    }
}
