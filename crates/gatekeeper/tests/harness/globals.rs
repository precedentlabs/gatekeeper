//! The service with a global provider and two tenants, to which it can be assigned.

use std::sync::Arc;

use gatekeeper::{catalog::Api, config::Config, ssh::Timing, state::AppState};
use gk_policy::{BlockSettings, Counted, Spent, Target};
use serde_json::{Value, json};

use super::{
    Client, Server,
    gateway::{self, Gateway},
    management::{get, post, put},
    upstream::Upstream,
    write,
};

/// Of the server. Its months do not begin with those of UTC.
pub const ZONE: &str = "Asia/Tokyo";

/// The service with the provider `openai`, whose models `mini` and `large` are at one endpoint,
/// and the tenants `a` and `b`, to which nothing is assigned.
pub struct Setup {
    /// Of the service.
    pub gateway: Box<Gateway>,
    pub upstream: Upstream,
    pub endpoint: i64,
    pub b: Arc<AppState>,
    pub mini: i64,
    pub large: i64,
    /// A service admin.
    pub anna: Client,
    /// The admin of `a`.
    pub alice: Client,
    /// The admin of `b`.
    pub bert: Client,
}

impl Setup {
    pub async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    pub async fn start_with(change: impl FnOnce(&mut Config)) -> Self {
        let server = Server::start_with(Timing::default(), |config| {
            ZONE.clone_into(&mut config.timezone);
            change(config);
        });
        let server = server.await;
        let b = server.tenant("b").await;
        let service = server.realm("service");
        let gateway = Gateway::in_realm(server, service, "openai").await;
        let upstream = Upstream::start().await;
        let speaks_chat = |endpoint: &mut gatekeeper::store::providers::EndpointUpdate<'_>| {
            endpoint.apis = std::iter::once(Api::Chat).collect();
        };
        let endpoint = gateway
            .endpoint("rack-7", upstream.address, speaks_chat)
            .await;
        Self {
            mini: gateway.model("mini", &[endpoint]).await,
            large: gateway.model("large", &[endpoint]).await,
            anna: gateway.server.connect("service/anna", true).await,
            alice: gateway.server.connect("a/alice", true).await,
            bert: gateway.server.connect("b/bert", true).await,
            gateway: Box::new(gateway),
            upstream,
            endpoint,
            b,
        }
    }

    /// Assigns `openai` with all its models to the tenant, on the usual [`terms`] with these
    /// `changes`.
    pub async fn assign(&self, slug: &str, changes: Value) {
        let mut terms = terms(&json!("all"));
        for (field, value) in changes.as_object().expect("terms") {
            terms[field] = value.clone();
        }
        let path = format!("{}/{}", assignments(slug), self.gateway.provider);
        put(&self.anna, &path, &terms).await;
    }

    /// Connects bob of the tenant, who may use all models of `openai`, which is assigned.
    pub async fn bob(&self, slug: &str, admin: &Client) -> Client {
        let login = format!("{slug}/bob");
        let user_id = self.gateway.server.user(&login).await;
        grant(admin, user_id, &assigned(admin).await[0]["id"]).await;
        self.gateway.server.connect(&login, false).await
    }

    /// Lets the month in which the use of `a` is counted not end during the test.
    pub fn start_endless_month(&self) {
        let provider = self.gateway.provider;
        let month = "9000-01".parse().expect("a month");
        let counters = &self.gateway.server.state().counters;
        counters.restore(Counted::Assigned { provider }, month, Spent::default());
    }

    /// Changes columns of every global endpoint.
    pub async fn set_endpoints(&self, columns: &'static str) {
        write(&self.gateway.state, move |t| {
            Ok(t.execute(&format!("UPDATE endpoint SET {columns}"), [])?)
        })
        .await;
        self.gateway.reload().await;
    }
}

/// A provider as a form sends it.
pub fn provider_named(name: &str) -> Value {
    json!({"name": name, "per_user_token": false, "tokens_on_new_host": null})
}

/// Lets the user ask for every model of the provider, 100 times a minute.
pub async fn grant(admin: &Client, user_id: i64, provider_id: &Value) {
    let user = gateway::settings(|s| s.rpm = Some(gateway::max(100)));
    grant_with(admin, user_id, user, provider_id).await;
}

/// Stores a policy: the user, with these settings, may ask for every model of the provider.
pub async fn grant_with(admin: &Client, user_id: i64, user: BlockSettings, provider_id: &Value) {
    let provider_id = provider_id.as_i64().expect("an id");
    let provider = gateway::settings(|s| s.all_models = true);
    let blocks = vec![
        (Target::User { user_id }, user),
        (Target::Provider { provider_id }, provider),
    ];
    let policy = gateway::policy(blocks, &[(0, 1)]);
    post(admin, "admin/policies", &json!(policy)).await;
}

/// Adds an own provider with a published model at `upstream`. Returns the ids of the provider
/// and the endpoint.
pub async fn own_model(admin: &Client, name: &str, upstream: &Upstream) -> [Value; 2] {
    let provider = provider_named("own");
    let provider = post(admin, "admin/providers", &provider).await["id"].take();
    let endpoint = json!({
        "provider_id": provider, "name": "gpu", "kind": "vllm",
        "base_url": format!("http://{}/v1", upstream.address), "auth_style": "none",
        "apis": ["chat", "responses"], "priority": 0, "weight": 1, "max_running": null,
        "enabled": true,
    });
    let endpoint = post(admin, "admin/endpoints", &endpoint).await["id"].take();
    let mut model = unpriced(name, provider.as_i64().expect("an id"), true);
    model["endpoints"] = json!([{"endpoint_id": endpoint, "upstream_name": name}]);
    post(admin, "admin/models", &model).await;
    [provider, endpoint]
}

/// The path of the assignments of a tenant.
pub fn assignments(slug: &str) -> String {
    format!("service/tenants/{slug}/assignments")
}

/// Unlimited.
pub fn terms(models: &Value) -> Value {
    json!({
        "models": models, "rpm": "unlimited", "concurrency": "unlimited",
        "budget": "unlimited", "tokens_in": "unlimited", "tokens_out": "unlimited",
        "class": "low", "warn_percent": 80,
    })
}

pub async fn assigned(admin: &Client) -> Value {
    get(admin, "admin/assigned-providers").await
}

/// A new model of a provider, as a form sends it.
pub fn unpriced(name: &str, provider_id: i64, published: bool) -> Value {
    json!({
        "provider_id": provider_id, "public_name": name, "display_name": name,
        "description": "", "published": published, "endpoints": [],
    })
}
