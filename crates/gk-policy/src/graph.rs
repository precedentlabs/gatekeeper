//! The rules a policy graph has to follow.

use std::hash::BuildHasher;

use foldhash::{HashMap, HashMapExt as _, HashSet, HashSetExt as _};
use jiff::tz::TimeZone;
use uuid::Uuid;

use crate::document::{Block, Policy, Target, Windows};

/// Time windows of a block. Each path through the block says and checks them all.
const MAX_WINDOWS: usize = 100;

/// A broken rule and the block that breaks it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{rule}")]
pub struct GraphError {
    /// `None` if no block is at fault: for the time zone and for a link between two blocks that are
    /// both missing.
    pub block: Option<Uuid>,
    pub rule: GraphRule,
}

/// The text is shown to the admin who saves the policy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum GraphRule {
    #[error("the time zone is unknown")]
    Timezone,
    /// [`validate`] does not know what exists; the server checks this.
    #[error("a block names a user, group, provider or model that does not exist")]
    MissingTarget,
    #[error("two blocks have the same id")]
    RepeatedBlock,
    #[error("a user or group can appear only once in a policy")]
    RepeatedSubject,
    #[error("a block can have at most {} time windows", MAX_WINDOWS)]
    TooManyWindows,
    #[error("a link must go from a user or group to a provider, or from a provider to a model")]
    Link,
    #[error("a user or group can be linked to only one block of the same provider")]
    RepeatedProvider,
    #[error("a model block can be linked to only one provider block")]
    ModelParents,
    #[error("a model can be linked only to its own provider")]
    ForeignModel,
    #[error("a model can appear only once under a provider block")]
    RepeatedModel,
}

/// Checks every graph rule; `model_provider` maps each model to its provider. Blocks without links
/// are fine: they grant nothing. The error is the first broken rule.
#[expect(clippy::disallowed_types, reason = "the caller chooses the hasher")]
pub fn validate<S: BuildHasher>(
    policy: &Policy,
    model_provider: &std::collections::HashMap<i64, i64, S>,
) -> Result<(), GraphError> {
    // "Etc/Unknown" is a name for "could not be determined"; jiff takes it for UTC.
    if !TimeZone::get(&policy.timezone).is_ok_and(|zone| !zone.is_unknown()) {
        return broken(None, GraphRule::Timezone);
    }
    let mut blocks = HashMap::with_capacity(policy.blocks.len());
    let mut subjects = HashSet::new();
    for block in &policy.blocks {
        if blocks.insert(block.id, block).is_some() {
            return broken(Some(block), GraphRule::RepeatedBlock);
        }
        if matches!(block.target, Target::User { .. } | Target::Group { .. })
            && !subjects.insert(block.target)
        {
            return broken(Some(block), GraphRule::RepeatedSubject);
        }
        if matches!(&block.settings.windows, Some(Windows::Only(list)) if list.len() > MAX_WINDOWS)
        {
            return broken(Some(block), GraphRule::TooManyWindows);
        }
    }

    let mut subject_providers = HashSet::new();
    let mut linked_models = HashSet::new();
    let mut provider_models = HashSet::new();
    for edge in &policy.edges {
        let (from, to) = match (blocks.get(&edge.from), blocks.get(&edge.to)) {
            (Some(from), Some(to)) => (*from, *to),
            (from, to) => return broken(from.or(to).copied(), GraphRule::Link),
        };
        match (from.target, to.target) {
            (Target::User { .. } | Target::Group { .. }, Target::Provider { provider_id }) => {
                if !subject_providers.insert((from.id, provider_id)) {
                    return broken(Some(from), GraphRule::RepeatedProvider);
                }
            }
            (Target::Provider { provider_id }, Target::Model { model_id }) => {
                if !linked_models.insert(to.id) {
                    return broken(Some(to), GraphRule::ModelParents);
                }
                if model_provider.get(&model_id) != Some(&provider_id) {
                    return broken(Some(to), GraphRule::ForeignModel);
                }
                if !provider_models.insert((from.id, model_id)) {
                    return broken(Some(to), GraphRule::RepeatedModel);
                }
            }
            _ => return broken(Some(to), GraphRule::Link),
        }
    }
    Ok(())
}

fn broken(block: Option<&Block>, rule: GraphRule) -> Result<(), GraphError> {
    Err(GraphError {
        block: block.map(|block| block.id),
        rule,
    })
}

#[cfg(test)]
pub mod tests {
    use super::*;
    use crate::document::{BlockSettings, Edge, Weekday, Window};

    pub const ALICE: Target = Target::User { user_id: 1 };
    pub const BOB: Target = Target::User { user_id: 2 };
    pub const TEAM: Target = Target::Group { group_id: 1 };
    pub const OPENAI: Target = Target::Provider { provider_id: 10 };
    pub const VLLM: Target = Target::Provider { provider_id: 20 };
    pub const GPT: Target = Target::Model { model_id: 100 };
    pub const GPT_MINI: Target = Target::Model { model_id: 101 };
    pub const LLAMA: Target = Target::Model { model_id: 200 };
    const UNKNOWN: Target = Target::Model { model_id: 999 };

    pub type Links<'a> = &'a [(u128, u128)];
    type Broken = (Option<u128>, GraphRule);

    /// Blocks get their position as id; an edge may name a position that has no block.
    pub fn policy(targets: &[Target], edges: Links<'_>) -> Policy {
        Policy {
            id: Uuid::from_u128(1000),
            name: "test".to_owned(),
            timezone: "UTC".to_owned(),
            enabled: true,
            sort: 0,
            version: 1,
            blocks: (0..)
                .zip(targets)
                .map(|(id, &target)| Block {
                    id: Uuid::from_u128(id),
                    target,
                    settings: BlockSettings::default(),
                    x: 0.0,
                    y: 0.0,
                })
                .collect(),
            edges: edges
                .iter()
                .map(|&(from, to)| Edge {
                    from: Uuid::from_u128(from),
                    to: Uuid::from_u128(to),
                })
                .collect(),
        }
    }

    fn check(policy: &Policy) -> Result<(), Broken> {
        let model_provider = HashMap::from_iter([(100, 10), (101, 10), (200, 20)]);
        validate(policy, &model_provider)
            .map_err(|error| (error.block.map(|id| id.as_u128()), error.rule))
    }

    #[test]
    fn allowed_graphs() {
        let cases: [(&str, &[Target], Links<'_>); 6] = [
            ("empty", &[], &[]),
            ("full path", &[ALICE, OPENAI, GPT], &[(0, 1), (1, 2)]),
            ("unlinked blocks", &[ALICE, OPENAI, GPT, GPT, UNKNOWN], &[]),
            (
                "several subjects on one provider",
                &[ALICE, BOB, TEAM, OPENAI],
                &[(0, 3), (1, 3), (2, 3)],
            ),
            (
                "one subject on two providers",
                &[ALICE, OPENAI, VLLM, LLAMA],
                &[(0, 1), (0, 2), (2, 3)],
            ),
            (
                "one model under two blocks of its provider",
                &[ALICE, BOB, OPENAI, OPENAI, GPT, GPT, GPT_MINI],
                &[(0, 2), (1, 3), (2, 4), (3, 5), (3, 6)],
            ),
        ];
        for (case, targets, edges) in cases {
            assert_eq!(check(&policy(targets, edges)), Ok(()), "{case}");
        }
    }

    #[test]
    fn broken_rules_name_the_block() {
        use GraphRule::{
            ForeignModel, Link, ModelParents, RepeatedModel, RepeatedProvider, RepeatedSubject,
        };
        let cases: [(&str, &[Target], Links<'_>, Broken); 14] = [
            (
                "user twice",
                &[ALICE, BOB, ALICE],
                &[],
                (Some(2), RepeatedSubject),
            ),
            (
                "group twice",
                &[TEAM, TEAM],
                &[],
                (Some(1), RepeatedSubject),
            ),
            (
                "subject to model",
                &[ALICE, GPT],
                &[(0, 1)],
                (Some(1), Link),
            ),
            (
                "subject to subject",
                &[ALICE, TEAM],
                &[(0, 1)],
                (Some(1), Link),
            ),
            (
                "provider to subject",
                &[ALICE, OPENAI],
                &[(1, 0)],
                (Some(0), Link),
            ),
            (
                "model to provider",
                &[OPENAI, GPT],
                &[(1, 0)],
                (Some(0), Link),
            ),
            ("link to itself", &[OPENAI], &[(0, 0)], (Some(0), Link)),
            (
                "link to a missing block",
                &[ALICE],
                &[(0, 7)],
                (Some(0), Link),
            ),
            (
                "link between missing blocks",
                &[ALICE],
                &[(6, 7)],
                (None, Link),
            ),
            (
                "two blocks of one provider",
                &[ALICE, OPENAI, OPENAI],
                &[(0, 1), (0, 2)],
                (Some(0), RepeatedProvider),
            ),
            (
                "two parents",
                &[OPENAI, OPENAI, GPT],
                &[(0, 2), (1, 2)],
                (Some(2), ModelParents),
            ),
            (
                "other provider's model",
                &[OPENAI, LLAMA],
                &[(0, 1)],
                (Some(1), ForeignModel),
            ),
            (
                "unknown model",
                &[OPENAI, UNKNOWN],
                &[(0, 1)],
                (Some(1), ForeignModel),
            ),
            (
                "model twice under a block",
                &[OPENAI, GPT, GPT],
                &[(0, 1), (0, 2)],
                (Some(2), RepeatedModel),
            ),
        ];
        for (case, targets, edges, expected) in cases {
            assert_eq!(check(&policy(targets, edges)), Err(expected), "{case}");
        }
    }

    #[test]
    fn the_time_zone_is_known() {
        for (timezone, expected) in [
            ("Europe/Berlin", Ok(())),
            ("Europe/Atlantis", Err((None, GraphRule::Timezone))),
            ("Etc/Unknown", Err((None, GraphRule::Timezone))),
            ("", Err((None, GraphRule::Timezone))),
        ] {
            let mut policy = policy(&[ALICE], &[]);
            timezone.clone_into(&mut policy.timezone);
            assert_eq!(check(&policy), expected, "{timezone}");
        }
    }

    #[test]
    fn a_block_has_at_most_100_time_windows() {
        let window = Window {
            days: vec![Weekday::Mon],
            from: jiff::civil::time(8, 0, 0, 0),
            to: jiff::civil::time(9, 0, 0, 0),
        };
        for (count, expected) in [
            (100, Ok(())),
            (101, Err((Some(1), GraphRule::TooManyWindows))),
        ] {
            let mut policy = policy(&[ALICE, OPENAI], &[(0, 1)]);
            let windows = vec![window.clone(); count];
            policy.blocks[1].settings.windows = Some(Windows::Only(windows));
            assert_eq!(check(&policy), expected, "{count}");
        }
    }

    #[test]
    fn block_ids_are_unique() {
        let mut policy = policy(&[ALICE, OPENAI], &[]);
        policy.blocks[1].id = policy.blocks[0].id;
        assert_eq!(check(&policy), Err((Some(0), GraphRule::RepeatedBlock)));
    }
}
