//! Published models and the endpoints that serve them, as the proxy sees them.

use std::{num::NonZeroU32, sync::Arc};

use foldhash::HashMap;
use http::{HeaderName, HeaderValue};
use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::prices::Prices;

/// An upstream API that `GateKeeper` passes through.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Api {
    Chat,
    Completions,
    Responses,
    Messages,
    Embeddings,
    Rerank,
}

impl Api {
    pub const ALL: [Self; 6] = [
        Self::Chat,
        Self::Completions,
        Self::Responses,
        Self::Messages,
        Self::Embeddings,
        Self::Rerank,
    ];
}

/// A set of [`Api`]s; JSON is a list.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(from = "Vec<Api>", into = "Vec<Api>")]
pub struct ApiSet(u8);

impl ApiSet {
    pub const fn contains(self, api: Api) -> bool {
        self.0 & (1 << api as u8) != 0
    }

    pub fn iter(self) -> impl Iterator<Item = Api> {
        Api::ALL.into_iter().filter(move |&api| self.contains(api))
    }
}

impl FromIterator<Api> for ApiSet {
    fn from_iter<I: IntoIterator<Item = Api>>(apis: I) -> Self {
        Self(apis.into_iter().fold(0, |set, api| set | 1 << api as u8))
    }
}

impl From<Vec<Api>> for ApiSet {
    fn from(apis: Vec<Api>) -> Self {
        apis.into_iter().collect()
    }
}

impl From<ApiSet> for Vec<Api> {
    fn from(apis: ApiSet) -> Self {
        apis.iter().collect()
    }
}

/// How an endpoint receives its API key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthStyle {
    Bearer,
    XApiKey,
    None,
}

/// What runs behind an endpoint; decides the defaults offered for a new one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Kind {
    OpenAi,
    Anthropic,
    Vllm,
    Sglang,
    LlamaCpp,
    Custom,
}

impl Kind {
    pub const fn default_base_url(self) -> Option<&'static str> {
        match self {
            Self::OpenAi => Some("https://api.openai.com/v1"),
            Self::Anthropic => Some("https://api.anthropic.com/v1"),
            Self::Vllm | Self::Sglang | Self::LlamaCpp | Self::Custom => None,
        }
    }

    /// `None`: the admin has to choose.
    pub const fn default_auth_style(self, has_api_key: bool) -> Option<AuthStyle> {
        match self {
            Self::OpenAi => Some(AuthStyle::Bearer),
            Self::Anthropic => Some(AuthStyle::XApiKey),
            Self::Vllm | Self::Sglang | Self::LlamaCpp if has_api_key => Some(AuthStyle::Bearer),
            Self::Vllm | Self::Sglang | Self::LlamaCpp => Some(AuthStyle::None),
            Self::Custom => None,
        }
    }

    /// `None`: the admin has to choose.
    pub fn default_apis(self) -> Option<ApiSet> {
        let apis: &[Api] = match self {
            Self::OpenAi => &[Api::Chat, Api::Completions, Api::Responses, Api::Embeddings],
            Self::Anthropic => &[Api::Messages],
            Self::Vllm | Self::Sglang | Self::LlamaCpp => &Api::ALL,
            Self::Custom => return None,
        };
        Some(apis.iter().copied().collect())
    }
}

/// One upstream server. Holds its credential, so it has no `Debug`.
pub struct Endpoint {
    pub id: i64,
    pub name: Box<str>,
    pub kind: Kind,
    /// Includes `/v1`.
    pub base_url: Url,
    pub credential: Option<(HeaderName, HeaderValue)>,
    pub apis: ApiSet,
    /// 0 is tried first.
    pub priority: i64,
    pub weight: u32,
    /// Requests running at once; `None` is unlimited.
    pub max_running: Option<NonZeroU32>,
    pub enabled: bool,
}

/// An endpoint that serves a model, with the model's name and prices there.
pub struct Route {
    pub endpoint: Arc<Endpoint>,
    pub upstream_name: Box<str>,
    pub prices: Prices,
}

pub struct Model {
    pub id: i64,
    pub provider_id: i64,
    pub public_name: Box<str>,
    pub display_name: Box<str>,
    pub description: Box<str>,
    /// Name of the provider.
    pub provider: Box<str>,
    pub routes: Vec<Route>,
}

/// Every published model.
#[derive(Default)]
pub struct Catalog {
    by_name: HashMap<Box<str>, Arc<Model>>,
}

impl Catalog {
    pub fn by_name(&self, public_name: &str) -> Option<&Arc<Model>> {
        self.by_name.get(public_name)
    }

    pub fn models(&self) -> impl Iterator<Item = &Arc<Model>> {
        self.by_name.values()
    }
}

impl FromIterator<Model> for Catalog {
    fn from_iter<I: IntoIterator<Item = Model>>(models: I) -> Self {
        Self {
            by_name: models
                .into_iter()
                .map(|model| (model.public_name.clone(), Arc::new(model)))
                .collect(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn api_sets_are_lists_in_json() {
        let set: ApiSet = serde_json::from_str(r#"["rerank","chat","chat"]"#).expect("valid");
        for api in Api::ALL {
            assert_eq!(
                set.contains(api),
                matches!(api, Api::Chat | Api::Rerank),
                "{api:?}"
            );
        }
        assert_eq!(
            serde_json::to_string(&set).expect("serialises"),
            r#"["chat","rerank"]"#
        );
        assert!(serde_json::from_str::<ApiSet>(r#"["images"]"#).is_err());
    }

    #[test]
    fn kinds_have_the_documented_names_and_defaults() {
        const ALL: &str = r#"["chat","completions","responses","messages","embeddings","rerank"]"#;
        for (name, base_url, auth_with_key, auth_without_key, apis) in [
            (
                "openai",
                r#""https://api.openai.com/v1""#,
                r#""bearer""#,
                r#""bearer""#,
                r#"["chat","completions","responses","embeddings"]"#,
            ),
            (
                "anthropic",
                r#""https://api.anthropic.com/v1""#,
                r#""x-api-key""#,
                r#""x-api-key""#,
                r#"["messages"]"#,
            ),
            ("vllm", "null", r#""bearer""#, r#""none""#, ALL),
            ("sglang", "null", r#""bearer""#, r#""none""#, ALL),
            ("llamacpp", "null", r#""bearer""#, r#""none""#, ALL),
            ("custom", "null", "null", "null", "null"),
        ] {
            let kind: Kind = serde_json::from_str(&format!("\"{name}\"")).expect(name);
            let defaults = (
                kind.default_base_url(),
                kind.default_auth_style(true),
                kind.default_auth_style(false),
                kind.default_apis(),
            );
            assert_eq!(
                serde_json::to_string(&defaults).expect("serialises"),
                format!("[{base_url},{auth_with_key},{auth_without_key},{apis}]"),
                "{name}"
            );
        }
    }
}
