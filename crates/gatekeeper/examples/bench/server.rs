//! The server with a few users who may do everything, whose logins it leaves in a folder.

use std::{
    fs,
    io::{self, BufRead as _, Write as _},
    net::Ipv4Addr,
    num::NonZeroU32,
    path::Path,
    thread,
};

use gatekeeper::{
    audit::Actor,
    catalog::{Api, AuthStyle, Kind},
    config::Config,
    error::ApiError,
    server::{self, FirstTenant, Running},
    state::AppState,
    store::{
        assignments::{self, AssignmentUpdate, Models},
        keys::{self, NewKey},
        mirror,
        models::{self, ModelUpdate, ServedBy},
        policies,
        providers::{self, ApiKeyUpdate, EndpointUpdate},
        users,
    },
};
use gk_client::profile::Profile;
use gk_policy::{Block, BlockSettings, Edge, Limit, Policy, Qos, Target};
use gk_proto::{crypto, login};
use jiff::Timestamp;
use rusqlite::Transaction;
use russh::keys::{PrivateKey, ssh_key::LineEnding};
use tokio::{net::TcpListener, runtime::Handle, sync::mpsc};
use uuid::Uuid;

use crate::{Answer, load::USERS};

/// Answers each line of standard input with the time its threads have worked, in microseconds, and
/// ends with standard input.
pub async fn serve(dir: &Path, model_server: &str) -> anyhow::Result<()> {
    let free = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await?;
    let listen = free.local_addr()?;
    drop(free);
    let mut config = Config::new(listen.to_string().parse()?);
    config.listen = listen;
    let config = config.resolved(&dir.join("gatekeeper.toml"));
    let tenant = FirstTenant {
        slug: "bench",
        name: "Bench",
    };
    server::create(&config, &tenant)?;
    let running = server::start(config).await?;
    fill(&running, dir, tenant.slug, model_server).await?;
    writeln!(io::stdout(), "ready")?;

    let (sender, mut lines) = mpsc::channel(1);
    // Not on the blocking pool, which the runtime would wait for.
    thread::spawn(move || {
        let lines = io::stdin().lock().lines();
        lines
            .map_while(Result::ok)
            .try_for_each(|_| sender.blocking_send(()))
    });
    while lines.recv().await.is_some() {
        writeln!(io::stdout(), "{}", worked())?;
    }
    running.shutdown().await
}

/// Busy time of Tokio async workers only (`RuntimeMetrics`). Work offloaded to the blocking pool
/// (SQLite, parsing and rendering large bodies) appears in `first byte ms`, `whole ms`, and
/// `requests/s`, not here.
fn worked() -> u128 {
    let metrics = Handle::current().metrics();
    let workers = 0..metrics.num_workers();
    let times = workers.map(|worker| metrics.worker_total_busy_duration(worker).as_micros());
    times.sum()
}

#[expect(
    clippy::disallowed_methods,
    reason = "nothing else runs while a file is written"
)]
async fn fill(running: &Running, dir: &Path, slug: &str, model_server: &str) -> anyhow::Result<()> {
    let mut public_keys = Vec::with_capacity(USERS);
    for user in 0..USERS {
        let key: PrivateKey = crypto::generate_key()?;
        fs::write(
            dir.join(format!("key{user}")),
            key.to_openssh(LineEnding::LF)?,
        )?;
        let address = running.address();
        let profile = Profile {
            id: "bench".to_owned(),
            name: "Bench".to_owned(),
            server_host: address.ip().to_string(),
            server_port: address.port(),
            host_fingerprint: running.tenants().service.state.shared.host_fingerprint,
            username: login::format(slug, &format!("user{user}")),
            key_path: "unused".into(),
            bind_addr: Ipv4Addr::LOCALHOST.into(),
            bind_port: 0,
            is_admin: false,
            connect_on_start: false,
        };
        let profile = serde_json::to_vec(&profile)?;
        fs::write(dir.join(format!("profile{user}")), profile)?;
        public_keys.push(key.public_key().clone());
    }
    let base_url = format!("http://{model_server}/v1");
    add_global(&running.tenants().service.state, slug, &base_url).await?;
    let add = move |t: &Transaction<'_>| {
        let (at, by) = (Timestamp::now(), Actor::default());
        let provider_id = providers::create(t, at, by, "bench", None)?;
        let endpoint_id = providers::create_endpoint(t, at, by, provider_id, &endpoint(&base_url))?;
        let own = Answer::ALL
            .into_iter()
            .filter(|&answer| answer != Answer::ProseError)
            .map(|answer| (answer.model(), answer.model()))
            .chain([("rewrite", Answer::Short.model())]);
        for (public_name, upstream_name) in own {
            let model = model(endpoint_id, public_name, upstream_name);
            models::create(t, at, by, provider_id, &model)?;
        }
        let mut providers = vec![provider_id];
        providers.extend(mirror::list(t)?.into_iter().map(|mirrored| mirrored.id));
        for (sort, public_key) in (0..).zip(&public_keys) {
            let name = format!("user{sort}");
            let user_id = users::create(t, at, by, (&name, &name, None), None)?;
            let key = NewKey {
                name: "bench",
                public_key,
                is_admin: false,
            };
            keys::add(t, at, by, user_id, &key)?;
            policies::create(t, at, by, policy(name, sort, user_id, &providers))?;
        }
        Ok::<_, ApiError>(())
    };
    let tenant = running.tenants().get(slug);
    let state = &tenant.ok_or(ApiError::NotFound)?.state;
    state.db.write(add).await?;
    Ok(state.reload().await?)
}

async fn add_global(service: &AppState, slug: &str, base_url: &str) -> anyhow::Result<()> {
    let url = base_url.to_owned();
    let slug = slug.to_owned();
    let add = move |t: &Transaction<'_>| {
        let (at, by) = (Timestamp::now(), Actor::default());
        let provider_id = providers::create(t, at, by, "global", None)?;
        let endpoint_id = providers::create_endpoint(t, at, by, provider_id, &endpoint(&url))?;
        let name = Answer::ProseError.model();
        models::create(t, at, by, provider_id, &model(endpoint_id, name, name))?;
        let terms = AssignmentUpdate {
            models: Models::All,
            rpm: Limit::Unlimited,
            concurrency: Limit::Unlimited,
            budget: Limit::Unlimited,
            tokens_in: Limit::Unlimited,
            tokens_out: Limit::Unlimited,
            class: Qos::Normal,
            warn_percent: 80,
        };
        assignments::put(t, at, by, (&slug, provider_id), &terms)
    };
    service.db.write(add).await?;
    Ok(service.reload().await?)
}

fn model(endpoint_id: i64, public_name: &str, upstream_name: &str) -> ModelUpdate {
    ModelUpdate {
        public_name: public_name.to_owned(),
        display_name: public_name.to_owned(),
        description: String::new(),
        published: true,
        endpoints: vec![ServedBy {
            endpoint_id,
            upstream_name: upstream_name.to_owned(),
        }],
    }
}

fn endpoint(base_url: &str) -> EndpointUpdate<'_> {
    EndpointUpdate {
        name: "bench",
        kind: Kind::OpenAi,
        base_url,
        api_key: ApiKeyUpdate::Remove,
        auth_style: AuthStyle::None,
        apis: std::iter::once(Api::Chat).collect(),
        priority: 0,
        weight: NonZeroU32::MIN,
        max_running: None,
        enabled: true,
    }
}

/// Counts requests at two places, but never refuses one.
fn policy(name: String, sort: i64, user_id: i64, providers: &[i64]) -> Policy {
    let settings = |all_models| BlockSettings {
        rpm: Some(Limit::Max(NonZeroU32::MAX)),
        all_models,
        ..BlockSettings::default()
    };
    let user = Block {
        id: Uuid::new_v4(),
        target: Target::User { user_id },
        settings: settings(false),
        x: 0.0,
        y: 0.0,
    };
    let from = user.id;
    let mut blocks = Vec::with_capacity(1 + providers.len());
    let mut edges = Vec::with_capacity(providers.len());
    blocks.push(user);
    for &provider_id in providers {
        let provider = Block {
            id: Uuid::new_v4(),
            target: Target::Provider { provider_id },
            settings: settings(true),
            x: 0.0,
            y: 0.0,
        };
        edges.push(Edge {
            from,
            to: provider.id,
        });
        blocks.push(provider);
    }
    Policy {
        id: Uuid::nil(), // the store gives it one
        name,
        timezone: "Europe/Berlin".to_owned(),
        enabled: true,
        sort,
        version: 1,
        edges,
        blocks,
    }
}
