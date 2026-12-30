//! The real server, tunnels to it, and an [`upstream`] that follows a script; [`gateway`] puts them
//! together for requests to models. A typical test:
//!
//! ```ignore
//! let server = Server::start().await;
//! let bob = server.connect("bob", false).await; // an everyday key; `true` for an admin key
//! // The same as "a/bob": the server starts with the tenant `a`. `server.tenant("b")` adds another.
//! let missing = bob.request(Method::GET, "/missing");
//! assert_eq!(refusal(missing).await, (404, "not_found".to_owned()));
//! assert_eq!(server.audited(Kind::LoginAccepted, 1).await[0].username.as_deref(), Some("bob"));
//! server.stop().await;
//! ```

pub mod gateway;
pub mod globals;
pub mod management;
pub mod upstream;

use std::{net::Ipv4Addr, path::Path, sync::Arc, time::Duration};

use gatekeeper::{
    audit::{Actor, Kind, Record},
    config::Config,
    error::ApiError,
    server::{self, FirstTenant, Running},
    ssh::Timing,
    state::AppState,
    store::{
        invites::{self, NewInvite},
        keys::{self, NewKey},
        tenants::{self, TenantUpdate},
        users,
    },
    tenants::Served,
};
use gk_client::{
    join::NewProfile,
    profile::Profile,
    tunnel::{Tunnel, TunnelState},
};
use gk_proto::{crypto, invite::Invite, login};
use http::Method;
use jiff::Timestamp;
use reqwest::RequestBuilder;
use rusqlite::Transaction;
use russh::keys::PrivateKey;
use serde_json::Value;
use tempfile::TempDir;
use tokio::time::{advance, pause, resume, sleep, timeout};

/// The slug of the tenant that every server has.
pub const TENANT: &str = "a";

/// A server on a free port of this computer, with a data folder of its own.
pub struct Server {
    running: Running,
    /// The tenant [`TENANT`].
    first: Arc<Served>,
    /// Boxed, or every test's future would hold all of it.
    config: Box<Config>,
    timing: Timing,
    dir: TempDir,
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
        let first = FirstTenant {
            slug: TENANT,
            name: "Tenant a",
        };
        server::create(&config, &first).expect("an empty folder");
        Self::run(dir, Box::new(config), timing).await
    }

    /// Serves the data folder that `dir` holds.
    async fn run(dir: TempDir, config: Box<Config>, timing: Timing) -> Self {
        let running = server::start_with(Config::clone(&config), timing).await;
        let running = running.expect("starts");
        let first = running.tenants().get(TENANT).expect("the first tenant");
        Self {
            running,
            first,
            config,
            timing,
            dir,
        }
    }

    /// Stops the server and starts it again after `meanwhile` has changed its folder.
    pub async fn restart(self, meanwhile: impl FnOnce(&Config)) -> Self {
        let Self {
            running,
            first,
            config,
            timing,
            dir,
        } = self;
        drop(first);
        in_time("the shutdown", running.shutdown())
            .await
            .expect("stops");
        meanwhile(&config);
        Self::run(dir, config, timing).await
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

    /// The state of the first tenant.
    pub fn state(&self) -> &Arc<AppState> {
        &self.first.state
    }

    /// The state of a tenant or of `service`.
    pub fn realm(&self, name: &str) -> Arc<AppState> {
        let realm = self.running.tenants().realm(name);
        Arc::clone(&realm.expect("a realm").state)
    }

    /// Adds a tenant while the server runs.
    pub async fn tenant(&self, slug: &'static str) -> Arc<AppState> {
        let service = self.realm(login::SERVICE);
        let shared = Arc::clone(&service.shared);
        let created = service.db.write(move |t| {
            let by = (Timestamp::now(), Actor::default());
            let terms = TenantUpdate::new(slug, false);
            let id = server::create_tenant(&shared.config, t, by, slug, &terms)?;
            tenants::get(t, id)
        });
        let created = created.await.expect("a free slug");
        let opened = self.running.tenants().open(&created).await;
        opened.expect("the new tenant starts");
        self.realm(slug)
    }

    /// The realm and the username of a login. Without a realm it is that of the first tenant.
    fn whose<'a>(&self, login: &'a str) -> (Arc<AppState>, &'a str) {
        let (realm, username) = login.split_once('/').unwrap_or((TENANT, login));
        (self.realm(realm), username)
    }

    /// Changes the row of a tenant and puts it into force.
    pub async fn change_tenant(&self, slug: &'static str, change: &str) {
        let sql = format!("UPDATE tenant SET {change} WHERE slug = ?1");
        let service = self.realm(login::SERVICE);
        let tenant = write(&service, move |t| {
            t.execute(&sql, [slug])?;
            tenants::get(t, tenants::by_slug(t, slug)?)
        });
        let standing = Arc::new((&tenant.await).into());
        self.realm(slug).standing.store(standing);
    }

    pub async fn write<T: Send + 'static>(
        &self,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, ApiError> + Send + 'static,
    ) -> T {
        write(self.state(), f).await
    }

    /// The id of the user, who is created when there is none.
    pub async fn user(&self, login: &str) -> i64 {
        let (state, username) = self.whose(login);
        let username = username.to_owned();
        write(&state, move |t| match users::by_username(t, &username) {
            Err(ApiError::NotFound) => {
                let new = (&*username, "", None);
                users::create(t, Timestamp::now(), Actor::default(), new, None)
            }
            user => user.map(|user| user.id),
        })
        .await
    }

    /// An invite that leads to this server.
    pub async fn invite(&self, login: &str, is_admin: bool) -> Invite {
        let user_id = self.user(login).await;
        let (state, _) = self.whose(login);
        let host_fingerprint = state.shared.host_fingerprint;
        let tenant = Arc::clone(&state.standing.load().slug);
        let address = self.running.address().to_string().parse().expect("valid");
        let created = write(&state, move |t| {
            let new = NewInvite {
                user_id,
                is_admin,
                tenant: &tenant,
                address: &address,
                host_fingerprint,
            };
            invites::create(t, Timestamp::now(), Actor::default(), &new)
        });
        created.await.invite
    }

    /// Registers the key and returns its id.
    pub async fn add_key(&self, login: &str, key: &PrivateKey, is_admin: bool) -> i64 {
        let user_id = self.user(login).await;
        let public_key = key.public_key().clone();
        write(&self.whose(login).0, move |t| {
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
    pub async fn connect(&self, login: &str, is_admin: bool) -> Client {
        let key = new_key();
        self.add_key(login, &key, is_admin).await;
        let client = self.client(login, key);
        client.connected().await;
        client
    }

    /// A tunnel that starts to log in with `key`, whoever owns it.
    pub fn client(&self, login: &str, key: Arc<PrivateKey>) -> Client {
        let address = self.running.address();
        let profile = Profile {
            id: "test".to_owned(),
            name: "Test".to_owned(),
            server_host: address.ip().to_string(),
            server_port: address.port(),
            host_fingerprint: self.state().shared.host_fingerprint,
            username: if login.contains('/') {
                login.to_owned()
            } else {
                login::format(TENANT, login)
            },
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
        audit(self.state(), kind).await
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

/// Changes the database of a realm.
pub async fn write<T: Send + 'static>(
    state: &AppState,
    f: impl FnOnce(&Transaction<'_>) -> Result<T, ApiError> + Send + 'static,
) -> T {
    state.db.write(f).await.expect("a valid change")
}

/// Holds the writer of the database of a realm until the returned sender is dropped.
pub fn holding(state: &AppState) -> std::sync::mpsc::Sender<()> {
    let (release, held) = std::sync::mpsc::channel();
    state.db.write_detached("a test", move |_| {
        // Fails when the sender is dropped.
        let _ = held.recv();
        Ok(())
    });
    release
}

/// The audit entries of this kind in the log of a realm so far, oldest first.
pub async fn audit(state: &AppState, kind: Kind) -> Vec<Record> {
    // A write runs behind the entries that are still queued.
    write(state, move |t| {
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

    /// Waits until the tunnel has given up.
    pub async fn failed(&self) -> TunnelState {
        self.reached("failed", is_failed).await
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

pub const fn is_failed(state: &TunnelState) -> bool {
    matches!(state, TunnelState::Failed { .. })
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

/// The choices of a user who joins, whose key goes to `dir`.
pub fn new_profile(dir: &Path) -> NewProfile<'_> {
    NewProfile {
        dir,
        name: "Work",
        key_name: "laptop",
        bind_addr: Ipv4Addr::LOCALHOST.into(),
        bind_port: 0,
    }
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

/// Moves the clock of tokio on, which then runs as before: tasks go on by real time.
pub async fn pass(time: Duration) {
    pause();
    advance(time).await;
    resume();
}
