//! Turns policy graphs into the paths of every user to every model.

use std::{
    collections::BTreeMap,
    num::{NonZeroU32, NonZeroU64},
    slice,
    sync::Arc,
};

use foldhash::{HashMap, HashMapExt as _};
use jiff::tz::TimeZone;
use uuid::Uuid;

use crate::{
    counters::Scope,
    describe::Via,
    document::{Block, BlockSettings, Counting, Limit, Policy, PolicySet, Qos, Target, Windows},
    month::Monthly,
    window::Schedule,
};

/// Policies set budgets in micro-USD, spending is counted in nano-USD.
pub(crate) const NANO_PER_MICRO: NonZeroU64 = NonZeroU64::new(1000).unwrap();

pub struct Engine;

impl Engine {
    /// The policies must follow the rules of [`validate`](crate::validate).
    pub fn compile(set: &PolicySet) -> Compiled {
        let graphs: Vec<Graph<'_>> = set
            .policies
            .iter()
            .filter(|policy| policy.enabled)
            .map(Graph::new)
            .collect();
        let mut links: Vec<Link<'_>> = graphs.iter().flat_map(Graph::links).collect();
        links.sort_unstable_by_key(|link| (link.via, link.graph.policy.sort, link.subject.id));

        let mut users = Users::new();
        for link in &links {
            grant(link, set, &mut users);
        }
        Compiled { users }
    }
}

/// Adds the paths of `link`. Links from users come before those from groups.
fn grant(link: &Link<'_>, set: &PolicySet, users: &mut Users) {
    let members = match &link.subject.target {
        Target::User { user_id } => slice::from_ref(user_id),
        Target::Group { group_id } => set
            .group_members
            .get(group_id)
            .map_or(&[][..], Vec::as_slice),
        Target::Provider { .. } | Target::Model { .. } => &[],
    };
    let models = set
        .published
        .iter()
        .filter(|&(_, &provider)| provider == link.provider_id)
        .filter_map(|(&model, _)| Some((model, Arc::new(link.path(model)?))));
    for (model, path) in models {
        for &user in members {
            let paths = users.entry(user).or_default().entry(model).or_default();
            // Own paths replace those of groups.
            if paths.first().is_none_or(|first| first.via == link.via) {
                paths.push(Arc::clone(&path));
            }
        }
    }
}

/// User id to model id to the paths in the order they are tried.
type Users = HashMap<i64, BTreeMap<i64, Vec<Arc<Path>>>>;

/// All enabled policies, ready to decide.
pub struct Compiled {
    users: Users,
}

impl Compiled {
    pub fn can_use(&self, user: i64, model: i64) -> bool {
        !self.paths(user, model).is_empty()
    }

    /// The models the user has a path to, in ascending order.
    pub fn models(&self, user: i64) -> impl Iterator<Item = i64> + '_ {
        self.model_paths(user).map(|(model, _)| model)
    }

    pub(crate) fn paths(&self, user: i64, model: i64) -> &[Arc<Path>] {
        self.users
            .get(&user)
            .and_then(|models| models.get(&model))
            .map_or(&[], Vec::as_slice)
    }

    pub(crate) fn model_paths(&self, user: i64) -> impl Iterator<Item = (i64, &[Arc<Path>])> {
        self.users
            .get(&user)
            .into_iter()
            .flatten()
            .map(|(&model, paths)| (model, paths.as_slice()))
    }
}

/// One way from a subject to a model, with the limits that apply on it.
pub(crate) struct Path {
    pub(crate) policy: Arc<str>,
    /// The linked model block, or the provider block that covers all models.
    pub(crate) granted_by: Uuid,
    pub(crate) via: Via,
    /// The group whose members share the counters.
    shared_by: Option<i64>,
    pub(crate) rpm: Option<Cap>,
    pub(crate) concurrency: Option<Cap>,
    /// The budget in nano-USD.
    pub(crate) monthly: Monthly<Option<Cap<NonZeroU64>>>,
    /// In which the policy's months begin.
    pub(crate) zone: TimeZone,
    /// `None` is always open.
    pub(crate) schedule: Option<Arc<Schedule>>,
    pub(crate) qos: Qos,
}

impl Path {
    /// Whose requests share the counters of this path with those of `user`.
    pub(crate) fn scope(&self, user: i64) -> Scope {
        self.shared_by.map_or(Scope::User(user), Scope::Group)
    }
}

/// A limit and the block that sets it.
#[derive(Clone, Copy)]
pub(crate) struct Cap<N = NonZeroU32> {
    pub(crate) block: Uuid,
    pub(crate) max: N,
}

/// A policy with lookups.
struct Graph<'a> {
    policy: &'a Policy,
    name: Arc<str>,
    zone: TimeZone,
    blocks: HashMap<Uuid, &'a Block>,
    /// Model blocks by the provider block they are linked to and their model.
    models: HashMap<(Uuid, i64), &'a Block>,
    /// Of every block that sets windows; `None` is always open.
    schedules: HashMap<Uuid, Option<Arc<Schedule>>>,
}

impl<'a> Graph<'a> {
    fn new(policy: &'a Policy) -> Self {
        let blocks: HashMap<_, _> = policy
            .blocks
            .iter()
            .map(|block| (block.id, block))
            .collect();
        let models = policy
            .edges
            .iter()
            .filter_map(|edge| {
                let block = *blocks.get(&edge.to)?;
                match block.target {
                    Target::Model { model_id } => Some(((edge.from, model_id), block)),
                    _ => None,
                }
            })
            .collect();
        let schedules = policy
            .blocks
            .iter()
            .filter_map(|block| {
                let schedule = match block.settings.windows.as_ref()? {
                    Windows::Any => None,
                    Windows::Only(windows) => {
                        Some(Arc::new(Schedule::new(windows, &policy.timezone)))
                    }
                };
                Some((block.id, schedule))
            })
            .collect();
        Self {
            policy,
            name: Arc::from(policy.name.as_str()),
            // A saved policy has a known zone. Should it be gone, the limits still hold.
            zone: TimeZone::get(&policy.timezone).unwrap_or(TimeZone::UTC),
            blocks,
            models,
            schedules,
        }
    }

    fn links(&self) -> impl Iterator<Item = Link<'_>> {
        self.policy.edges.iter().filter_map(|edge| {
            let subject = *self.blocks.get(&edge.from)?;
            let provider = *self.blocks.get(&edge.to)?;
            let Target::Provider { provider_id } = provider.target else {
                return None;
            };
            Some(Link {
                graph: self,
                subject,
                via: match subject.target {
                    Target::Group { .. } => Via::Group,
                    _ => Via::User,
                },
                provider,
                provider_id,
            })
        })
    }
}

/// A subject linked to a provider block.
struct Link<'a> {
    graph: &'a Graph<'a>,
    subject: &'a Block,
    via: Via,
    provider: &'a Block,
    provider_id: i64,
}

impl Link<'_> {
    /// `None` if the link does not reach `model`, a model of its provider.
    fn path(&self, model: i64) -> Option<Path> {
        let model_block = self.graph.models.get(&(self.provider.id, model)).copied();
        if model_block.is_none() && !self.provider.settings.all_models {
            return None;
        }
        // Nearest to the model first.
        let nearest = [model_block, Some(self.provider), Some(self.subject)];
        let blocks = || nearest.iter().copied().flatten();
        let budget = cap(blocks(), |settings| settings.budget).map(|cap| Cap {
            max: cap.max.saturating_mul(NANO_PER_MICRO),
            ..cap
        });
        Some(Path {
            policy: Arc::clone(&self.graph.name),
            granted_by: model_block.unwrap_or(self.provider).id,
            via: self.via,
            shared_by: match self.subject.target {
                Target::Group { group_id }
                    if self.subject.settings.counting == Counting::Shared =>
                {
                    Some(group_id)
                }
                _ => None,
            },
            rpm: cap(blocks(), |settings| settings.rpm),
            concurrency: cap(blocks(), |settings| settings.concurrency),
            monthly: Monthly {
                budget,
                tokens_in: cap(blocks(), |settings| settings.tokens_in),
                tokens_out: cap(blocks(), |settings| settings.tokens_out),
            },
            zone: self.graph.zone.clone(),
            schedule: blocks()
                .find_map(|block| self.graph.schedules.get(&block.id))
                .cloned()
                .flatten(),
            qos: blocks()
                .find_map(|block| block.settings.qos)
                .unwrap_or_default(),
        })
    }
}

/// The limit of the first of `blocks` that sets it.
fn cap<'a, N>(
    mut blocks: impl Iterator<Item = &'a Block>,
    limit: impl Fn(&BlockSettings) -> Option<Limit<N>>,
) -> Option<Cap<N>> {
    let (block, limit) = blocks.find_map(|block| Some((block.id, limit(&block.settings)?)))?;
    match limit {
        Limit::Unlimited => None,
        Limit::Max(max) => Some(Cap { block, max }),
    }
}

#[cfg(test)]
pub mod tests {
    use jiff::Timestamp;

    use super::*;
    use crate::graph::{
        tests::{ALICE, BOB, GPT, GPT_MINI, LLAMA, Links, OPENAI, TEAM, VLLM, policy},
        validate,
    };

    /// Users 1 and 2 are in `TEAM` and `OPS`, user 3 is in no group.
    pub const OPS: Target = Target::Group { group_id: 2 };

    pub fn compile(policies: Vec<Policy>) -> Compiled {
        let set = PolicySet {
            policies,
            group_members: HashMap::from_iter([(1, vec![1, 2]), (2, vec![1, 2])]),
            published: HashMap::from_iter([(100, 10), (101, 10), (200, 20)]),
        };
        for policy in &set.policies {
            validate(policy, &set.published).expect("a valid policy");
        }
        Engine::compile(&set)
    }

    /// `subject` (block 0) to `OPENAI` (block 1) to `model` (block 2).
    pub fn direct(subject: Target, model: Target) -> Policy {
        policy(&[subject, OPENAI, model], &[(0, 1), (1, 2)])
    }

    /// Moves the policy to `sort` and its block ids up by `first_id`, to use it next to another.
    pub fn placed(mut policy: Policy, sort: i64, first_id: u128) -> Policy {
        let moved = |id: Uuid| Uuid::from_u128(id.as_u128() + first_id);
        policy.sort = sort;
        for block in &mut policy.blocks {
            block.id = moved(block.id);
        }
        for edge in &mut policy.edges {
            edge.from = moved(edge.from);
            edge.to = moved(edge.to);
        }
        policy
    }

    pub fn max(limit: u32) -> Limit {
        Limit::Max(NonZeroU32::new(limit).expect("above 0"))
    }

    pub fn monthly_max(limit: u64) -> Option<Limit<NonZeroU64>> {
        NonZeroU64::new(limit).map(Limit::Max)
    }

    /// `second` seconds after Monday, 2027-01-04T12:00Z.
    pub fn at(second: i64) -> Timestamp {
        Timestamp::from_second(1_799_064_000 + second).expect("a valid time")
    }

    #[test]
    fn access_needs_a_complete_path() {
        // (case, blocks, links, provider block with `all_models`, models of users 1, 2 and 3)
        type Case<'a> = (
            &'a str,
            &'a [Target],
            Links<'a>,
            Option<usize>,
            [&'a [i64]; 3],
        );
        let cases: [Case<'_>; 8] = [
            ("nothing", &[], &[], None, [&[], &[], &[]]),
            (
                "own path",
                &[ALICE, OPENAI, GPT],
                &[(0, 1), (1, 2)],
                None,
                [&[100], &[], &[]],
            ),
            (
                "group path",
                &[TEAM, OPENAI, GPT, GPT_MINI],
                &[(0, 1), (1, 2), (1, 3)],
                None,
                [&[100, 101], &[100, 101], &[]],
            ),
            (
                "subject not linked",
                &[ALICE, OPENAI, GPT],
                &[(1, 2)],
                None,
                [&[], &[], &[]],
            ),
            (
                "model not linked",
                &[ALICE, OPENAI, GPT],
                &[(0, 1)],
                None,
                [&[], &[], &[]],
            ),
            (
                "all models of one provider",
                &[BOB, OPENAI, VLLM],
                &[(0, 1), (0, 2)],
                Some(1),
                [&[], &[100, 101], &[]],
            ),
            (
                "all models, not linked",
                &[ALICE, OPENAI],
                &[],
                Some(1),
                [&[], &[], &[]],
            ),
            (
                "each subject its own provider block",
                &[ALICE, BOB, OPENAI, VLLM, GPT, LLAMA],
                &[(0, 2), (1, 3), (2, 4), (3, 5)],
                None,
                [&[100], &[200], &[]],
            ),
        ];
        for (case, targets, links, all_models, expected) in cases {
            let mut policy = policy(targets, links);
            if let Some(block) = all_models {
                policy.blocks[block].settings.all_models = true;
            }
            let compiled = compile(vec![policy]);
            for (user, expected) in (1..).zip(expected) {
                let models: Vec<i64> = compiled.models(user).collect();
                assert_eq!(models, expected, "{case}, user {user}");
                let usable: Vec<i64> = [100, 101, 200]
                    .into_iter()
                    .filter(|&model| compiled.can_use(user, model))
                    .collect();
                assert_eq!(usable, expected, "{case}, user {user}");
            }
        }
    }

    #[test]
    fn disabled_policies_and_unpublished_models_grant_nothing() {
        let mut disabled = direct(ALICE, GPT);
        disabled.enabled = false;
        assert!(!compile(vec![disabled]).can_use(1, 100));

        let mut set = PolicySet {
            policies: vec![direct(ALICE, GPT)],
            published: HashMap::from_iter([(100, 10)]),
            ..PolicySet::default()
        };
        assert!(Engine::compile(&set).can_use(1, 100));
        set.published.clear();
        assert!(!Engine::compile(&set).can_use(1, 100));
    }
}
