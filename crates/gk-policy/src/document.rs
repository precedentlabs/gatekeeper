//! The policy document: one shape for the database, the management API and the engine.

use std::num::{NonZeroU32, NonZeroU64};

use foldhash::HashMap;
use jiff::civil::Time;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

/// A graph of blocks: subject -> provider -> model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Policy {
    pub id: Uuid,
    pub name: String,
    /// IANA name.
    pub timezone: String,
    pub enabled: bool,
    pub sort: i64,
    pub version: i64,
    pub blocks: Vec<Block>,
    pub edges: Vec<Edge>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Block {
    pub id: Uuid,
    #[serde(flatten)]
    pub target: Target,
    pub settings: BlockSettings,
    pub x: f64,
    pub y: f64,
}

/// What a block stands for.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Target {
    User { user_id: i64 },
    Group { group_id: i64 },
    Provider { provider_id: i64 },
    Model { model_id: i64 },
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Edge {
    pub from: Uuid,
    pub to: Uuid,
}

/// Limits of a block; `None`, written as `null`, inherits. Unknown and missing keys are refused,
/// because a misspelled or forgotten limit would otherwise mean no limit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BlockSettings {
    /// Requests per minute.
    #[serde(deserialize_with = "Option::deserialize")] // a plain `Option` may be missing
    pub rpm: Option<Limit>,
    /// Requests running at once.
    #[serde(deserialize_with = "Option::deserialize")]
    pub concurrency: Option<Limit>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub windows: Option<Windows>,
    #[serde(deserialize_with = "Option::deserialize")]
    pub qos: Option<Qos>,
    /// Micro-USD per calendar month.
    #[serde(deserialize_with = "Option::deserialize")]
    pub budget: Option<Limit<NonZeroU64>>,
    /// Input tokens per calendar month, with those read from and written to the cache.
    #[serde(deserialize_with = "Option::deserialize")]
    pub tokens_in: Option<Limit<NonZeroU64>>,
    /// Output tokens per calendar month.
    #[serde(deserialize_with = "Option::deserialize")]
    pub tokens_out: Option<Limit<NonZeroU64>>,
    /// Covers every published model of the provider. Only read on provider blocks.
    pub all_models: bool,
    /// Only read on group blocks.
    pub counting: Counting,
}

impl BlockSettings {
    pub fn has_monthly_limit(&self) -> bool {
        let limits = [self.budget, self.tokens_in, self.tokens_out];
        limits
            .iter()
            .any(|limit| matches!(limit, Some(Limit::Max(_))))
    }
}

/// `"unlimited"` or a number above 0: no access is expressed by having no path.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Limit<N = NonZeroU32> {
    Unlimited,
    #[serde(untagged)]
    Max(N),
}

impl<N> Limit<N> {
    /// `None` is unlimited.
    pub fn max(self) -> Option<N> {
        match self {
            Self::Unlimited => None,
            Self::Max(max) => Some(max),
        }
    }
}

impl<N> From<Option<N>> for Limit<N> {
    fn from(max: Option<N>) -> Self {
        max.map_or(Self::Unlimited, Self::Max)
    }
}

/// `"any"` or a list of windows.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Windows {
    Any,
    #[serde(untagged)]
    Only(Vec<Window>),
}

/// Open from `from` to `to` on each of `days`. `to <= from` crosses midnight and belongs to the
/// day it starts on.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Window {
    pub days: Vec<Weekday>,
    #[serde(with = "hour_minute")]
    pub from: Time,
    #[serde(with = "hour_minute")]
    pub to: Time,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Weekday {
    Mon,
    Tue,
    Wed,
    Thu,
    Fri,
    Sat,
    Sun,
}

/// Who goes first when a server has no free slot. Ordered: the first to be served is the smallest.
#[derive(
    Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize,
)]
#[serde(rename_all = "snake_case")]
pub enum Qos {
    High,
    #[default]
    Normal,
    Low,
}

/// Whether each member of a group has counters of their own or all share one set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Counting {
    #[default]
    PerMember,
    Shared,
}

/// Everything the engine compiles.
#[derive(Debug, Clone, Default)]
pub struct PolicySet {
    pub policies: Vec<Policy>,
    /// Group id to the ids of its users.
    pub group_members: HashMap<i64, Vec<i64>>,
    /// Published model id to its provider id.
    pub published: HashMap<i64, i64>,
}

/// Times as `"08:00"`.
mod hour_minute {
    use jiff::civil::Time;
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    const FORMAT: &str = "%H:%M";

    #[expect(
        clippy::trivially_copy_pass_by_ref,
        reason = "the signature serde calls"
    )]
    pub(super) fn serialize<S: Serializer>(time: &Time, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.collect_str(&time.strftime(FORMAT))
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Time, D::Error> {
        let text = std::borrow::Cow::<'de, str>::deserialize(deserializer)?;
        Time::strptime(FORMAT, text.as_ref()).map_err(D::Error::custom)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INHERIT: &str = r#""rpm":null,"concurrency":null,"windows":null,"qos":null,"budget":null,"tokens_in":null,"tokens_out":null"#;

    /// Settings with `limits` in front of the keys every block has.
    fn settings(limits: &str) -> String {
        format!(r#"{{{limits},"all_models":false,"counting":"per_member"}}"#)
    }

    #[test]
    fn json_is_read_and_written_unchanged() {
        let inherit = settings(INHERIT);
        let unlimited = settings(
            r#""rpm":"unlimited","concurrency":"unlimited","windows":"any","qos":"high","budget":"unlimited","tokens_in":"unlimited","tokens_out":"unlimited""#,
        );
        let limited = settings(
            r#""rpm":60,"concurrency":4,"windows":[{"days":["mon","fri"],"from":"08:00","to":"18:00"}],"qos":"low","budget":50000000,"tokens_in":5000000000,"tokens_out":1"#,
        );
        let id = |n: u32| format!("00000000-0000-4000-8000-{n:012}");
        let json = format!(
            concat!(
                r#"{{"id":"{}","name":"Team","timezone":"Europe/Berlin","enabled":true,"sort":1,"version":3,"blocks":["#,
                r#"{{"id":"{}","kind":"user","user_id":7,"settings":{},"x":0.5,"y":-1.5}},"#,
                r#"{{"id":"{}","kind":"group","group_id":8,"settings":{},"x":0.5,"y":1.5}},"#,
                r#"{{"id":"{}","kind":"provider","provider_id":9,"settings":{},"x":2.5,"y":1.5}},"#,
                r#"{{"id":"{}","kind":"model","model_id":10,"settings":{},"x":4.5,"y":1.5}}],"#,
                r#""edges":[{{"from":"{}","to":"{}"}}]}}"#
            ),
            id(1),
            id(2),
            inherit,
            id(3),
            inherit.replace("per_member", "shared"),
            id(4),
            unlimited,
            id(5),
            limited,
            id(2),
            id(4),
        );
        let policy: Policy = serde_json::from_str(&json).expect("a valid policy");
        assert_eq!(policy.blocks[3].target, Target::Model { model_id: 10 });
        assert_eq!(
            policy.blocks[3].settings.rpm,
            NonZeroU32::new(60).map(Limit::Max)
        );
        assert_eq!(policy.blocks[3].settings.qos, Some(Qos::Low));
        assert_eq!(serde_json::to_string(&policy).expect("serialises"), json);
    }

    #[test]
    fn high_is_served_first() {
        let mut waiting = [Qos::default(), Qos::Low, Qos::High];
        waiting.sort_unstable();
        assert_eq!(waiting, [Qos::High, Qos::Normal, Qos::Low]);
    }

    #[test]
    fn wrong_settings_are_refused() {
        let inherit = settings(INHERIT);
        serde_json::from_str::<BlockSettings>(&inherit).expect("valid before the change");
        for (key, replacement) in [
            ("rpm", ""),
            ("concurrency", ""),
            ("windows", ""),
            ("qos", ""),
            ("budget", ""),
            ("tokens_in", ""),
            ("tokens_out", ""),
            ("budget", r#""budget":0,"#),
            ("tokens_in", r#""tokens_in":"none","#),
            ("tokens_out", r#""tokens_out":0.5,"#),
            ("rpm", r#""rpm":"unlimted","#),
            ("rpm", r#""rpm":0,"#),
            ("concurrency", r#""concurrency":0,"#),
            ("rpm", r#""rpm":-1,"#),
            ("rpm", r#""rpm":1.5,"#),
            ("rpm", r#""rpm":null,"rmp":60,"#),
            ("windows", r#""windows":"unlimited","#),
            ("qos", r#""qos":"urgent","#),
            (
                "windows",
                r#""windows":[{"days":["monday"],"from":"08:00","to":"18:00"}],"#,
            ),
            (
                "windows",
                r#""windows":[{"days":["mon"],"from":"25:00","to":"18:00"}],"#,
            ),
            (
                "windows",
                r#""windows":[{"days":["mon"],"from":"08:00","to":"18:00","tz":"UTC"}],"#,
            ),
        ] {
            let json = inherit.replace(&format!(r#""{key}":null,"#), replacement);
            assert!(
                serde_json::from_str::<BlockSettings>(&json).is_err(),
                "{json}"
            );
        }
    }
}
