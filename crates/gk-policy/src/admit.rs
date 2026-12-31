//! Decides about one request.

use std::time::Duration;

use jiff::Timestamp;

use crate::{
    CONCURRENCY_RETRY, Denial,
    compile::{Compiled, Path},
    counters::{Assigned, Counters, Permit},
};

impl Compiled {
    /// Counts the request on the first path that lets it through and on `assigned`. If no path
    /// does, the error is the refusal with the shortest wait; if only the assignment refuses, it
    /// is that refusal, because every other path has the same assignment. A refused request is
    /// counted nowhere.
    ///
    /// Read `now` right before the call, not when the request arrived: a time that is a minute old
    /// makes the rate limit forget newer requests.
    #[expect(
        clippy::too_many_arguments,
        reason = "each is a fact of its own about the one request"
    )]
    pub fn admit(
        &self,
        counters: &Counters,
        user: i64,
        model: i64,
        assigned: Option<&Assigned>,
        now: Timestamp,
    ) -> Result<Permit, Denial> {
        self.first_open(user, model, now, |path| {
            counters.take(path, user, assigned, now)
        })
    }

    /// Whether the user may use the model at this time, for calls that count toward no limit.
    pub fn check_open(&self, user: i64, model: i64, now: Timestamp) -> Result<(), Denial> {
        self.first_open(user, model, now, |_| Ok(Ok(())))
    }

    /// What `take` answers for the first path that is open and that it does not refuse. Its outer
    /// error refuses the path, its inner one the request.
    fn first_open<T>(
        &self,
        user: i64,
        model: i64,
        now: Timestamp,
        take: impl Fn(&Path) -> Result<Result<T, Denial>, Denial>,
    ) -> Result<T, Denial> {
        let mut shortest = None;
        for path in self.paths(user, model) {
            let open = path.schedule.as_ref().map_or(Ok(()), |schedule| {
                schedule
                    .check_open(now)
                    .map_err(|opens| Denial::OutsideWindow { opens })
            });
            let denial = match open.and_then(|()| take(path)) {
                Ok(answer) => return answer,
                Err(denial) => denial,
            };
            let wait = wait(&denial, now);
            if shortest.as_ref().is_none_or(|&(least, _)| wait < least) {
                shortest = Some((wait, denial));
            }
        }
        Err(shortest.map_or(Denial::NoAccess, |(_, denial)| denial))
    }
}

/// How long until the same request may succeed.
fn wait(denial: &Denial, now: Timestamp) -> Duration {
    match denial {
        Denial::Rate { retry_in } => *retry_in,
        Denial::Concurrency => CONCURRENCY_RETRY,
        Denial::OutsideWindow { opens: Some(end) } | Denial::Monthly { resets: end, .. } => {
            now.duration_until(end.timestamp()).unsigned_abs()
        }
        Denial::OutsideWindow { opens: None } | Denial::NoAccess => Duration::MAX,
    }
}

#[cfg(test)]
mod tests {
    use std::{num::NonZeroU32, sync::Barrier, thread};

    use super::*;
    use crate::{
        compile::tests::{OPS, at, compile, direct, max, monthly_max, placed},
        counters::tests::{assigned_without_limits, spent},
        document::{BlockSettings, Counting, Limit, Policy, Qos, Target, Windows},
        graph::tests::{ALICE, GPT, GPT_MINI, LLAMA, OPENAI, TEAM, VLLM, policy},
        month::MonthlyKind,
    };

    const FIRST: i64 = 100;
    const MINI: i64 = 101;
    const OTHER_PROVIDER: i64 = 200;

    /// Admits and ends a request.
    fn request(
        compiled: &Compiled,
        counters: &Counters,
        (user, model): (i64, i64),
        now: Timestamp,
    ) -> Result<(), Denial> {
        compiled.admit(counters, user, model, None, now).map(drop)
    }

    const fn rate(seconds: u64) -> Result<(), Denial> {
        Err(Denial::Rate {
            retry_in: Duration::from_secs(seconds),
        })
    }

    fn windows(json: &str) -> Option<Windows> {
        serde_json::from_str(json).expect("valid windows")
    }

    /// `direct` with settings on the subject.
    fn limited(subject: Target, settings: BlockSettings) -> Policy {
        let mut policy = direct(subject, GPT);
        policy.blocks[0].settings = settings;
        policy
    }

    fn rpm(limit: u32) -> BlockSettings {
        BlockSettings {
            rpm: Some(max(limit)),
            ..BlockSettings::default()
        }
    }

    fn concurrency(limit: u32) -> BlockSettings {
        BlockSettings {
            concurrency: Some(max(limit)),
            ..BlockSettings::default()
        }
    }

    #[test]
    fn the_nearest_limit_applies_and_is_shared_below_its_block() {
        let mut policy = policy(
            &[ALICE, OPENAI, GPT, GPT_MINI, VLLM, LLAMA],
            &[(0, 1), (1, 2), (1, 3), (0, 4), (4, 5)],
        );
        policy.blocks[0].settings.rpm = Some(max(60));
        policy.blocks[2].settings.rpm = Some(max(10));
        let compiled = compile(vec![policy]);
        let counters = Counters::default();
        let ask = |model| request(&compiled, &counters, (1, model), at(0));
        for _ in 0..10 {
            assert_eq!(ask(FIRST), Ok(()));
        }
        assert_eq!(ask(FIRST), rate(60));
        // The other models share the user block's 60; requests to GPT did not count there.
        for _ in 0..30 {
            assert_eq!(ask(MINI), Ok(()));
            assert_eq!(ask(OTHER_PROVIDER), Ok(()));
        }
        assert_eq!(ask(MINI), rate(60));
        assert_eq!(ask(OTHER_PROVIDER), rate(60));
    }

    #[test]
    fn unlimited_and_any_near_the_model_lift_limits_above() {
        let mut policy = limited(ALICE, rpm(1));
        policy.blocks[0].settings.concurrency = Some(max(1));
        policy.blocks[0].settings.windows = windows("[]");
        policy.blocks[1].settings.concurrency = Some(Limit::Unlimited);
        policy.blocks[2].settings.rpm = Some(Limit::Unlimited);
        policy.blocks[2].settings.windows = Some(Windows::Any);
        let compiled = compile(vec![policy]);
        let counters = Counters::default();
        let running: Vec<_> = (0..5)
            .map(|_| compiled.admit(&counters, 1, FIRST, None, at(0)))
            .collect();
        assert!(running.iter().all(Result::is_ok));
    }

    #[test]
    fn the_rate_is_an_exact_sliding_minute() {
        let compiled = compile(vec![limited(ALICE, rpm(2))]);
        let counters = Counters::default();
        for (second, expected) in [
            (0, Ok(())),
            (20, Ok(())),
            (30, rate(30)),
            (59, rate(1)),
            (60, Ok(())),
            (61, rate(19)),
            (80, Ok(())),
        ] {
            let result = request(&compiled, &counters, (1, FIRST), at(second));
            assert_eq!(result, expected, "after {second} s");
        }
    }

    #[test]
    fn windows_open_and_close_the_model() {
        let mut policy = limited(ALICE, rpm(1));
        policy.blocks[1].settings.windows =
            windows(r#"[{"days":["mon"],"from":"22:00","to":"06:00"}]"#);
        let compiled = compile(vec![policy]);
        let counters = Counters::default();
        let time = |text: &str| text.parse::<Timestamp>().expect("a valid time");
        let closed = Err(Denial::OutsideWindow {
            opens: Some("2027-01-11T22:00[UTC]".parse().expect("a valid time")),
        });

        // Checking alone uses up nothing of the one request per minute.
        for _ in 0..3 {
            assert_eq!(
                compiled.check_open(1, FIRST, time("2027-01-05T05:59Z")),
                Ok(())
            );
        }
        let ask = |now| request(&compiled, &counters, (1, FIRST), time(now));
        assert_eq!(ask("2027-01-05T05:59Z"), Ok(()));
        assert_eq!(ask("2027-01-05T06:00Z"), closed);
        assert_eq!(
            compiled.check_open(1, FIRST, time("2027-01-05T06:00Z")),
            closed
        );

        assert_eq!(compiled.check_open(1, MINI, at(0)), Err(Denial::NoAccess));
        assert_eq!(
            request(&compiled, &counters, (1, MINI), at(0)),
            Err(Denial::NoAccess)
        );
    }

    #[test]
    fn a_group_counts_per_member_or_together() {
        // (counting, limit, whether user 1 gets a second slot after users 1 and 2 got one each)
        for (counting, limit, expected) in [
            (Counting::Shared, 2, false),
            (Counting::Shared, 3, true),
            (Counting::PerMember, 2, true),
            (Counting::PerMember, 1, false),
        ] {
            // The limit is on the provider block: the group decides who shares it all the same.
            let mut policy = direct(TEAM, GPT);
            policy.blocks[0].settings.counting = counting;
            policy.blocks[1].settings.concurrency = Some(max(limit));
            let compiled = compile(vec![policy]);
            let counters = Counters::default();
            let admit = |user| compiled.admit(&counters, user, FIRST, None, at(0));
            let first = admit(1).expect("user 1 is admitted");
            let _second = admit(2).expect("user 2 is admitted");
            let third = admit(1);
            assert_eq!(third.is_ok(), expected, "{counting:?} {limit}");
            if let Err(denial) = third {
                assert_eq!(denial, Denial::Concurrency, "{counting:?} {limit}");
                drop(first);
                assert!(
                    admit(1).is_ok(),
                    "{counting:?} {limit}: the slot is free again"
                );
            }
        }
    }

    #[test]
    fn an_own_path_replaces_group_paths() {
        for (own, group) in [(1, 3), (3, 1)] {
            let mut team = limited(TEAM, rpm(group));
            team.blocks[1].settings.all_models = true;
            let compiled = compile(vec![team, placed(limited(ALICE, rpm(own)), 1, 10)]);
            let counters = Counters::default();
            let admitted = |user, model| {
                (0..5)
                    .filter(|_| request(&compiled, &counters, (user, model), at(0)).is_ok())
                    .count()
            };
            assert_eq!(admitted(1, FIRST), own as usize, "own {own}, group {group}");
            // Neither other members nor other models are affected.
            assert_eq!(
                admitted(2, FIRST),
                group as usize,
                "own {own}, group {group}"
            );
            assert_eq!(
                admitted(1, MINI),
                group as usize,
                "own {own}, group {group}"
            );
        }
    }

    #[test]
    fn group_paths_are_tried_in_order() {
        // (sort of the TEAM and OPS policies, first block id of each, whether TEAM is first)
        for (sorts, ids, team_first) in [
            ((1, 2), (10, 0), true),
            ((2, 1), (0, 10), false),
            ((1, 1), (0, 10), true),
            ((1, 1), (10, 0), false),
        ] {
            let team = BlockSettings {
                qos: Some(Qos::High),
                ..rpm(1)
            };
            let ops = BlockSettings {
                qos: Some(Qos::Low),
                ..rpm(1)
            };
            let compiled = compile(vec![
                placed(limited(TEAM, team), sorts.0, ids.0),
                placed(limited(OPS, ops), sorts.1, ids.1),
            ]);
            let counters = Counters::default();
            let admit = |second| {
                compiled
                    .admit(&counters, 1, FIRST, None, at(second))
                    .map(|permit| permit.qos())
            };
            let (first, second) = if team_first {
                (Qos::High, Qos::Low)
            } else {
                (Qos::Low, Qos::High)
            };
            let case = format!("sorts {sorts:?}, ids {ids:?}");
            assert_eq!(admit(0), Ok(first), "{case}");
            assert_eq!(admit(10), Ok(second), "{case}: the first refuses");
            assert_eq!(
                admit(20).map(drop),
                rate(40),
                "{case}: the first is free sooner"
            );
        }
    }

    #[test]
    fn the_refusal_with_the_shortest_wait_is_returned() {
        let closed = |json| BlockSettings {
            windows: windows(json),
            ..BlockSettings::default()
        };
        let in_a_minute = || closed(r#"[{"days":["mon"],"from":"12:01","to":"13:00"}]"#);
        let never = || closed("[]");
        let used_up = || BlockSettings {
            tokens_out: monthly_max(1),
            ..BlockSettings::default()
        };
        let next_month = Denial::Monthly {
            kind: MonthlyKind::TokensOut,
            resets: "2027-02-01T00:00[UTC]".parse().expect("a valid time"),
            by_assignment: false,
        };
        let opens = Denial::OutsideWindow {
            opens: Some("2027-01-04T12:01[UTC]".parse().expect("a valid time")),
        };
        // One request runs since 59 or 40 s before `at(0)`, so the rate frees up in 1 or 20 s.
        for (first, second, started, expected) in [
            (concurrency(1), rpm(1), -59, rate(1)),
            (concurrency(1), rpm(1), -40, Err(Denial::Concurrency)),
            (rpm(1), concurrency(1), -40, Err(Denial::Concurrency)),
            (in_a_minute(), rpm(1), -40, rate(20)),
            (used_up(), rpm(1), -40, rate(20)),
            (used_up(), never(), 0, Err(next_month.clone())),
            (never(), used_up(), 0, Err(next_month)),
            (in_a_minute(), never(), 0, Err(opens.clone())),
            (never(), in_a_minute(), 0, Err(opens)),
            (
                never(),
                never(),
                0,
                Err(Denial::OutsideWindow { opens: None }),
            ),
        ] {
            let case = format!("{first:?}, {second:?}, {started}");
            let compiled = compile(vec![
                placed(limited(TEAM, first), 0, 0),
                placed(limited(OPS, second), 1, 10),
            ]);
            let counters = Counters::default();
            let _running = [(); 2].map(|()| {
                let permit = compiled.admit(&counters, 1, FIRST, None, at(started))?;
                let _ = permit
                    .charges()
                    .tokens_out
                    .inspect(|&(of, month)| counters.restore(of, month, spent(1, 1, 1)));
                Ok::<_, Denial>(permit)
            });
            assert_eq!(
                request(&compiled, &counters, (1, FIRST), at(0)),
                expected,
                "{case}"
            );
        }
    }

    #[test]
    fn the_nearest_class_applies() {
        for (subject, provider, model, expected) in [
            (None, None, None, Qos::Normal),
            (Some(Qos::Low), None, None, Qos::Low),
            (Some(Qos::Low), Some(Qos::High), None, Qos::High),
            (
                Some(Qos::High),
                Some(Qos::High),
                Some(Qos::Normal),
                Qos::Normal,
            ),
        ] {
            let mut policy = direct(ALICE, GPT);
            for (block, qos) in policy.blocks.iter_mut().zip([subject, provider, model]) {
                block.settings.qos = qos;
            }
            let permit = compile(vec![policy]).admit(&Counters::default(), 1, FIRST, None, at(0));
            assert_eq!(
                permit.map(|permit| permit.qos()),
                Ok(expected),
                "{subject:?} {provider:?} {model:?}"
            );
        }
    }

    #[test]
    fn counts_are_kept_when_policies_change() {
        let with = |requests, running| {
            compile(vec![limited(
                ALICE,
                BlockSettings {
                    concurrency: Some(max(running)),
                    ..rpm(requests)
                },
            )])
        };
        let counters = Counters::default();
        let before = with(3, 3);
        let [_first, _second, third] =
            [0, 10, 20].map(|second| before.admit(&counters, 1, FIRST, None, at(second)));
        assert!(third.is_ok());
        drop(before);

        let ask = |compiled: &Compiled| request(compiled, &counters, (1, FIRST), at(30));
        assert_eq!(ask(&with(4, 3)), Err(Denial::Concurrency));
        assert_eq!(ask(&with(3, 4)), rate(30));
        assert_eq!(
            ask(&with(1, 4)),
            rate(50),
            "a lowered limit waits for the newest"
        );
        drop(third);
        assert_eq!(
            ask(&with(4, 3)),
            Ok(()),
            "a permit from before frees its slot"
        );
    }

    /// How many of two simultaneous requests are admitted.
    fn race(compiled: &Compiled, assigned: Option<&Assigned>) -> usize {
        let counters = Counters::default();
        let barrier = Barrier::new(2);
        let admit = || {
            barrier.wait();
            compiled.admit(&counters, 1, FIRST, assigned, at(0))
        };
        let results = thread::scope(|scope| {
            [scope.spawn(admit), scope.spawn(admit)].map(|thread| thread.join().expect("no panic"))
        });
        results.iter().filter(|result| result.is_ok()).count()
    }

    #[test]
    fn only_one_of_two_threads_gets_the_last_slot() {
        let none = BlockSettings::default;
        let one = NonZeroU32::new(1);
        for (case, settings, assigned) in [
            ("concurrency", concurrency(1), None),
            ("rate", rpm(1), None),
            ("assigned concurrency", none(), Some((one, None))),
            ("assigned rate", none(), Some((None, one))),
        ] {
            let compiled = compile(vec![limited(ALICE, settings)]);
            let assigned = assigned.map(|(concurrency, rpm)| Assigned {
                rpm,
                concurrency,
                ..assigned_without_limits()
            });
            for _ in 0..200 {
                assert_eq!(race(&compiled, assigned.as_ref()), 1, "{case}");
            }
        }
    }
}
