//! The real server, tunnels to it, and an [`upstream`] that follows a script; [`gateway`] puts them
//! together for requests to models. A typical test:
//!
//! ```ignore
//! let server = Server::start().await;
//! let bob = server.connect("bob", false).await; // an everyday key; `true` for an admin key
//! let missing = bob.request(Method::GET, "/missing");
//! assert_eq!(refusal(missing).await, (404, "not_found".to_owned()));
//! assert_eq!(server.audited(Kind::LoginAccepted, 1).await[0].username.as_deref(), Some("bob"));
//! server.stop().await;
//! ```

pub mod gateway;
pub mod upstream;

use std::{net::Ipv4Addr, sync::Arc, time::Duration};

use gatekeeper::{
    audit::{Actor, Kind, Record},
    config::Config,
    error::ApiError,
    server::{self, Running},
    ssh::Timing,
    state::AppState,
    store::{
        invites::{self, NewInvite},
        keys::{self, NewKey},
        users,
    },
};
use gk_client::{
    profile::Profile,
    tunnel::{Tunnel, TunnelState},
};
use gk_proto::{crypto, invite::Invite};
use http::Method;
use jiff::Timestamp;
use reqwest::RequestBuilder;
use rusqlite::Transaction;
use russh::keys::PrivateKey;
use serde_json::Value;
use tempfile::TempDir;
use tokio::time::{sleep, timeout};

/// A server on a free port of this computer, with a data folder of its own.
pub struct Server {
    running: Running,
    _dir: TempDir,
}

impl Server {
    pub async fn start() -> Self {
        Self::start_with(Timing::default(), |_| {}).await
    }

    /// A server whose config is edited by `change` before it starts.
    pub async fn start_with(timing: Timing, change: impl FnOnce(&mut Config)) -> Self {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut config = Config::new("unused.example:1".parse().expect("valid"));
        config.listen = (Ipv4Addr::LOCALHOST, 0).into();
        change(&mut config);
        let config = config.resolved(&dir.path().join("gatekeeper.toml"));
        server::create(&config).expect("an empty folder");
        let running = server::start_with(config, timing).await.expect("starts");
        Self { running, _dir: dir }
    }

    /// Ends the server, so that its folder can be deleted.
    pub async fn stop(self) {
        in_time("the shutdown", self.running.shutdown())
            .await
            .expect("stops");
    }

    pub const fn running(&self) -> &Running {
        &self.running
    }

    pub const fn state(&self) -> &Arc<AppState> {
        self.running.state()
    }

    pub async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, ApiError> + Send + 'static,
    ) -> T {
        self.state().db.write(f).await.expect("a valid change")
    }

    /// The id of the user, who is created when there is none.
    pub async fn user(&self, username: &str) -> i64 {
        let username = username.to_owned();
        self.write(move |t| match users::by_username(t, &username) {
            Err(ApiError::NotFound) => {
                users::create(t, Timestamp::now(), Actor::default(), &username, "")
            }
            user => user.map(|user| user.id),
        })
        .await
    }

    /// An invite that leads to this server.
    pub async fn invite(&self, username: &str, is_admin: bool) -> Invite {
        let user_id = self.user(username).await;
        let state = self.state();
        let host_fingerprint = state.host_fingerprint;
        let mut config = state.config.clone();
        config.public_address = self.running.address().to_string().parse().expect("valid");
        let created = self.write(move |t| {
            let new = NewInvite {
                user_id,
                is_admin,
                config: &config,
                host_fingerprint,
            };
            invites::create(t, Timestamp::now(), Actor::default(), &new)
        });
        created.await.invite
    }

    /// Registers the key and returns its id.
    pub async fn add_key(&self, username: &str, key: &PrivateKey, is_admin: bool) -> i64 {
        let user_id = self.user(username).await;
        let public_key = key.public_key().clone();
        self.write(move |t| {
            let key = NewKey {
                name: "laptop",
                public_key: &public_key,
                is_admin,
            };
            keys::add(t, Timestamp::now(), Actor::default(), user_id, &key)
        })
        .await
    }

    /// The tunnel of a user with a new key, once it is up.
    pub async fn connect(&self, username: &str, is_admin: bool) -> Client {
        let key = new_key();
        self.add_key(username, &key, is_admin).await;
        let client = self.client(username, key);
        client.connected().await;
        client
    }

    /// A tunnel that starts to log in with `key`, whoever owns it.
    pub fn client(&self, username: &str, key: Arc<PrivateKey>) -> Client {
        let address = self.running.address();
        let profile = Profile {
            id: "test".to_owned(),
            name: "Test".to_owned(),
            server_host: address.ip().to_string(),
            server_port: address.port(),
            host_fingerprint: self.state().host_fingerprint,
            username: username.to_owned(),
            key_path: "unused".into(),
            bind_addr: Ipv4Addr::LOCALHOST.into(),
            bind_port: 0,
            is_admin: false,
            connect_on_start: false,
        };
        Client::new(Tunnel::start(profile, key))
    }

    /// The audit entries of this kind so far, oldest first.
    pub async fn audit(&self, kind: Kind) -> Vec<Record> {
        // A write runs behind the entries that are still queued.
        self.write(move |t| {
            let query = format!(
                "SELECT {} FROM audit_event WHERE kind = ?1 ORDER BY id",
                Record::COLUMNS
            );
            let mut query = t.prepare(&query)?;
            let records = query.query_map([kind.as_str()], Record::from_row)?;
            Ok(records.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }

    /// Waits until there are `count` audit entries of this kind or more.
    pub async fn audited(&self, kind: Kind, count: usize) -> Vec<Record> {
        until(kind.as_str(), async || {
            let records = self.audit(kind).await;
            (records.len() >= count).then_some(records)
        })
        .await
    }
}

/// The client's end of a tunnel.
pub struct Client {
    pub tunnel: Tunnel,
    http: reqwest::Client,
}

impl Client {
    pub fn new(tunnel: Tunnel) -> Self {
        let http = reqwest::Client::builder().no_proxy().build();
        Self {
            tunnel,
            http: http.expect("a client"),
        }
    }

    pub fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let address = self.tunnel.local_addr().expect("bound");
        self.http.request(method, format!("http://{address}{path}"))
    }

    pub async fn connected(&self) {
        let is_connected = |state: &TunnelState| *state == TunnelState::Connected;
        self.reached("connected", is_connected).await;
    }

    /// Waits until the tunnel is in a state that `is_expected`.
    pub async fn reached(
        &self,
        what: &str,
        is_expected: impl FnMut(&TunnelState) -> bool,
    ) -> TunnelState {
        in_time(what, self.tunnel.state().wait_for(is_expected))
            .await
            .expect("the tunnel is alive")
            .clone()
    }
}

/// Sends a request that is refused. Returns the status and the error code.
pub async fn refusal(request: RequestBuilder) -> (u16, String) {
    let response = request.send().await.expect("an answer");
    let status = response.status().as_u16();
    let body = response.bytes().await.expect("a complete body");
    let body: Value = serde_json::from_slice(&body).expect("JSON");
    let code = body["error"]["code"].as_str().expect("an error");
    (status, code.to_owned())
}

pub fn new_key() -> Arc<PrivateKey> {
    Arc::new(crypto::generate_key().expect("the key type is compiled in"))
}

/// The detail of an audit entry.
pub fn detail(record: &Record) -> Value {
    serde_json::from_str(&record.detail).expect("JSON")
}

/// Turns a hang into a failure that says what was missing.
pub async fn in_time<F: Future>(what: &str, future: F) -> F::Output {
    within(Duration::from_secs(20), what, future).await
}

pub async fn within<F: Future>(limit: Duration, what: &str, future: F) -> F::Output {
    timeout(limit, future)
        .await
        .unwrap_or_else(|_| panic!("too late: {what}"))
}

/// Asks again and again until there is an answer.
pub async fn until<T>(what: &str, mut ask: impl AsyncFnMut() -> Option<T>) -> T {
    in_time(what, async {
        loop {
            if let Some(answer) = ask().await {
                return answer;
            }
            sleep(Duration::from_millis(10)).await;
        }
    })
    .await
}
