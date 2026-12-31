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

/// Fixed routes below an endpoint's base URL, pre-computed once on [`Endpoint`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EndpointRoute {
    ChatCompletions,
    Completions,
    Responses,
    Messages,
    Embeddings,
    Rerank,
    CountTokens,
    Models,
}

impl EndpointRoute {
    pub const fn path(self) -> &'static str {
        match self {
            Self::ChatCompletions => "chat/completions",
            Self::Completions => "completions",
            Self::Responses => "responses",
            Self::Messages => "messages",
            Self::Embeddings => "embeddings",
            Self::Rerank => "rerank",
            Self::CountTokens => "messages/count_tokens",
            Self::Models => "models",
        }
    }
}

/// Pre-computed URLs for an endpoint's base and every fixed [`EndpointRoute`].
pub struct EndpointUrls {
    base: Url,
    chat_completions: Url,
    completions: Url,
    responses: Url,
    messages: Url,
    embeddings: Url,
    rerank: Url,
    count_tokens: Url,
    models: Url,
}

impl EndpointUrls {
    /// Pre-computes route URLs from `base`, which must have no query or fragment.
    pub fn new(base: Url) -> Self {
        Self {
            chat_completions: join_path(&base, EndpointRoute::ChatCompletions.path()),
            completions: join_path(&base, EndpointRoute::Completions.path()),
            responses: join_path(&base, EndpointRoute::Responses.path()),
            messages: join_path(&base, EndpointRoute::Messages.path()),
            embeddings: join_path(&base, EndpointRoute::Embeddings.path()),
            rerank: join_path(&base, EndpointRoute::Rerank.path()),
            count_tokens: join_path(&base, EndpointRoute::CountTokens.path()),
            models: join_path(&base, EndpointRoute::Models.path()),
            base,
        }
    }

    const fn base(&self) -> &Url {
        &self.base
    }

    const fn route(&self, route: EndpointRoute) -> &Url {
        match route {
            EndpointRoute::ChatCompletions => &self.chat_completions,
            EndpointRoute::Completions => &self.completions,
            EndpointRoute::Responses => &self.responses,
            EndpointRoute::Messages => &self.messages,
            EndpointRoute::Embeddings => &self.embeddings,
            EndpointRoute::Rerank => &self.rerank,
            EndpointRoute::CountTokens => &self.count_tokens,
            EndpointRoute::Models => &self.models,
        }
    }
}

fn join_path(base: &Url, path: &str) -> Url {
    let mut url = base.clone();
    url.set_path(&format!("{}/{path}", url.path().trim_end_matches('/')));
    url
}

/// One upstream server. Holds its credential, so it has no `Debug`.
pub struct Endpoint {
    pub id: i64,
    pub name: Box<str>,
    pub kind: Kind,
    /// Pre-computed base (without query or fragment) and fixed route addresses.
    pub urls: EndpointUrls,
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
    /// The base URL, without a query or fragment.
    pub const fn base_url(&self) -> &Url {
        self.urls.base()
    }

    /// The pre-computed address of `route` below the base URL.
    pub const fn url(&self, route: EndpointRoute) -> &Url {
        self.urls.route(route)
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
pub mod testing {
    use super::*;

    pub fn endpoint(url: &str) -> Endpoint {
        Endpoint {
            id: 1,
            name: "ep".into(),
            kind: Kind::OpenAi,
            urls: EndpointUrls::new(url.parse().expect("valid url")),
            credential: Credential::None,
            apis: ApiSet::default(),
            priority: 0,
            weight: 1,
            max_running: None,
            enabled: true,
        }
    }

    pub fn model(routes: Arc<[Route]>) -> Model {
        Model {
            id: 1,
            provider_id: 1,
            public_name: "m".into(),
            display_name: "m".into(),
            description: "".into(),
            provider: "p".into(),
            per_user_token: false,
            prices: Prices::default(),
            routes,
            global: None,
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

    #[test]
    fn endpoint_urls_precompute_all_routes() {
        let cases = [
            (
                "no trailing slash",
                "http://upstream/v1",
                "http://upstream/v1/",
            ),
            (
                "trailing slash",
                "http://upstream/v1/",
                "http://upstream/v1/",
            ),
            ("root without slash", "http://upstream", "http://upstream/"),
            ("root with slash", "http://upstream/", "http://upstream/"),
            (
                "nested prefix",
                "https://api.example.com/openai/v1",
                "https://api.example.com/openai/v1/",
            ),
        ];
        let routes = [
            (EndpointRoute::ChatCompletions, "chat/completions"),
            (EndpointRoute::Completions, "completions"),
            (EndpointRoute::Responses, "responses"),
            (EndpointRoute::Messages, "messages"),
            (EndpointRoute::Embeddings, "embeddings"),
            (EndpointRoute::Rerank, "rerank"),
            (EndpointRoute::CountTokens, "messages/count_tokens"),
            (EndpointRoute::Models, "models"),
        ];
        for (case, base, prefix) in cases {
            let parsed: Url = base.parse().expect("valid URL");
            let urls = EndpointUrls::new(parsed.clone());
            assert_eq!(urls.base(), &parsed, "{case}: base");
            for (route, suffix) in routes {
                assert_eq!(
                    urls.route(route).as_str(),
                    format!("{prefix}{suffix}"),
                    "{case}: {route:?}"
                );
            }
        }
    }
}
