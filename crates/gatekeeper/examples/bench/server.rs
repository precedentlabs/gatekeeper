//! The server with a few users who may do everything, whose logins it leaves in a folder.

use std::{
    fs,
    io::{self, BufRead as _, Write as _},
    net::Ipv4Addr,
    path::Path,
    thread,
};

use gatekeeper::{
    audit::Actor,
    config::Config,
    error::ApiError,
    server::{self, FirstTenant, Running},
    store::{
        keys::{self, NewKey},
        models::{self, ModelUpdate, ServedBy},
        policies,
        providers::{self, ApiKeyUpdate, EndpointUpdate},
        users,
    },
};
use gk_client::profile::Profile;
use gk_policy::{Block, BlockSettings, Edge, Policy, Target};
use gk_proto::{crypto, login};
use jiff::Timestamp;
use rusqlite::Transaction;
use russh::keys::{PrivateKey, ssh_key::LineEnding};
use serde::Deserialize;
use serde_json::{Value, json};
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

/// Without the blocking pool: the database and the parsing of large bodies.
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
    let add = move |t: &Transaction<'_>| {
        let (at, by) = (Timestamp::now(), Actor::default());
        let provider_id = providers::create(t, at, by, "bench", None)?;
        let endpoint = EndpointUpdate {
            name: "bench",
            kind: parse(json!("openai"))?,
            base_url: &base_url,
            api_key: ApiKeyUpdate::Remove,
            auth_style: parse(json!("none"))?,
            apis: parse(json!(["chat"]))?,
            priority: 0,
            weight: parse(json!(1))?,
            max_running: None,
            enabled: true,
        };
        let endpoint_id = providers::create_endpoint(t, at, by, provider_id, &endpoint)?;
        for answer in Answer::ALL {
            let model = ModelUpdate {
                public_name: answer.model().to_owned(),
                display_name: answer.model().to_owned(),
                description: String::new(),
                published: true,
                endpoints: vec![ServedBy {
                    endpoint_id,
                    upstream_name: answer.model().to_owned(),
                }],
            };
            models::create(t, at, by, provider_id, &model)?;
        }
        for (sort, public_key) in (0..).zip(&public_keys) {
            let name = format!("user{sort}");
            let user_id = users::create(t, at, by, (&name, &name, None), None)?;
            let key = NewKey {
                name: "bench",
                public_key,
                is_admin: false,
            };
            keys::add(t, at, by, user_id, &key)?;
            policies::create(t, at, by, policy(name, sort, user_id, provider_id)?)?;
        }
        Ok::<_, ApiError>(())
    };
    let tenant = running.tenants().get(slug);
    let state = &tenant.ok_or(ApiError::NotFound)?.state;
    state.db.write(add).await?;
    Ok(state.reload().await?)
}

/// Counts requests at two places, but never refuses one.
fn policy(name: String, sort: i64, user_id: i64, provider_id: i64) -> Result<Policy, ApiError> {
    let mut settings = json!(BlockSettings::default());
    settings["rpm"] = 4_000_000.into();
    let mut all_models = settings.clone();
    all_models["all_models"] = true.into();
    let block = |target, settings| {
        Ok::<_, ApiError>(Block {
            id: Uuid::new_v4(),
            target,
            settings: parse(settings)?,
            x: 0.0,
            y: 0.0,
        })
    };
    let user = block(Target::User { user_id }, settings)?;
    let provider = block(Target::Provider { provider_id }, all_models)?;
    Ok(Policy {
        id: Uuid::nil(), // the store gives it one
        name,
        timezone: "Europe/Berlin".to_owned(),
        enabled: true,
        sort,
        version: 1,
        edges: vec![Edge {
            from: user.id,
            to: provider.id,
        }],
        blocks: vec![user, provider],
    })
}

fn parse<T: for<'de> Deserialize<'de>>(value: Value) -> Result<T, ApiError> {
    serde_json::from_value(value).map_err(|error| anyhow::Error::from(error).into())
}
