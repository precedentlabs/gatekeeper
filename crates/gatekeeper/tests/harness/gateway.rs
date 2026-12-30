//! A pool of endpoints, its models and who may use them.

use std::{net::SocketAddr, num::NonZeroU32, sync::Arc};

use gatekeeper::{
    audit::Actor,
    catalog::{Api, AuthStyle, Kind},
    config::Config,
    prices::Prices,
    ssh::Timing,
    state::AppState,
    store::{
        audit::Stream,
        groups::{self, GroupUpdate},
        models::{self, ModelUpdate, ServedBy},
        policies,
        prices::{self, PriceRow},
        providers::{self, ApiKeyUpdate, EndpointUpdate, OnNewHost, TokenOptions},
        user_tokens::{self, NewToken},
    },
};
use gk_policy::{Block, BlockSettings, Edge, Limit, Policy, Spent, Target};
use http::Method;
use jiff::Timestamp;
use reqwest::RequestBuilder;
use rusqlite::Transaction;
use serde_json::{Value, json};
use tokio::task::JoinHandle;
use uuid::Uuid;

use super::{
    Client, Server, until,
    upstream::{Gate, Reply, Upstream, gate},
    write,
};

/// The head of an event stream.
pub const STREAM: &[(&str, &str)] = &[("content-type", "text/event-stream")];

/// Of [`Gateway::model`], in micro-USD per million tokens.
pub const PRICES: Prices = Prices {
    input: Some(1_000_000),
    cache_read: Some(100_000),
    cache_write: Some(2_000_000),
    output: Some(10_000_000),
};

pub struct Gateway {
    pub server: Server,
    /// The realm of the endpoints, models and policies.
    pub state: Arc<AppState>,
    pub provider: i64,
}

impl Gateway {
    pub async fn start() -> Self {
        Self::start_with(|_| {}).await
    }

    pub async fn start_with(change: impl FnOnce(&mut Config)) -> Self {
        let server = Server::start_with(Timing::default(), change).await;
        let state = Arc::clone(server.state());
        Self::in_realm(server, state, "pool").await
    }

    /// A new provider in a realm of the server.
    pub async fn in_realm(server: Server, state: Arc<AppState>, provider: &'static str) -> Self {
        let create = |t: &Transaction<'_>| {
            providers::create(t, Timestamp::now(), Actor::default(), provider, None)
        };
        let provider = write(&state, create).await;
        Self {
            server,
            state,
            provider,
        }
    }

    pub async fn stop(self) {
        self.server.stop().await;
    }

    /// The same gateway after a restart of its server, for the first tenant only.
    pub async fn restart(self) -> Self {
        drop(self.state);
        let server = self.server.restart(|_| ()).await;
        Self {
            state: Arc::clone(server.state()),
            server,
            provider: self.provider,
        }
    }

    /// Call it after a write that changes what requests may do.
    pub async fn reload(&self) {
        self.state.reload().await.expect("reloads");
    }

    /// An endpoint that speaks every API and wants the key `sk-own`.
    pub async fn endpoint(
        &self,
        name: &'static str,
        address: SocketAddr,
        change: impl FnOnce(&mut EndpointUpdate<'_>) + Send + 'static,
    ) -> i64 {
        let (provider, cipher) = (self.provider, Arc::clone(&self.state.cipher));
        let id = write(&self.state, move |t| {
            let base_url = format!("http://{address}/v1");
            let api_key = ApiKeyUpdate::Set {
                api_key: "sk-own",
                cipher: &cipher,
            };
            let mut endpoint = endpoint_update(name, &base_url, api_key);
            change(&mut endpoint);
            providers::create_endpoint(t, Timestamp::now(), Actor::default(), provider, &endpoint)
        });
        id.await
    }

    /// Takes one endpoint out of use.
    pub async fn disable(&self, name: &'static str, address: SocketAddr, id: i64) {
        write(&self.state, move |t| {
            let base_url = format!("http://{address}/v1");
            let mut update = endpoint_update(name, &base_url, ApiKeyUpdate::Keep);
            update.enabled = false;
            providers::update_endpoint(t, Timestamp::now(), Actor::default(), id, &update)
        })
        .await;
        self.reload().await;
    }

    /// A published model called `up/<name>` upstream, for [`PRICES`].
    pub async fn model(&self, name: &'static str, endpoints: &[i64]) -> i64 {
        let provider = self.provider;
        let served_by = |&endpoint_id| ServedBy {
            endpoint_id,
            upstream_name: format!("up/{name}"),
        };
        let served_by = endpoints.iter().map(served_by).collect();
        let model = write(&self.state, move |t| {
            let model = ModelUpdate {
                public_name: name.to_owned(),
                display_name: format!("{name} (shown)"),
                description: format!("About {name}."),
                published: true,
                endpoints: served_by,
            };
            models::create(t, Timestamp::now(), Actor::default(), provider, &model)
        });
        let model = model.await;
        self.set_prices(model, PRICES).await;
        model
    }

    pub async fn set_prices(&self, model_id: i64, prices: Prices) {
        let row = PriceRow { model_id, prices };
        write(&self.state, move |t| {
            prices::put(t, Timestamp::now(), Actor::default(), &[row])
        })
        .await;
        self.reload().await;
    }

    /// Adds a policy with links between blocks named by their position.
    pub async fn policy(
        &self,
        blocks: Vec<(Target, BlockSettings)>,
        links: &[(usize, usize)],
    ) -> Uuid {
        let policy = policy(blocks, links);
        let id = write(&self.state, move |t| {
            policies::create(t, Timestamp::now(), Actor::default(), policy)
        })
        .await;
        self.reload().await;
        id
    }

    /// The provider with all its models.
    pub fn pool(&self) -> (Target, BlockSettings) {
        let provider_id = self.provider;
        let settings = BlockSettings {
            all_models: true,
            ..BlockSettings::default()
        };
        (Target::Provider { provider_id }, settings)
    }

    /// Connects a user who may use every model within `settings`.
    pub async fn user(&self, name: &str, settings: BlockSettings) -> Client {
        let user_id = self.server.user(name).await;
        let user = (Target::User { user_id }, settings);
        self.policy(vec![user, self.pool()], &[(0, 1)]).await;
        self.server.connect(name, false).await
    }

    /// A new group of these users, who are created when there are none.
    pub async fn group(&self, name: &'static str, members: [&str; 2]) -> i64 {
        let mut user_ids = Vec::with_capacity(members.len());
        for member in members {
            user_ids.push(self.server.user(member).await);
        }
        write(&self.state, move |t| {
            let name = name.to_owned();
            let group = GroupUpdate { name, user_ids };
            groups::create(t, Timestamp::now(), Actor::default(), &group)
        })
        .await
    }

    /// Sets what the user's monthly limits have counted, in January 9000: a month that does not
    /// end during the test. All that is counted later counts in it too.
    pub async fn set_spent(&self, name: &str, spent: Spent) {
        let user_id = self.server.user(name).await;
        let (live, counters) = (self.state.live.load_full(), &self.state.counters);
        let access = live.policy.describe(counters, user_id, Timestamp::now());
        let paths = access.iter().flat_map(|model| &model.paths);
        for limit in paths.flat_map(|path| &path.monthly) {
            counters.restore(limit.of, "9000-01".parse().expect("a month"), spent);
        }
    }

    /// The usage records, once there are `count`. They are stored in the order of the requests' ends.
    pub async fn usage(&self, count: usize) -> Vec<Value> {
        usage(&self.state, count).await
    }

    /// The last of exactly `count` usage records, as [`row`] shows it.
    pub async fn last_usage(&self, count: usize) -> String {
        let rows = self.usage(count).await;
        assert_eq!(rows.len(), count, "{rows:?}");
        row(&rows[count - 1])
    }

    /// Requests running at the endpoint, and those that count for the user.
    pub fn running(&self, endpoint: i64, user: i64) -> (u32, usize) {
        let state = &self.state;
        let live = state.live.load();
        let access = live
            .policy
            .describe(&state.counters, user, Timestamp::now());
        let paths = access.iter().flat_map(|model| &model.paths);
        let used = paths.filter_map(|path| path.concurrency).map(|c| c.used);
        (state.balancer.load(endpoint).running, used.sum())
    }

    pub async fn waiting(&self, count: usize) {
        let balancer = &self.state.balancer;
        until("a waiting request", async || {
            (balancer.waiting(self.provider) == count).then_some(())
        })
        .await;
    }
}

/// [`Gateway::usage`] of any tenant.
pub async fn usage(state: &AppState, count: usize) -> Vec<Value> {
    until("a usage record", async || {
        let tenant = state.tenant();
        let lines = write(state, move |t| {
            Ok(Stream::Usage
                .lines_after(t, tenant.as_deref(), 0)?
                .map(|chunk| chunk.lines))
        });
        let lines = lines.await.unwrap_or_default();
        let lines = lines.split(|&byte| byte == b'\n').filter(|l| !l.is_empty());
        let rows: Vec<Value> = lines
            .map(|line| serde_json::from_slice(line).expect("JSON"))
            .collect();
        (rows.len() >= count).then_some(rows)
    })
    .await
}

/// `<api> <status> <error> <input>/<cache read>/<cache write>/<output> <nano-USD>`, with `~`
/// in front of estimated tokens.
pub fn row(row: &Value) -> String {
    let estimated = if row["estimated"] == true { "~" } else { "" };
    format!(
        "{} {} {} {estimated}{}/{}/{}/{} {}",
        row["api"].as_str().expect("text"),
        row["status"],
        row["error_code"].as_str().unwrap_or("-"),
        row["tok_in"],
        row["tok_cache_read"],
        row["tok_cache_write"],
        row["tok_out"],
        row["cost_nusd"]
    )
}

/// The names in `/v1/models`, which `/me/models` has to list too.
pub async fn listed(client: &Client) -> Vec<String> {
    let names = async |path: &str, list: &str, name: &str| {
        let (status, body) = text(client.request(Method::GET, path)).await;
        assert_eq!(status, 200, "{path}: {body}");
        let body: Value = serde_json::from_str(&body).expect("JSON");
        let models = body.pointer(list).and_then(Value::as_array);
        let models = models.expect("a list").iter();
        let mut names: Vec<_> = models
            .map(|model| model[name].as_str().expect("text").to_owned())
            .collect();
        names.sort_unstable();
        names
    };
    let v1 = names("/v1/models", "/data", "id").await;
    let me = names("/gatekeeper/api/me/models", "", "public_name").await;
    assert_eq!(v1, me);
    v1
}

/// The answer to `GET /models` of an endpoint with these models.
pub fn list(names: &[&str]) -> Reply {
    let data: Vec<_> = names.iter().map(|name| json!({"id": name})).collect();
    status(200).send(json!({"data": data}).to_string())
}

/// Turns the per-user token switch of the provider on or off.
pub async fn require_tokens(state: &AppState, provider_id: i64, per_user_token: bool) {
    let options = TokenOptions {
        per_user_token,
        tokens_on_new_host: Some(OnNewHost::Delete),
    };
    write(state, move |t| {
        let (now, actor) = (Timestamp::now(), Actor::default());
        providers::set_token_options(t, now, actor, provider_id, options)
    })
    .await;
    state.reload().await.expect("reloads");
}

/// A provider that requires user tokens, with `models` at one endpoint. alice may use them.
pub async fn token_gateway(models: &[&'static str]) -> (Gateway, Upstream, Client) {
    let gateway = Gateway::start().await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    for name in models {
        gateway.model(name, &[gpu]).await;
    }
    require_tokens(&gateway.state, gateway.provider, true).await;
    let alice = gateway.user("alice", BlockSettings::default()).await;
    (gateway, upstream, alice)
}

/// Gives the user a token of their own for the provider.
pub async fn set_token(state: &AppState, user_id: i64, provider_id: i64, token: &'static str) {
    let cipher = Arc::clone(&state.cipher);
    write(state, move |t| {
        let new = NewToken {
            user_id,
            provider_id,
            token,
        };
        user_tokens::set(t, Timestamp::now(), Actor::default(), &cipher, &new)
    })
    .await;
    state.reload().await.expect("reloads");
}

pub fn settings(change: impl FnOnce(&mut BlockSettings)) -> BlockSettings {
    let mut settings = BlockSettings::default();
    change(&mut settings);
    settings
}

/// A chat request; `fields` start with a comma.
pub fn chat(client: &Client, model: &str, fields: &str) -> RequestBuilder {
    client
        .request(Method::POST, "/v1/chat/completions")
        .body(format!(r#"{{"model":"{model}"{fields}}}"#))
}

/// The status and the whole body.
pub async fn text(request: RequestBuilder) -> (u16, String) {
    let answer = request.send().await.expect("an answer");
    let status = answer.status().as_u16();
    (status, answer.text().await.expect("a complete body"))
}

pub const OK: &str = r#"{"usage":{"prompt_tokens":1,"completion_tokens":1}}"#;

/// Of the messages API, with a different number for each kind of token.
pub const MESSAGE: &str = r#"{"usage":{"input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":4}}"#;

pub fn ok() -> Reply {
    Reply::default().head(200, &[]).send(OK)
}

/// The same once the gate opens.
pub fn ok_after(gate: &Gate) -> Reply {
    Reply::default().wait(gate).head(200, &[]).send(OK)
}

pub fn status(status: u16) -> Reply {
    Reply::default().head(status, &[])
}

pub fn max(limit: u32) -> Limit {
    Limit::Max(limit.try_into().expect("above 0"))
}

/// Sends it in the background.
pub fn spawn(request: RequestBuilder) -> JoinHandle<(u16, String)> {
    tokio::spawn(text(request))
}

pub async fn running(upstream: &Upstream, count: usize) {
    until("the endpoint", async || {
        (upstream.running() == count).then_some(())
    })
    .await;
}

/// An endpoint with one slot, which `alice` holds until the gate opens.
pub struct Busy {
    pub gateway: Gateway,
    pub upstream: Upstream,
    pub endpoint: i64,
    pub alice: Client,
    pub gate: Gate,
    pub holder: JoinHandle<(u16, String)>,
}

impl Busy {
    pub async fn start() -> Self {
        let gateway = Gateway::start().await;
        let upstream = Upstream::start().await;
        let endpoint = gateway.endpoint("gpu", upstream.address, one_slot).await;
        gateway.model("m", &[endpoint]).await;
        let alice = gateway.user("alice", BlockSettings::default()).await;
        let gate = gate();
        upstream.script(ok_after(&gate));
        let holder = spawn(chat(&alice, "m", r#","who":"alice""#));
        running(&upstream, 1).await;
        Self {
            gateway,
            upstream,
            endpoint,
            alice,
            gate,
            holder,
        }
    }
}

fn endpoint_update<'a>(
    name: &'a str,
    base_url: &'a str,
    api_key: ApiKeyUpdate<'a>,
) -> EndpointUpdate<'a> {
    EndpointUpdate {
        name,
        kind: Kind::Vllm,
        base_url,
        api_key,
        auth_style: AuthStyle::Bearer,
        apis: Api::ALL.into_iter().collect(),
        priority: 0,
        weight: NonZeroU32::MIN,
        max_running: None,
        enabled: true,
    }
}

/// For [`Gateway::endpoint`].
pub fn one_slot(endpoint: &mut EndpointUpdate<'_>) {
    endpoint.max_running = Some(NonZeroU32::MIN);
}

/// A new policy with links between blocks named by their position.
pub fn policy(blocks: Vec<(Target, BlockSettings)>, links: &[(usize, usize)]) -> Policy {
    let blocks: Vec<Block> = blocks
        .into_iter()
        .map(|(target, settings)| Block {
            id: Uuid::new_v4(),
            target,
            settings,
            x: 0.0,
            y: 0.0,
        })
        .collect();
    let link = |&(from, to): &(usize, usize)| Edge {
        from: blocks[from].id,
        to: blocks[to].id,
    };
    Policy {
        id: Uuid::nil(),
        name: Uuid::new_v4().to_string(),
        timezone: "UTC".to_owned(),
        enabled: true,
        sort: 0,
        version: 0,
        edges: links.iter().map(link).collect(),
        blocks,
    }
}
