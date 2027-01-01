//! Indexes policy graphs in linear space and resolves paths on demand.

use std::{
    collections::BTreeMap,
    iter,
    num::{NonZeroU32, NonZeroU64},
};

use foldhash::{HashMap, HashMapExt as _, HashSet};
use jiff::tz::TimeZone;
use smallvec::SmallVec;
use uuid::Uuid;

use crate::{
    counters::Scope,
    describe::Via,
    document::{Block, Counting, Limit, Policy, PolicySet, Qos, Target, Windows},
    month::{Monthly, counted_budget},
    window::Schedule,
};

pub struct Engine;

impl Engine {
    /// The policies must follow the rules of [`validate`](crate::validate).
    pub fn compile(set: &PolicySet) -> Compiled {
        let enabled = || {
            set.policies
                .iter()
                .filter(|policy| policy.enabled)
                .enumerate()
        };
        let mut sorted: Vec<(usize, &Policy, &Block)> = enabled()
            .flat_map(|(at, policy)| policy.blocks.iter().map(move |block| (at, policy, block)))
            .collect();
        sorted.sort_unstable_by_key(|(_, policy, block)| (policy.sort, block.id));
        let places: HashMap<(usize, Uuid), (usize, Target)> = sorted
            .iter()
            .enumerate()
            .map(|(place, &(at, _, block))| ((at, block.id), (place, block.target)))
            .collect();
        let mut blocks: Vec<Node> = sorted.into_iter().map(Node::new).collect();

        let mut links: HashMap<Target, Vec<Link>> = HashMap::new();
        let edges =
            enabled().flat_map(|(at, policy)| policy.edges.iter().map(move |edge| (at, edge)));
        for (at, edge) in edges {
            let (Some(&(from, source)), Some(&(to, target))) =
                (places.get(&(at, edge.from)), places.get(&(at, edge.to)))
            else {
                continue;
            };
            if let Target::Provider { provider_id } = target {
                links.entry(source).or_default().push(Link {
                    provider_id,
                    subject: from,
                    provider: to,
                });
            } else if let (Target::Provider { provider_id }, Target::Model { model_id }) =
                (source, target)
                // It may have been withdrawn or moved since the policy was saved.
                && set.published.get(&model_id) == Some(&provider_id)
                && let Some(provider) = blocks.get_mut(from)
            {
                provider.models.push((model_id, to));
            }
        }
        for block in &mut blocks {
            block.models.sort_unstable();
        }
        let served: HashSet<i64> = set.published.values().copied().collect();
        let reaches_a_model = |link: &Link| {
            blocks.get(link.provider).is_some_and(|block| {
                !block.models.is_empty() || (block.all_models && served.contains(&link.provider_id))
            })
        };
        links.retain(|_, links| {
            links.retain(reaches_a_model);
            links.sort_unstable();
            !links.is_empty()
        });

        let mut groups: HashMap<i64, Vec<Target>> = HashMap::new();
        for (&group_id, members) in &set.group_members {
            let group = Target::Group { group_id };
            if !links.contains_key(&group) {
                continue;
            }
            for &user in members {
                groups.entry(user).or_default().push(group);
            }
        }
        Compiled {
            policies: enabled().map(|(_, policy)| Source::new(policy)).collect(),
            blocks,
            links,
            groups,
            published: set.published.iter().map(|(&m, &p)| (m, p)).collect(),
        }
    }
}

/// All enabled policies, ready to decide.
pub struct Compiled {
    policies: Vec<Source>,
    /// By `sort` of the policy, then id: the order in which subjects are tried.
    blocks: Vec<Node>,
    /// The links of each subject that reach a published model, in order.
    links: HashMap<Target, Vec<Link>>,
    /// The groups of each user that have such a link.
    groups: HashMap<i64, Vec<Target>>,
    /// Published model to provider, ascending.
    published: BTreeMap<i64, i64>,
}

struct Source {
    name: Box<str>,
    zone: TimeZone,
}

impl Source {
    fn new(policy: &Policy) -> Self {
        Self {
            name: policy.name.as_str().into(),
            // A saved policy has a known zone. Should it be gone, the limits still hold.
            zone: TimeZone::get(&policy.timezone).unwrap_or(TimeZone::UTC),
        }
    }
}

/// A linked subject and provider block, as places in `Compiled::blocks`. Those to one provider are
/// ordered as they are tried.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Link {
    provider_id: i64,
    subject: usize,
    provider: usize,
}

#[derive(Clone, Copy)]
enum Grant {
    Named(usize),
    AllModels,
}

/// A block with its settings resolved.
struct Node {
    id: Uuid,
    policy: usize,
    via: Via,
    /// The group, if `counting` is shared.
    shared_by: Option<i64>,
    all_models: bool,
    /// Of a provider block: the published models that are linked to it, ascending, each with the
    /// place of its block.
    models: Vec<(i64, usize)>,
    rpm: Option<Limit>,
    concurrency: Option<Limit>,
    monthly: Monthly<Option<Limit<NonZeroU64>>>,
    qos: Option<Qos>,
    /// `None` inherits.
    windows: Option<Opening>,
}

enum Opening {
    Any,
    Only(Schedule),
}

impl Node {
    fn new((at, policy, block): (usize, &Policy, &Block)) -> Self {
        let settings = &block.settings;
        let (via, shared_by) = match block.target {
            Target::Group { group_id } => {
                let is_shared = settings.counting == Counting::Shared;
                (Via::Group, is_shared.then_some(group_id))
            }
            _ => (Via::User, None),
        };
        Self {
            id: block.id,
            policy: at,
            via,
            shared_by,
            all_models: settings.all_models,
            models: Vec::new(),
            rpm: settings.rpm,
            concurrency: settings.concurrency,
            monthly: Monthly {
                budget: settings.budget,
                tokens_in: settings.tokens_in,
                tokens_out: settings.tokens_out,
            },
            qos: settings.qos,
            windows: settings.windows.as_ref().map(|windows| match windows {
                Windows::Any => Opening::Any,
                Windows::Only(list) => Opening::Only(Schedule::new(list, &policy.timezone)),
            }),
        }
    }
}

impl Compiled {
    pub fn can_use(&self, user: i64, model: i64) -> bool {
        self.published.get(&model).is_some_and(|&provider| {
            self.subjects(user).any(|subject| {
                self.links_of(subject, provider)
                    .any(|link| self.granted_by(link, model).is_some())
            })
        })
    }

    /// Whether the user has a path to any model of the provider.
    pub fn has_access(&self, user: i64, provider: i64) -> bool {
        self.subjects(user)
            .any(|subject| self.links_of(subject, provider).next().is_some())
    }

    /// The models the user has a path to, in ascending order.
    ///
    /// Takes as long as there are links of the user, models under their provider blocks and
    /// published models, in sum. To ask [`Self::can_use`] for each model would take their product.
    pub fn models(&self, user: i64) -> impl Iterator<Item = i64> + '_ {
        // Many links may share a block.
        let blocks: HashSet<(i64, usize)> = self
            .subjects(user)
            .filter_map(|subject| self.links.get(&subject))
            .flatten()
            .map(|link| (link.provider_id, link.provider))
            .collect();
        let (mut providers, mut models) = (HashSet::default(), HashSet::default());
        for (provider_id, place) in blocks {
            if let Some(block) = self.blocks.get(place) {
                providers.extend(block.all_models.then_some(provider_id));
                models.extend(block.models.iter().map(|&(model, _)| model));
            }
        }
        let published = self.published.iter();
        published
            .filter(move |&(model, provider)| {
                providers.contains(provider) || models.contains(model)
            })
            .map(|(&model, _)| model)
    }

    /// In the order they are tried.
    pub(crate) fn paths(&self, user: i64, model: i64) -> impl Iterator<Item = Path<'_>> {
        self.links_with(user, model)
            .filter_map(move |(link, grant)| self.path_with(link, grant))
    }

    /// The links that the paths of `user` to `model` begin with, in the order they are tried. Own
    /// paths replace those of groups, per model.
    pub fn links(&self, user: i64, model: i64) -> impl Iterator<Item = Link> + use<> {
        self.links_with(user, model).map(|(link, _)| link)
    }

    /// Like [`Self::links`], paired with how each link reaches `model` so [`Self::path_with`]
    /// avoids searching `provider.models` a second time.
    fn links_with(&self, user: i64, model: i64) -> impl Iterator<Item = (Link, Grant)> + use<> {
        let mut links = SmallVec::<[(Link, Grant); 16]>::new();
        if let Some(&provider) = self.published.get(&model) {
            let mut found = self.subjects(user).map(|subject| {
                self.links_of(subject, provider)
                    .filter_map(|link| Some((link, self.granted_by(link, model)?)))
            });
            links.extend(found.next().into_iter().flatten());
            if links.is_empty() {
                links.extend(found.flatten());
                links.sort_unstable_by_key(|&(link, _)| link);
            }
        }
        links.into_iter()
    }

    /// The user and then the groups of the user.
    fn subjects(&self, user: i64) -> impl Iterator<Item = Target> + '_ {
        let groups = self.groups.get(&user).into_iter().flatten();
        iter::once(Target::User { user_id: user }).chain(groups.copied())
    }

    /// The links of `subject` to blocks of `provider`, in order.
    fn links_of(&self, subject: Target, provider: i64) -> impl Iterator<Item = Link> + '_ {
        let links = self.links.get(&subject).map_or(&[][..], Vec::as_slice);
        let first = links.partition_point(|link| link.provider_id < provider);
        let links = links.iter().skip(first).copied();
        links.take_while(move |link| link.provider_id == provider)
    }

    /// How `link` reaches `model`, if it does.
    fn granted_by(&self, link: Link, model: i64) -> Option<Grant> {
        let provider = self.blocks.get(link.provider)?;
        let model_block = provider
            .models
            .binary_search_by_key(&model, |&(m, _)| m)
            .ok()
            .and_then(|at| provider.models.get(at))
            .map(|&(_, block)| Grant::Named(block));
        model_block.or_else(|| provider.all_models.then_some(Grant::AllModels))
    }

    pub(crate) fn path(&self, link: Link, model: i64) -> Option<Path<'_>> {
        let grant = self.granted_by(link, model)?;
        self.path_with(link, grant)
    }

    fn path_with(&self, link: Link, grant: Grant) -> Option<Path<'_>> {
        let provider = self.blocks.get(link.provider)?;
        let model_block = match grant {
            Grant::Named(at) => Some(self.blocks.get(at)?),
            Grant::AllModels => None,
        };
        let subject = self.blocks.get(link.subject)?;
        let policy = self.policies.get(subject.policy)?;
        // Nearest to the model first.
        let nearest = [model_block, Some(provider), Some(subject)];
        let blocks = || nearest.into_iter().flatten();
        let budget = cap(blocks(), |node| node.monthly.budget);
        Some(Path {
            policy: &policy.name,
            granted_by: model_block.unwrap_or(provider).id,
            via: subject.via,
            shared_by: subject.shared_by,
            rpm: cap(blocks(), |node| node.rpm),
            concurrency: cap(blocks(), |node| node.concurrency),
            monthly: Monthly {
                budget: budget.map(|cap| Cap {
                    max: counted_budget(cap.max),
                    ..cap
                }),
                tokens_in: cap(blocks(), |node| node.monthly.tokens_in),
                tokens_out: cap(blocks(), |node| node.monthly.tokens_out),
            },
            zone: &policy.zone,
            schedule: match blocks().find_map(|node| node.windows.as_ref()) {
                Some(Opening::Only(schedule)) => Some(schedule),
                Some(Opening::Any) | None => None,
            },
            qos: blocks().find_map(|node| node.qos).unwrap_or_default(),
        })
    }
}

/// One way from a subject to a model, with the limits that apply on it.
pub(crate) struct Path<'a> {
    pub(crate) policy: &'a str,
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
    pub(crate) zone: &'a TimeZone,
    /// `None` is always open.
    pub(crate) schedule: Option<&'a Schedule>,
    pub(crate) qos: Qos,
}

impl Path<'_> {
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

/// The limit of the first of `blocks` that sets it.
fn cap<'a, N>(
    mut blocks: impl Iterator<Item = &'a Node>,
    limit: impl Fn(&Node) -> Option<Limit<N>>,
) -> Option<Cap<N>> {
    let (block, limit) = blocks.find_map(|node| Some((node.id, limit(node)?)))?;
    limit.max().map(|max| Cap { block, max })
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
    pub fn placed(policy: Policy, sort: i64, first_id: u128) -> Policy {
        renumbered(policy, sort, |id| id + first_id)
    }

    /// Moves the policy to `sort` and gives its blocks other ids.
    pub fn renumbered(mut policy: Policy, sort: i64, new: impl Fn(u128) -> u128) -> Policy {
        let moved = |id: Uuid| Uuid::from_u128(new(id.as_u128()));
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
                let has_path: Vec<i64> = [100, 101, 200]
                    .into_iter()
                    .filter(|&model| compiled.paths(user, model).next().is_some())
                    .collect();
                assert_eq!(has_path, expected, "{case}, user {user}");
                let providers = [10, 20].map(|provider| compiled.has_access(user, provider));
                let of_models = [[100, 101], [200, 200]]
                    .map(|models| models.iter().any(|model| expected.contains(model)));
                assert_eq!(providers, of_models, "{case}, user {user}");
            }
        }
    }

    #[test]
    fn disabled_policies_and_unpublished_models_grant_nothing() {
        let mut disabled = direct(ALICE, GPT);
        disabled.enabled = false;
        assert!(!compile(vec![disabled]).can_use(1, 100));

        for (case, published, expected) in [
            ("published", &[(100, 10)][..], &[100][..]),
            ("withdrawn", &[], &[]),
            ("moved to another provider", &[(100, 20)], &[]),
        ] {
            let mut by_block = direct(ALICE, GPT);
            for all_models in [false, true] {
                by_block.blocks[1].settings.all_models = all_models;
                let compiled = Engine::compile(&PolicySet {
                    policies: vec![by_block.clone()],
                    published: published.iter().copied().collect(),
                    ..PolicySet::default()
                });
                let case = format!("{case}, all models: {all_models}");
                assert_eq!(compiled.models(1).collect::<Vec<_>>(), expected, "{case}");
                assert_eq!(compiled.can_use(1, 100), !expected.is_empty(), "{case}");
                assert_eq!(
                    compiled.can_use(1, 100),
                    compiled.paths(1, 100).next().is_some(),
                    "{case}"
                );
                assert_eq!(compiled.has_access(1, 10), !expected.is_empty(), "{case}");
                assert!(!compiled.has_access(1, 20), "{case}");
            }
        }
    }

    #[test]
    fn what_is_kept_grows_with_the_sum_of_what_is_stored_not_the_product() {
        const MANY: i64 = 100;
        let published: HashMap<i64, i64> = (1..=MANY).map(|model| (model, 10)).collect();
        for all_models in [true, false] {
            // In each of ten policies all groups and, one way or the other, all models.
            let groups = (1..=MANY).map(|group_id| Target::Group { group_id });
            let models = (1..=MANY).map(|model_id| Target::Model { model_id });
            let models = models.filter(|_| !all_models);
            let targets: Vec<_> = iter::once(OPENAI).chain(groups).chain(models).collect();
            let edges: Vec<_> = (1..)
                .zip(&targets[1..])
                .map(|(at, target)| match target {
                    Target::Group { .. } => (at, 0),
                    _ => (0, at),
                })
                .collect();
            let mut policy = policy(&targets, &edges);
            policy.blocks[0].settings.all_models = all_models;
            let policies = (0..10).map(|at| placed(policy.clone(), 0, at * 1000));
            let compiled = Engine::compile(&PolicySet {
                policies: policies.collect(),
                group_members: (1..=MANY).map(|group| (group, vec![1, 2])).collect(),
                published: published.clone(),
            });

            let stored = 10 * (1 + targets.len() + edges.len()) + 2 * 100 + published.len();
            let of_blocks = |block: &Node| 1 + block.models.len();
            let kept = compiled.policies.len()
                + compiled.blocks.iter().map(of_blocks).sum::<usize>()
                + compiled.links.values().map(Vec::len).sum::<usize>()
                + compiled.groups.values().map(Vec::len).sum::<usize>()
                + compiled.published.len();
            assert_eq!(kept, stored, "all models: {all_models}");
            assert_eq!(compiled.models(1).count(), published.len());
        }
    }

    #[test]
    fn can_use_matches_paths_with_many_group_links_and_overrides() {
        let mut targets = Vec::new();
        let mut edges = Vec::new();
        let mut all_model_providers = Vec::new();
        let mut named_model_blocks = Vec::new();
        for group_id in 1..=20 {
            let subject = u128::try_from(targets.len()).expect("small test graph");
            targets.push(Target::Group { group_id });
            let provider = targets.len();
            let provider_id = u128::try_from(provider).expect("small test graph");
            targets.push(OPENAI);
            edges.push((subject, provider_id));
            if group_id <= 10 {
                all_model_providers.push(provider);
            } else {
                let model = targets.len();
                let model_id = u128::try_from(model).expect("small test graph");
                targets.push(GPT);
                edges.push((provider_id, model_id));
                named_model_blocks.push(model);
            }
        }
        let mut groups_policy = policy(&targets, &edges);
        for provider in all_model_providers {
            groups_policy.blocks[provider].settings.all_models = true;
        }
        let expected_named: Vec<Uuid> = named_model_blocks
            .iter()
            .map(|&at| groups_policy.blocks[at].id)
            .collect();
        let own = placed(direct(ALICE, GPT), 1, 1000);
        let own_model = own.blocks[2].id;
        let compiled = Engine::compile(&PolicySet {
            policies: vec![groups_policy, own],
            group_members: (1..=20)
                .map(|group| {
                    let members = if group <= 10 {
                        vec![1, 2]
                    } else {
                        vec![1, 2, 4]
                    };
                    (group, members)
                })
                .collect(),
            published: HashMap::from_iter([(100, 10), (101, 10), (200, 20)]),
        });

        for (user, expected) in [
            (1, [1, 10, 0, 0]),
            (2, [20, 10, 0, 0]),
            (3, [0, 0, 0, 0]),
            (4, [10, 0, 0, 0]),
        ] {
            for (model, count) in [100, 101, 200, 999].into_iter().zip(expected) {
                let paths: Vec<_> = compiled.paths(user, model).collect();
                assert_eq!(
                    compiled.can_use(user, model),
                    !paths.is_empty(),
                    "user {user}, model {model}"
                );
                assert_eq!(paths.len(), count, "user {user}, model {model}");
                assert_eq!(
                    compiled.links(user, model).count(),
                    count,
                    "user {user}, model {model}"
                );
            }
        }
        let own_paths: Vec<_> = compiled.paths(1, 100).map(|path| path.granted_by).collect();
        assert_eq!(own_paths, [own_model]);
        let named_paths: Vec<_> = compiled.paths(4, 100).map(|path| path.granted_by).collect();
        assert_eq!(named_paths, expected_named);
    }
}
