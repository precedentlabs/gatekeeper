//! Published models and the endpoints that serve them, as the proxy sees them.

use std::{num::NonZeroU32, sync::Arc};

use foldhash::HashMap;
use http::{
    HeaderName, HeaderValue,
    header::{AUTHORIZATION, InvalidHeaderValue},
};
use reqwest::Url;
use serde::{Deserialize, Serialize};

use crate::{prices::Prices, store::assignments::Assignment};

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

/// How an endpoint receives its API key, or a user's token.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum AuthStyle {
    Bearer,
    XApiKey,
    None,
}

const X_API_KEY: HeaderName = HeaderName::from_static("x-api-key");

/// The header that carries `key`, if this style sends one. It is marked as sensitive.
pub fn credential(
    style: AuthStyle,
    key: &str,
) -> Result<Option<(HeaderName, HeaderValue)>, InvalidHeaderValue> {
    let (name, value) = match style {
        AuthStyle::Bearer => (
            AUTHORIZATION,
            HeaderValue::try_from(format!("Bearer {key}")),
        ),
        AuthStyle::XApiKey => (X_API_KEY, HeaderValue::from_str(key)),
        AuthStyle::None => return Ok(None),
    };
    let mut value = value?;
    value.set_sensitive(true);
    Ok(Some((name, value)))
}

/// What requests to an endpoint carry. May hold a secret, so it has no `Debug`.
pub enum Credential {
    None,
    /// The endpoint's own API key, for everyone.
    Shared(HeaderName, HeaderValue),
    /// The [`UserToken`] of whoever asks, in this style. The endpoint's own key is not here, so it
    /// cannot be sent instead.
    PerUser(AuthStyle),
}

/// A user's own token for a provider, ready to send. A secret, so it has no `Debug`.
pub struct UserToken {
    /// Of its row. Never reused, so it names the token's value.
    pub id: i64,
    bearer: Option<(HeaderName, HeaderValue)>,
    x_api_key: Option<(HeaderName, HeaderValue)>,
}

impl UserToken {
    pub fn new(id: i64, token: &str) -> Result<Self, InvalidHeaderValue> {
        Ok(Self {
            id,
            bearer: credential(AuthStyle::Bearer, token)?,
            x_api_key: credential(AuthStyle::XApiKey, token)?,
        })
    }

    /// The header that carries it, if this style sends one.
    pub fn header(&self, style: AuthStyle) -> Option<(HeaderName, HeaderValue)> {
        match style {
            AuthStyle::Bearer => self.bearer.clone(),
            AuthStyle::XApiKey => self.x_api_key.clone(),
            AuthStyle::None => None,
        }
    }
}

/// What runs behind an endpoint.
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

/// One upstream server. Holds its credential, so it has no `Debug`.
pub struct Endpoint {
    pub id: i64,
    pub name: Box<str>,
    pub kind: Kind,
    /// Without a query or fragment: [`Self::url`] appends to its path.
    pub base_url: Url,
    pub credential: Credential,
    pub apis: ApiSet,
    /// 0 is tried first.
    pub priority: i64,
    pub weight: u32,
    /// Requests running at once; `None` is unlimited.
    pub max_running: Option<NonZeroU32>,
    pub enabled: bool,
}

impl Endpoint {
    /// The address of `path`, such as `chat/completions`, below the base URL.
    pub fn url(&self, path: &str) -> Url {
        let mut url = self.base_url.clone();
        url.set_path(&format!("{}/{path}", url.path().trim_end_matches('/')));
        url
    }
}

/// An endpoint that serves a model, with the model's name there.
pub struct Route {
    pub endpoint: Arc<Endpoint>,
    pub upstream_name: Box<str>,
}

#[derive(Clone)]
pub struct Model {
    pub id: i64,
    pub provider_id: i64,
    pub public_name: Box<str>,
    pub display_name: Box<str>,
    pub description: Box<str>,
    /// Name of the provider.
    pub provider: Box<str>,
    /// Requests carry the user's own token for this provider.
    pub per_user_token: bool,
    /// Whichever endpoint answers.
    pub prices: Prices,
    pub routes: Arc<[Route]>,
    /// `None` for a model of the realm's own.
    pub global: Option<Global>,
}

/// What a global model of a tenant is at the service, by the service's ids.
#[derive(Clone)]
pub struct Global {
    pub provider_id: i64,
    pub model_id: i64,
    pub assignment: Arc<Assignment>,
}

impl Model {
    /// What it can be asked through one of its enabled endpoints.
    pub fn apis(&self) -> ApiSet {
        let enabled = self.routes.iter().filter(|route| route.endpoint.enabled);
        enabled
            .flat_map(|route| route.endpoint.apis.iter())
            .collect()
    }

    /// The id of the provider at the owner of its endpoints, by which their balancer knows it.
    pub fn pool(&self) -> i64 {
        let global = self.global.as_ref();
        global.map_or(self.provider_id, |global| global.provider_id)
    }

    /// This model of the service as a tenant has it. The ids are those of the tenant for the model
    /// and its provider.
    #[must_use]
    pub fn assigned(&self, [id, provider_id]: [i64; 2], assignment: &Arc<Assignment>) -> Self {
        Self {
            id,
            provider_id,
            global: Some(Global {
                provider_id: self.provider_id,
                model_id: self.id,
                assignment: Arc::clone(assignment),
            }),
            ..self.clone()
        }
    }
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

    /// Adds a global model, unless an own one has its name.
    pub fn add_global(&mut self, model: Model) {
        let entry = self.by_name.entry(model.public_name.clone());
        entry.or_insert_with(|| Arc::new(model));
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
    fn kinds_have_the_documented_names() {
        let names = r#"["openai","anthropic","vllm","sglang","llamacpp","custom"]"#;
        let kinds: Vec<Kind> = serde_json::from_str(names).expect("the documented names");
        let expected = [
            Kind::OpenAi,
            Kind::Anthropic,
            Kind::Vllm,
            Kind::Sglang,
            Kind::LlamaCpp,
            Kind::Custom,
        ];
        assert_eq!(kinds, expected);
    }
}
