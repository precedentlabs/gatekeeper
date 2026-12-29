//! What a user may use and how much of it is used up, for people to read.

use jiff::{Timestamp, ZonedDateTime};
use serde::Serialize;
use uuid::Uuid;

use crate::{
    compile::{Compiled, Path},
    counters::{Counted, Counters},
    document::Qos,
    month::{Month, MonthlyKind},
    window::Schedule,
};

/// A model and the paths to it in the order they are tried; there is at least one.
#[derive(Debug)]
pub struct ModelAccess<'a> {
    pub model: i64,
    pub paths: Vec<PathAccess<'a>>,
}

#[derive(Debug)]
pub struct PathAccess<'a> {
    /// Name of the policy.
    pub policy: &'a str,
    /// The block that grants the model: its model block, or the provider block with `all_models`.
    pub block: Uuid,
    pub via: Via,
    /// Requests per minute; `None` is unlimited.
    pub rpm: Option<LimitUse>,
    /// Requests running at once; `None` is unlimited.
    pub concurrency: Option<LimitUse>,
    /// What limits a calendar month; a kind that is missing is unlimited.
    pub monthly: Vec<MonthlyUse>,
    /// `None` is always open.
    pub schedule: Option<&'a Schedule>,
    pub qos: Qos,
    pub open_now: bool,
    /// The next opening while closed; `None` if there is none.
    pub opens: Option<ZonedDateTime>,
}

/// Whether the user is named by the policy or is in a group that is. Ordered: a user's own paths
/// come first.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Via {
    User,
    Group,
}

/// `used` can exceed a limit that was lowered.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct LimitUse {
    pub limit: u32,
    pub used: usize,
}

/// The month's use of what `of` counts, in nano-USD for the budget, else in tokens.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MonthlyUse {
    pub of: Counted,
    pub kind: MonthlyKind,
    pub limit: u64,
    pub used: u64,
    pub month: Month,
    /// When the next month begins.
    pub resets: ZonedDateTime,
}

impl Compiled {
    /// Every model the user has a path to, by ascending id.
    pub fn describe(&self, counters: &Counters, user: i64, now: Timestamp) -> Vec<ModelAccess<'_>> {
        self.model_paths(user)
            .map(|(model, paths)| ModelAccess {
                model,
                paths: paths
                    .iter()
                    .map(|path| path.describe(counters, user, now))
                    .collect(),
            })
            .collect()
    }
}

impl Path {
    fn describe(&self, counters: &Counters, user: i64, now: Timestamp) -> PathAccess<'_> {
        let schedule = self.schedule.as_deref();
        let open = schedule.map_or(Ok(()), |schedule| schedule.check_open(now));
        let limits = self.limits(user, now);
        let monthly = MonthlyKind::ALL.into_iter().filter_map(|kind| {
            let charge = (*limits.monthly.get(kind))?;
            let (month, spent) = counters.spent(charge);
            Some(MonthlyUse {
                of: charge.of,
                kind,
                limit: charge.max?.get(),
                used: *spent.get(kind),
                month,
                resets: month.end(&self.zone),
            })
        });
        PathAccess {
            policy: &self.policy,
            block: self.granted_by,
            via: self.via,
            rpm: limits.rpm.map(|(of, max)| LimitUse {
                limit: max.get(),
                used: counters.recent(of, now),
            }),
            concurrency: limits.concurrency.map(|(of, max)| LimitUse {
                limit: max.get(),
                used: counters.running(of),
            }),
            monthly: monthly.collect(),
            schedule,
            qos: self.qos,
            open_now: open.is_ok(),
            opens: open.err().flatten(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        compile::tests::{OPS, at, compile, direct, max, monthly_max, placed},
        counters::tests::spent,
        document::{Limit, Window, Windows},
        graph::tests::{ALICE, GPT, GPT_MINI, OPENAI, TEAM, policy},
    };

    /// One line per path; `at(0)` is Monday, 12:00 UTC.
    fn lines(access: &[ModelAccess<'_>]) -> Vec<String> {
        let usage = |usage: Option<LimitUse>| {
            usage.map_or_else(|| "-".to_owned(), |u| format!("{}/{}", u.used, u.limit))
        };
        let month = |m: &MonthlyUse| {
            let of = match m.of {
                Counted::Block { block, scope } => format!("{} {scope:?}", block.as_u128()),
                Counted::Assigned { .. } => "assignment".to_owned(),
            };
            format!(
                "{:?} {}/{} of {of} until {}",
                m.kind,
                m.used,
                m.limit,
                m.resets.date()
            )
        };
        let line = |model: i64, path: &PathAccess<'_>| {
            format!(
                "{model} {} {} {:?} rpm {} running {} month {:?} {:?} windows {} open {} opens {}",
                path.policy,
                path.block.as_u128(),
                path.via,
                usage(path.rpm),
                usage(path.concurrency),
                path.monthly.iter().map(month).collect::<Vec<_>>(),
                path.qos,
                path.schedule.map_or_else(
                    || "-".to_owned(),
                    |s| format!("{} {}", s.windows.len(), s.timezone)
                ),
                path.open_now,
                path.opens
                    .as_ref()
                    .map_or_else(|| "-".to_owned(), ToString::to_string),
            )
        };
        access
            .iter()
            .flat_map(|access| {
                access
                    .paths
                    .iter()
                    .map(move |path| line(access.model, path))
            })
            .collect()
    }

    #[test]
    fn every_path_shows_limits_use_and_opening() {
        let evening: Vec<Window> =
            serde_json::from_str(r#"[{"days":["mon"],"from":"20:00","to":"22:00"}]"#)
                .expect("valid windows");
        // GPT through its block, GPT_MINI through `all_models`.
        let mut team = policy(&[TEAM, OPENAI, GPT], &[(0, 1), (1, 2)]);
        "team".clone_into(&mut team.name);
        team.blocks[0].settings.rpm = Some(max(60));
        team.blocks[1].settings.all_models = true;
        team.blocks[1].settings.concurrency = Some(max(4));
        team.blocks[2].settings.rpm = Some(max(10));
        team.blocks[2].settings.budget = monthly_max(5);
        team.blocks[1].settings.tokens_out = monthly_max(70);
        team.blocks[2].settings.qos = Some(Qos::High);
        let mut ops = placed(direct(OPS, GPT), 1, 10);
        "ops".clone_into(&mut ops.name);
        "Europe/Berlin".clone_into(&mut ops.timezone);
        ops.blocks[0].settings.rpm = Some(Limit::Unlimited);
        ops.blocks[0].settings.windows = Some(Windows::Only(evening));
        // An own path replaces both for GPT_MINI only.
        let mut own = placed(direct(ALICE, GPT_MINI), 2, 20);
        "own".clone_into(&mut own.name);
        own.blocks[0].settings.qos = Some(Qos::Low);

        let compiled = compile(vec![team, ops, own]);
        let counters = Counters::default();
        let first = compiled
            .admit(&counters, 1, 100, None, at(-30))
            .expect("open");
        let _second = compiled
            .admit(&counters, 1, 100, None, at(0))
            .expect("open");
        first.charge(spent(1200, 9, 20), 80);
        drop(first);

        let month = |user: i64, spent: u64, tokens: u64| {
            format!(
                "[\"Budget {spent}/5000 of 2 User({user}) until 2027-02-01\", \
                 \"TokensOut {tokens}/70 of 1 User({user}) until 2027-02-01\"]"
            )
        };
        let gpt = |rpm: &str, running: &str, month: &str| {
            [
                format!(
                    "100 team 2 Group rpm {rpm} running {running} month {month} High \
                     windows - open true opens -"
                ),
                "100 ops 12 Group rpm - running - month [] Normal windows 1 Europe/Berlin \
                 open false opens 2027-01-04T20:00:00+01:00[Europe/Berlin]"
                    .to_owned(),
            ]
        };
        let mini_own =
            "101 own 22 User rpm - running - month [] Low windows - open true opens -".to_owned();
        let mini_team = "101 team 1 Group rpm 0/60 running 0/4 \
                         month [\"TokensOut 0/70 of 1 User(2) until 2027-02-01\"] \
                         Normal windows - open true opens -"
            .to_owned();

        let alice = |second| lines(&compiled.describe(&counters, 1, at(second)));
        let [team, ops] = gpt("2/10", "1/4", &month(1, 1200, 20));
        assert_eq!(alice(1), [team, ops, mini_own.as_str().to_owned()]);
        let [team, ops] = gpt("1/10", "1/4", &month(1, 1200, 20));
        assert_eq!(
            alice(30),
            [team, ops, mini_own],
            "the first is a minute ago"
        );

        // The month has turned: nothing of it is used yet.
        let february = compiled.describe(&counters, 1, at(28 * 86_400));
        let shown = february[0].paths[0].monthly.iter();
        let shown: Vec<_> = shown
            .map(|usage| (usage.used, usage.resets.date().to_string()))
            .collect();
        assert_eq!(shown, [0, 0].map(|used| (used, "2027-03-01".to_owned())));

        // Counted per member.
        let [team, ops] = gpt("0/10", "0/4", &month(2, 0, 0));
        assert_eq!(
            lines(&compiled.describe(&counters, 2, at(1))),
            [team, ops, mini_team]
        );
        assert!(compiled.describe(&counters, 3, at(1)).is_empty());
    }
}
