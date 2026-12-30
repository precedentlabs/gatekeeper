//! The saved connections and their tunnels.

use std::{
    net::{IpAddr, Ipv4Addr},
    path::{Component, Path, PathBuf, Prefix},
    sync::Arc,
};

use foldhash::HashMap;
use gethostname::gethostname;
use gk_client::{
    ClientError,
    join::{NewProfile, default_name, join, look_up},
    keys::load_key,
    limits::LimitsWatch,
    profile::{Profile, Profiles},
    tunnel::{Tunnel, TunnelState},
};
use gk_proto::{
    invite::{Invite, InviteFor, is_valid_address},
    join::Person,
    limits::MonthlyLimit,
    login, username,
};
use serde::{Deserialize, Serialize};
use tokio::{
    sync::{mpsc::Sender, watch},
    task::{JoinHandle, spawn_blocking},
};

use crate::{
    error::AppError,
    secrets::{self, Secret},
};

/// What the window and the tray show for a connection; the payload of `tunnel-status`.
#[derive(Clone, PartialEq, Eq, Serialize)]
pub struct Status {
    pub id: String,
    #[serde(flatten)]
    pub state: TunnelState,
    /// Connecting needs a passphrase that only the user has.
    pub passphrase_needed: bool,
}

#[derive(Serialize)]
pub struct Connection {
    pub profile: Profile,
    /// The base URL to enter in a client program. A service admin, who may use no model, has none.
    pub url: Option<String>,
    pub status: Status,
}

pub enum Change {
    Status(Status),
    /// A connection was added, edited or deleted.
    Profiles,
    /// The monthly limits of a connection, as the server has just sent them.
    Limits {
        id: String,
        limits: Vec<MonthlyLimit>,
    },
}

/// What an invite says, for the user to check. The code stays here.
#[derive(Serialize)]
pub struct InvitePreview {
    /// Whose invite it is, as the server says; `None` is the service.
    organization: Option<String>,
    /// What to call the connection.
    name: String,
    server_host: String,
    server_port: u16,
    /// The login; `None` for a seat code, whose user says who they are.
    username: Option<String>,
    host_fingerprint: String,
    is_admin: bool,
    bind_addr: IpAddr,
    bind_port: u16,
}

#[derive(Deserialize)]
pub struct NewConnection {
    invite: Secret,
    name: String,
    passphrase: Option<Secret>,
    /// Who takes the seat of a seat code.
    person: Option<Person>,
    remember: bool,
    bind_addr: String,
    bind_port: u16,
    /// The user accepts that others can reach the address.
    address_confirmed: bool,
}

#[derive(Deserialize)]
pub struct ProfileEdit {
    id: String,
    name: String,
    server_host: String,
    server_port: u16,
    username: String,
    key_path: PathBuf,
    bind_addr: String,
    bind_port: u16,
    address_confirmed: bool,
    connect_on_start: bool,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case")]
pub enum PassphraseChange {
    Keep,
    Forget,
    Remember { passphrase: Secret },
}

/// Where the passphrase of a connection comes from.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PassphraseStorage {
    /// The key has none.
    NotNeeded,
    Asked,
    Remembered,
}

pub struct Connections {
    dir: PathBuf,
    /// Locked for as long as a change takes, so that changes happen one after another.
    running: RunningTunnels,
    board: Arc<Board>,
}

/// The last status of every connection that was started, and who hears about a new one.
struct Board {
    statuses: parking_lot::Mutex<HashMap<String, Status>>,
    changes: Sender<Change>,
}

impl Board {
    async fn publish(&self, id: &str, state: TunnelState, passphrase_needed: bool) {
        let status = Status {
            id: id.to_owned(),
            state,
            passphrase_needed,
        };
        self.statuses.lock().insert(id.to_owned(), status.clone());
        self.announce(Change::Status(status)).await;
    }

    async fn announce(&self, change: Change) {
        // Nobody listens any more while the app exits.
        let _ = self.changes.send(change).await;
    }

    fn status(&self, id: &str) -> Status {
        let status = self.statuses.lock().get(id).cloned();
        status.unwrap_or_else(|| Status {
            id: id.to_owned(),
            state: TunnelState::Disconnected,
            passphrase_needed: false,
        })
    }
}

#[expect(
    clippy::disallowed_types,
    reason = "held while a tunnel starts or stops"
)]
type RunningTunnels = tokio::sync::Mutex<HashMap<String, Running>>;

struct Running {
    tunnel: Tunnel,
    /// Publishes the states and the monthly limits of `tunnel` and ends with it.
    watcher: JoinHandle<()>,
}

impl Running {
    fn new(id: String, tunnel: Tunnel, board: Arc<Board>) -> Self {
        let (state, limits) = (tunnel.state(), tunnel.limits());
        let watcher = tokio::spawn(async move {
            tokio::join!(watch(&id, state, &board), watch_limits(&id, limits, &board));
        });
        Self { tunnel, watcher }
    }

    /// Returns when the port is free and the last state is published.
    async fn stop(self) {
        self.tunnel.stop().await;
        // Only fails when the watcher has panicked, which ends it as well.
        let _ = self.watcher.await;
    }
}

async fn watch(id: &str, mut state: watch::Receiver<TunnelState>, board: &Board) {
    loop {
        let current = state.borrow_and_update().clone();
        board.publish(id, current, false).await;
        if state.changed().await.is_err() {
            return;
        }
    }
}

async fn watch_limits(id: &str, mut watch: LimitsWatch, board: &Board) {
    while let Some(limits) = watch.next().await {
        let id = id.to_owned();
        board.announce(Change::Limits { id, limits }).await;
    }
}

impl Connections {
    pub fn new(dir: PathBuf, changes: Sender<Change>) -> Self {
        Self {
            dir,
            running: RunningTunnels::default(),
            board: Arc::new(Board {
                statuses: parking_lot::Mutex::default(),
                changes,
            }),
        }
    }

    pub async fn list(&self) -> Result<Vec<Connection>, AppError> {
        let connections = self
            .profiles()
            .await?
            .into_iter()
            .map(|profile| Connection {
                url: (!profile.is_service())
                    .then(|| format!("{}/v1", profile.base_url(profile.bind_port))),
                status: self.board.status(&profile.id),
                profile,
            });
        Ok(connections.collect())
    }

    pub async fn profile(&self, id: &str) -> Result<Profile, AppError> {
        let mut profiles = self.profiles().await?.into_iter();
        profiles
            .find(|profile| profile.id == id)
            .ok_or(AppError::UnknownConnection)
    }

    async fn profiles(&self) -> Result<Vec<Profile>, AppError> {
        let dir = self.dir.clone();
        blocking(move || Ok(Profiles::open(&dir)?.list().to_vec())).await
    }

    /// Asks the server whose invite this is. Nothing is registered.
    pub async fn preview(&self, invite: &Secret) -> Result<InvitePreview, AppError> {
        let invite = Invite::decode(invite.as_str())?;
        let preview = Box::pin(look_up(&invite)).await;
        let preview = preview.map_err(|error| AppError::from_invite_server(&invite.host, error))?;
        self.offer(invite, preview.organization).await
    }

    /// The part of [`Self::preview`] that needs no server.
    async fn offer(
        &self,
        invite: Invite,
        organization: Option<String>,
    ) -> Result<InvitePreview, AppError> {
        let dir = self.dir.clone();
        let name = default_name(&invite);
        let (username, is_admin) = match invite.kind {
            InviteFor::Person { username, is_admin } => {
                (Some(login::format(&invite.tenant, &username)), is_admin)
            }
            InviteFor::Seat => (None, false),
        };
        let bind_port = blocking(move || Ok(Profiles::open(&dir)?.free_port(is_admin))).await?;
        Ok(InvitePreview {
            organization,
            bind_addr: Ipv4Addr::LOCALHOST.into(),
            bind_port,
            name,
            server_host: invite.host,
            server_port: invite.port,
            username,
            host_fingerprint: invite.fingerprint.to_string(),
            is_admin,
        })
    }

    /// Redeems an invite, saves the connection and starts it. Returns what [`Self::connect`] does.
    pub async fn join(&self, new: NewConnection) -> Result<bool, AppError> {
        let invite = Invite::decode(new.invite.as_str())?;
        let is_admin = matches!(invite.kind, InviteFor::Person { is_admin: true, .. });
        if new.remember && is_admin {
            return Err(AppError::AdminPassphrase);
        }
        let person = new.person.as_ref();
        if person.is_some_and(|person| !username::is_valid(&person.username)) {
            return Err(AppError::LoginName);
        }
        let computer = gethostname();
        let choice = NewProfile {
            dir: &self.dir,
            name: valid_name(&new.name)?,
            key_name: &computer.to_string_lossy(),
            bind_addr: listen_address(&new.bind_addr, None, new.address_confirmed)?,
            bind_port: valid_port(new.bind_port)?,
        };
        // A damaged file has to show before the invite is used up.
        self.profiles().await?;
        let passphrase = new.passphrase.as_ref().map(Secret::as_str);
        let joined = Box::pin(join(&invite, choice, new.person, passphrase)).await;
        let profile = joined.map_err(|error| AppError::from_invite_server(&invite.host, error))?;
        let id = profile.id.clone();
        self.write_joined(profile).await?;
        self.connect(&id, new.passphrase, new.remember).await
    }

    /// Saves a connection whose invite has been redeemed, which cannot be repeated.
    async fn write_joined(&self, profile: Profile) -> Result<(), AppError> {
        let written = self.write(profile).await;
        written.map_err(|error| AppError::JoinedUnsaved(Box::new(error)))
    }

    /// Saves the fields a user may change. A running tunnel starts again when they concern it.
    pub async fn save(
        &self,
        edit: ProfileEdit,
        passphrase: PassphraseChange,
    ) -> Result<(), AppError> {
        let mut running = self.running.lock().await;
        let mut others = self.profiles().await?;
        let index = others.iter().position(|profile| profile.id == edit.id);
        let old = others.swap_remove(index.ok_or(AppError::UnknownConnection)?);
        if old.is_admin && matches!(passphrase, PassphraseChange::Remember { .. }) {
            return Err(AppError::AdminPassphrase);
        }
        let new = edit.apply(&old)?;
        let is_new_key = new.key_path != old.key_path;
        let same_tunnel = Profile {
            name: new.name.clone(),
            connect_on_start: new.connect_on_start,
            ..old
        } == new;
        let id = new.id.clone();
        let checked = new.clone();
        blocking(move || {
            if is_new_key {
                check_new_key_file(&checked, &others)?;
            }
            change_passphrase(&checked, passphrase)
        })
        .await?;
        self.write(new).await?;
        if same_tunnel {
            return Ok(());
        }
        let Some(tunnel) = running.remove(&id) else {
            // What it said before was about the old settings.
            self.board
                .publish(&id, TunnelState::Disconnected, false)
                .await;
            return Ok(());
        };
        tunnel.stop().await;
        drop(running);
        self.connect(&id, None, false).await.map(drop)
    }

    async fn write(&self, profile: Profile) -> Result<(), AppError> {
        let dir = self.dir.clone();
        blocking(move || Ok(Profiles::open(&dir)?.save(profile)?)).await?;
        self.board.announce(Change::Profiles).await;
        Ok(())
    }

    #[expect(
        clippy::significant_drop_tightening,
        reason = "the lock covers the whole change"
    )]
    pub async fn delete(&self, id: String) -> Result<(), AppError> {
        let mut running = self.running.lock().await;
        if let Some(tunnel) = running.remove(&id) {
            tunnel.stop().await;
        }
        let dir = self.dir.clone();
        self.board.statuses.lock().remove(&id);
        let deleted = blocking(move || {
            // First, because the profile may be gone although deleting it fails.
            if let Err(error) = secrets::forget(&id) {
                tracing::warn!(%error, "a remembered passphrase may be left in the keychain");
            }
            Ok(Profiles::open(&dir)?.delete(&id)?)
        })
        .await;
        self.board.announce(Change::Profiles).await;
        deleted
    }

    pub async fn passphrase_storage(&self, id: &str) -> Result<PassphraseStorage, AppError> {
        let profile = self.profile(id).await?;
        blocking(move || {
            if !needs_passphrase(&profile)? {
                return Ok(PassphraseStorage::NotNeeded);
            }
            Ok(match remembered(&profile) {
                Some(_) => PassphraseStorage::Remembered,
                None => PassphraseStorage::Asked,
            })
        })
        .await
    }

    /// Starts the tunnel unless it runs. Problems become the status of the connection, as does a
    /// missing passphrase; only a wrong `passphrase` is an error. The result is false when it
    /// should be remembered and the keychain refused.
    #[expect(
        clippy::significant_drop_tightening,
        reason = "the lock covers the whole change"
    )]
    pub async fn connect(
        &self,
        id: &str,
        passphrase: Option<Secret>,
        remember: bool,
    ) -> Result<bool, AppError> {
        let mut running = self.running.lock().await;
        let profile = self.profile(id).await?;
        if remember && profile.is_admin {
            return Err(AppError::AdminPassphrase);
        }
        if is_active(&self.board.status(id).state) {
            return Ok(true);
        }
        if let Some(failed) = running.remove(id) {
            failed.stop().await;
        }
        self.board.publish(id, TunnelState::Connecting, false).await;
        let (state, passphrase_needed, result) =
            match blocking(move || start(profile, passphrase, remember)).await {
                Ok(Some(Started { tunnel, is_stored })) => {
                    let tunnel = Running::new(id.to_owned(), tunnel, Arc::clone(&self.board));
                    running.insert(id.to_owned(), tunnel);
                    return Ok(is_stored);
                }
                Ok(None) => (TunnelState::Disconnected, true, Ok(true)),
                Err(error) if error.is_wrong_passphrase() => {
                    (TunnelState::Disconnected, true, Err(error))
                }
                Err(AppError::Client(error)) => (TunnelState::failed(&error), false, Ok(true)),
                Err(error) => (TunnelState::Disconnected, false, Err(error)),
            };
        self.board.publish(id, state, passphrase_needed).await;
        result
    }

    pub async fn connect_on_start(&self) -> Result<(), AppError> {
        for profile in self.profiles().await? {
            if profile.connect_on_start {
                self.connect(&profile.id, None, false).await?;
            }
        }
        Ok(())
    }

    pub async fn disconnect(&self, id: &str) {
        let mut running = self.running.lock().await;
        if let Some(tunnel) = running.remove(id) {
            tunnel.stop().await;
        } else {
            // Clears a failure, or the wish for a passphrase.
            self.board
                .publish(id, TunnelState::Disconnected, false)
                .await;
        }
    }

    pub async fn stop_all(&self) {
        for (_, tunnel) in self.running.lock().await.drain() {
            tunnel.stop().await;
        }
    }
}

impl ProfileEdit {
    fn apply(self, old: &Profile) -> Result<Profile, AppError> {
        let server_host = self.server_host.trim();
        if !is_valid_address(server_host, self.server_port) {
            return Err(AppError::Invalid("Enter the server's address and port."));
        }
        let username = self.username.trim();
        if login::parse(username).is_none() {
            return Err(AppError::Invalid(
                "Enter the user name as organization/name, for example acme/alice.",
            ));
        }
        let saved = Some(old.bind_addr);
        Ok(Profile {
            name: valid_name(&self.name)?.to_owned(),
            bind_addr: listen_address(&self.bind_addr, saved, self.address_confirmed)?,
            bind_port: valid_port(self.bind_port)?,
            server_host: server_host.to_owned(),
            server_port: self.server_port,
            username: username.to_owned(),
            host_fingerprint: old.host_fingerprint,
            key_path: self.key_path,
            is_admin: old.is_admin,
            connect_on_start: self.connect_on_start,
            id: self.id,
        })
    }
}

fn valid_name(name: &str) -> Result<&str, AppError> {
    let name = name.trim();
    if name.is_empty() {
        return Err(AppError::Invalid("Enter a name for the connection."));
    }
    Ok(name)
}

const fn valid_port(port: u16) -> Result<u16, AppError> {
    if port == 0 {
        return Err(AppError::Invalid("Enter a local port from 1 to 65535."));
    }
    Ok(port)
}

/// Reads a local address. One that others can reach needs `confirmed`, unless it is `saved`.
fn listen_address(text: &str, saved: Option<IpAddr>, confirmed: bool) -> Result<IpAddr, AppError> {
    let addr: IpAddr = text
        .trim()
        .parse()
        .map_err(|_| AppError::Invalid("Enter an IP address such as 127.0.0.1."))?;
    if !addr.is_loopback() && !confirmed && saved != Some(addr) {
        return Err(AppError::AddressUnconfirmed);
    }
    Ok(addr)
}

pub const fn is_active(state: &TunnelState) -> bool {
    matches!(
        state,
        TunnelState::Connecting | TunnelState::Connected | TunnelState::Reconnecting { .. }
    )
}

struct Started {
    tunnel: Tunnel,
    is_stored: bool,
}

/// Unlocks the key and starts the tunnel; `None` when the user has to give the passphrase. Blocks
/// while the key is derived.
fn start(
    profile: Profile,
    mut passphrase: Option<Secret>,
    remember: bool,
) -> Result<Option<Started>, AppError> {
    let is_asked = passphrase.is_none();
    // The keychain may be locked and wait for the user, so only a key that needs it asks it.
    if is_asked && needs_passphrase(&profile)? {
        passphrase = remembered(&profile);
    }
    let key = match load_key(&profile, passphrase.as_ref().map(Secret::as_str)) {
        // A remembered passphrase no longer fits when the key file was changed.
        Err(ClientError::PassphraseRequired | ClientError::WrongPassphrase) if is_asked => {
            return Ok(None);
        }
        key => key?,
    };
    let is_stored = match &passphrase {
        Some(passphrase) if remember => secrets::store(&profile.id, passphrase)
            .inspect_err(|error| tracing::warn!(%error, "the passphrase was not remembered"))
            .is_ok(),
        _ => true,
    };
    Ok(Some(Started {
        tunnel: Tunnel::start(profile, key),
        is_stored,
    }))
}

fn remembered(profile: &Profile) -> Option<Secret> {
    if profile.is_admin {
        return None;
    }
    secrets::read(&profile.id)
}

fn needs_passphrase(profile: &Profile) -> Result<bool, AppError> {
    match load_key(profile, None) {
        Ok(_) => Ok(false),
        Err(ClientError::PassphraseRequired) => Ok(true),
        Err(error) => Err(error.into()),
    }
}

/// Checks a key file that the user has chosen for `profile`, before anything opens it.
fn check_new_key_file(profile: &Profile, others: &[Profile]) -> Result<(), AppError> {
    let path = &profile.key_path;
    if !path.is_absolute() {
        return Err(AppError::Invalid("Enter the full path of the key file."));
    }
    if !is_on_drive(path) || !path.is_file() {
        return Err(AppError::Invalid(
            "There is no key file at this path on this computer.",
        ));
    }
    // Admin is a property of the key: its passphrase must not be remembered here.
    let is_admin_key = |other: &Profile| other.is_admin && is_same_file(&other.key_path, path);
    if !profile.is_admin && others.iter().any(is_admin_key) {
        return Err(AppError::Invalid(
            "This key file belongs to an admin connection. Choose another one.",
        ));
    }
    Ok(())
}

/// False for the Windows paths of network shares, which receive the user's login when they are
/// opened, and for those of pipes and devices, which may never answer.
fn is_on_drive(path: &Path) -> bool {
    match path.components().next() {
        Some(Component::Prefix(prefix)) => {
            matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        }
        _ => true,
    }
}

/// Follows links and, where the system does, ignores case.
fn is_same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Also checks that the key file of `profile` is usable.
fn change_passphrase(profile: &Profile, change: PassphraseChange) -> Result<(), AppError> {
    match change {
        PassphraseChange::Keep => needs_passphrase(profile).map(drop),
        PassphraseChange::Forget => {
            needs_passphrase(profile)?;
            Ok(secrets::forget(&profile.id)?)
        }
        PassphraseChange::Remember { passphrase } => {
            load_key(profile, Some(passphrase.as_str()))?;
            Ok(secrets::store(&profile.id, &passphrase)?)
        }
    }
}

async fn blocking<T: Send + 'static>(
    work: impl FnOnce() -> Result<T, AppError> + Send + 'static,
) -> Result<T, AppError> {
    spawn_blocking(work).await?
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use gk_proto::{crypto, private_file};
    use russh::keys::ssh_key::LineEnding;
    use serde_json::{Value, from_value, json, to_string};
    use tokio::{
        net::{TcpListener, TcpStream},
        sync::mpsc::{Receiver, channel},
        time::{Instant, timeout_at},
    };

    use super::*;

    const PASSPHRASE: &str = "correct horse";

    struct App {
        connections: Connections,
        changes: Receiver<Change>,
        dir: tempfile::TempDir,
    }

    impl App {
        /// One connection with the id `id`, whose server does not answer.
        async fn with_profile(id: &str, is_admin: bool, key: &str) -> Self {
            let (sender, changes) = channel(64);
            let dir = tempfile::tempdir().expect("temp dir");
            let key_path = dir.path().join("key");
            private_file::create(&key_path, key.as_bytes()).expect("writable");
            let profile = Profile {
                id: id.to_owned(),
                name: "Work".to_owned(),
                server_host: "127.0.0.1".to_owned(),
                server_port: free_port().await,
                host_fingerprint: fingerprint(),
                username: "acme/alice".to_owned(),
                key_path,
                bind_addr: Ipv4Addr::LOCALHOST.into(),
                bind_port: free_port().await,
                is_admin,
                connect_on_start: false,
            };
            let connections = Connections::new(dir.path().to_owned(), sender);
            connections.write(profile).await.expect("saved");
            Self {
                connections,
                changes,
                dir,
            }
        }

        async fn only(&self) -> Connection {
            self.connections.list().await.expect("readable").remove(0)
        }

        /// The saved connection as the front end sends it back, with `changes`.
        async fn edit(&self, changes: Value) -> ProfileEdit {
            let mut edit = serde_json::to_value(self.only().await.profile).expect("serialises");
            edit["address_confirmed"] = false.into();
            for (field, value) in changes.as_object().expect("an object") {
                edit[field] = value.clone();
            }
            from_value(edit).expect("the fields of an edit")
        }
    }

    async fn reached(changes: &mut Receiver<Change>, is_reached: fn(&Status) -> bool) -> Status {
        let deadline = Instant::now() + Duration::from_secs(30);
        loop {
            let change = timeout_at(deadline, changes.recv()).await;
            if let Change::Status(status) = change.expect("in time").expect("the app runs")
                && is_reached(&status)
            {
                return status;
            }
        }
    }

    async fn free_port() -> u16 {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let addr = listener.expect("a free port").local_addr();
        addr.expect("bound").port()
    }

    fn fingerprint() -> russh::keys::ssh_key::Fingerprint {
        crypto::fingerprint(crypto::generate_key().expect("a key").public_key())
    }

    fn key(passphrase: Option<&str>) -> String {
        let key = crypto::generate_key().expect("a key");
        let key = match passphrase {
            Some(passphrase) => key.encrypt(&mut rand::rng(), passphrase).expect("a key"),
            None => key,
        };
        let pem = key.to_openssh(LineEnding::LF).expect("encodes");
        pem.as_str().to_owned()
    }

    fn secret(text: &str) -> Secret {
        from_value(text.into()).expect("a string")
    }

    fn invite_for(tenant: &str, kind: InviteFor) -> Invite {
        Invite {
            host: "127.0.0.1".to_owned(),
            port: 1,
            fingerprint: fingerprint(),
            tenant: tenant.to_owned(),
            code: [7; 32],
            kind,
        }
    }

    fn invite(is_admin: bool) -> String {
        let username = "alice".to_owned();
        invite_for("acme", InviteFor::Person { username, is_admin }).encode()
    }

    fn new_connection(invite: &str, bind_addr: &str, remember: bool) -> NewConnection {
        from_value(json!({
            "invite": invite, "name": "Work", "passphrase": PASSPHRASE, "remember": remember,
            "bind_addr": bind_addr, "bind_port": 8080, "address_confirmed": false,
        }))
        .expect("the fields of a new connection")
    }

    #[tokio::test]
    async fn only_everyday_connections_remember_a_passphrase() {
        let key = key(Some(PASSPHRASE));
        let admin = App::with_profile("admin", true, &key).await;
        let connections = &admin.connections;
        let remember = || PassphraseChange::Remember {
            passphrase: secret(PASSPHRASE),
        };
        let new = new_connection(&invite(true), "127.0.0.1", true);
        let edit = admin.edit(json!({})).await;
        for (case, result) in [
            ("join", connections.join(new).await.map(drop)),
            (
                "connect",
                connections
                    .connect("admin", Some(secret(PASSPHRASE)), true)
                    .await
                    .map(drop),
            ),
            ("save", connections.save(edit, remember()).await),
        ] {
            assert!(matches!(result, Err(AppError::AdminPassphrase)), "{case}");
        }
        assert!(secrets::read("admin").is_none());
        // Not even one that something else has stored is used.
        secrets::store("admin", &secret(PASSPHRASE)).expect("stored");
        connections
            .connect("admin", None, false)
            .await
            .expect("asks");
        assert!(admin.only().await.status.passphrase_needed);

        let user = App::with_profile("user", false, &key).await;
        let connections = &user.connections;
        let given = Some(secret(PASSPHRASE));
        assert!(
            connections
                .connect("user", given, true)
                .await
                .expect("starts")
        );
        connections.disconnect("user").await;
        connections
            .connect("user", None, false)
            .await
            .expect("starts");
        assert!(is_active(&user.only().await.status.state), "remembered");
        let edit = user.edit(json!({})).await;
        let forget = PassphraseChange::Forget;
        connections.save(edit, forget).await.expect("saved");
        connections.disconnect("user").await;
        connections
            .connect("user", None, false)
            .await
            .expect("asks");
        assert!(user.only().await.status.passphrase_needed, "forgotten");
        connections.disconnect("user").await;
        assert!(!user.only().await.status.passphrase_needed, "cancelled");
    }

    #[tokio::test]
    async fn a_key_without_a_passphrase_does_not_ask_the_keychain() {
        let app = App::with_profile(secrets::NEVER_ASKED, false, &key(None)).await;
        let connected = app.connections.connect(secrets::NEVER_ASKED, None, false);
        connected.await.expect("the keychain is not asked");
        assert!(is_active(&app.only().await.status.state));
    }

    #[tokio::test]
    async fn a_deleted_connection_leaves_no_passphrase_even_if_its_key_stays() {
        // A folder in the place of the key is not removed as a file.
        for (id, folder, is_key_stuck) in
            [("deleted", "keys", false), ("stuck", "keys/stuck", true)]
        {
            let app = App::with_profile(id, false, &key(None)).await;
            let mut profile = app.only().await.profile;
            profile.key_path = app.dir.path().join("keys").join(id);
            let folder = app.dir.path().join(folder);
            tokio::fs::create_dir_all(folder).await.expect("created");
            app.connections.write(profile).await.expect("saved");
            secrets::store(id, &secret(PASSPHRASE)).expect("stored");
            let announced = app.changes.len();

            let deleted = app.connections.delete(id.to_owned()).await;
            assert_eq!(deleted.is_err(), is_key_stuck, "{id}");
            assert!(secrets::read(id).is_none(), "{id}");
            let left = app.connections.list().await.expect("readable");
            assert!(left.is_empty(), "{id}");
            assert_eq!(app.changes.len(), announced + 1, "{id}");
        }
    }

    #[tokio::test]
    async fn a_new_key_file_has_to_be_a_file_on_this_computer() {
        let app = App::with_profile("file", false, &key(None)).await;
        let folder = app.dir.path().to_str().expect("UTF-8");
        // Windows opens the key itself by this name, one of a device.
        let device = format!(r"\\.\{folder}\key");
        for path in [
            "Cargo.toml", // a file of the folder in which tests run
            folder,
            &device,
            r"\\127.0.0.1\no-such-share\key",
            r"\\?\UNC\127.0.0.1\no-such-share\key",
            r"\\.\pipe\no-such-pipe",
        ] {
            let edit = app.edit(json!({ "key_path": path })).await;
            let saved = app.connections.save(edit, PassphraseChange::Keep).await;
            assert!(matches!(saved, Err(AppError::Invalid(_))), "{path}");
        }
        for (path, expected) in [
            (r"C:\keys\key", true),
            (r"\\?\C:\keys\key", true),
            ("/home/alice/key", true),
            (r"\\server\share\key", !cfg!(windows)),
            (r"\\?\UNC\server\share\key", !cfg!(windows)),
            (r"\\.\pipe\key", !cfg!(windows)),
        ] {
            assert_eq!(is_on_drive(Path::new(path)), expected, "{path}");
        }

        // One that is saved already is only opened.
        let mut profile = app.only().await.profile;
        profile.key_path = folder.into();
        app.connections.write(profile).await.expect("saved");
        let edit = app.edit(json!({ "name": "Renamed" })).await;
        let saved = app.connections.save(edit, PassphraseChange::Keep).await;
        assert!(matches!(saved, Err(AppError::Client(_))));
    }

    #[tokio::test]
    async fn an_everyday_connection_cannot_take_an_admin_key() {
        for (is_admin, is_other_admin, is_accepted) in [
            (false, true, false),
            (false, false, true),
            (true, true, true),
        ] {
            let case = format!("admin: {is_admin}, other admin: {is_other_admin}");
            let app = App::with_profile("taker", is_admin, &key(None)).await;
            let dir = app.dir.path();
            let mut other = app.only().await.profile;
            other.id = "owner".to_owned();
            other.is_admin = is_other_admin;
            other.key_path = dir.join("other");
            private_file::create(&other.key_path, key(None).as_bytes()).expect("writable");
            app.connections.write(other).await.expect("saved");

            // The same file by another name.
            let name = dir.file_name().expect("a name");
            let path = dir.join("..").join(name).join("other");
            let edit = app.edit(json!({ "key_path": path })).await;
            let saved = app.connections.save(edit, PassphraseChange::Keep).await;
            match saved {
                Ok(()) => assert!(is_accepted, "{case}"),
                Err(AppError::Invalid(_)) => assert!(!is_accepted, "{case}"),
                Err(error) => panic!("{case}: {error}"),
            }
            let after = app.only().await.profile.key_path;
            assert_eq!(after == path, is_accepted, "{case}");
        }
    }

    #[tokio::test]
    async fn a_redeemed_invite_that_is_not_saved_needs_a_new_one() {
        let app = App::with_profile("joined", false, &key(None)).await;
        let profile = app.only().await.profile;
        let file = app.dir.path().join("client.toml");
        tokio::fs::write(file, "damaged").await.expect("writable");
        let written = app.connections.write_joined(profile).await;
        let message = written.expect_err("the file is damaged").to_string();
        for part in [
            "invite is used up",
            "key is registered",
            "Ask for a new invite",
            "client.toml",
        ] {
            assert!(message.contains(part), "{part}: {message}");
        }
    }

    #[tokio::test]
    async fn an_address_others_can_reach_needs_a_confirmation() {
        let app = App::with_profile("address", false, &key(None)).await;
        for (bind_addr, confirmed, is_accepted) in [
            ("0.0.0.0", false, false),
            ("192.168.1.5", false, false),
            ("::", false, false),
            ("127.0.0.2", false, true),
            ("::1", false, true),
            ("0.0.0.0", true, true),
            ("0.0.0.0", false, true), // it is saved by now
            ("192.168.1.5", false, false),
        ] {
            let case = format!("{bind_addr}, confirmed: {confirmed}");
            let before = app.only().await.profile.bind_addr.to_string();
            let changes = json!({ "bind_addr": bind_addr, "address_confirmed": confirmed });
            let edit = app.edit(changes).await;
            let saved = app.connections.save(edit, PassphraseChange::Keep).await;
            let after = app.only().await.profile.bind_addr.to_string();
            let was_accepted = match saved {
                Ok(()) => true,
                Err(AppError::AddressUnconfirmed) => false,
                Err(error) => panic!("{case}: {error}"),
            };
            assert_eq!(was_accepted, is_accepted, "{case}");
            assert_eq!(
                after,
                if is_accepted { bind_addr } else { &before },
                "{case}"
            );
        }
        let new = new_connection(&invite(false), "0.0.0.0", false);
        let joined = app.connections.join(new).await;
        assert!(matches!(joined, Err(AppError::AddressUnconfirmed)));
    }

    #[tokio::test]
    async fn no_reply_contains_a_secret() {
        let mut app = App::with_profile("reply", false, &key(Some(PASSPHRASE))).await;
        let connections = &app.connections;
        let text = invite(false);
        // Port 1 answers nobody.
        let unreachable = connections
            .preview(&secret(&text))
            .await
            .err()
            .expect("no server");
        assert!(matches!(unreachable, AppError::Unreachable(_)));
        let decoded = Invite::decode(&text).expect("valid");
        let preview = connections
            .offer(decoded, Some("Acme".to_owned()))
            .await
            .expect("readable");
        let wrong = connections
            .connect("reply", Some(secret("wrong horse")), true)
            .await
            .expect_err("a wrong passphrase");
        assert!(wrong.is_wrong_passphrase());
        assert!(app.only().await.status.passphrase_needed, "asks again");
        connections
            .connect("reply", Some(secret(PASSPHRASE)), true)
            .await
            .expect("starts");
        let storage = connections
            .passphrase_storage("reply")
            .await
            .expect("known");
        assert_eq!(storage, PassphraseStorage::Remembered);

        let is_reconnecting =
            |status: &Status| matches!(status.state, TunnelState::Reconnecting { .. });
        let status = reached(&mut app.changes, is_reconnecting).await;
        let list = app.connections.list().await.expect("readable");
        let replies = [
            to_string(&unreachable),
            to_string(&preview),
            to_string(&wrong),
            to_string(&storage),
            to_string(&status),
            to_string(&list),
        ];
        let replies = replies.map(|reply| reply.expect("serialises")).concat();
        // The last two are the code as base64 and as numbers.
        for leak in ["horse", &text, "BwcHBwcH", "7,7,7"] {
            assert!(!replies.contains(leak), "{leak} in {replies}");
        }
    }

    #[tokio::test]
    async fn a_tunnel_follows_app_start_edit_quit_and_delete() {
        let app = App::with_profile("moved", false, &key(None)).await;
        let connections = &app.connections;
        let open = async |port| {
            TcpStream::connect((Ipv4Addr::LOCALHOST, port))
                .await
                .is_ok()
        };
        let old = app.only().await.profile.bind_port;
        connections.connect_on_start().await.expect("readable");
        assert!(!open(old).await, "not marked to connect on start");
        let edit = app.edit(json!({ "connect_on_start": true })).await;
        let keep = PassphraseChange::Keep;
        connections.save(edit, keep).await.expect("saved");
        connections.connect_on_start().await.expect("starts");
        assert!(open(old).await, "connects on start");
        let new = free_port().await;
        let edit = app
            .edit(json!({ "bind_port": new, "name": " Moved " }))
            .await;
        let keep = PassphraseChange::Keep;
        connections.save(edit, keep).await.expect("saved");
        assert_eq!(app.only().await.profile.name, "Moved");
        assert!(open(new).await, "listens on the new port");
        assert!(!open(old).await, "the old port is free");
        connections.stop_all().await;
        assert!(!open(new).await, "quitting stops it");
        connections.connect_on_start().await.expect("starts");
        assert!(open(new).await, "starts again");
        connections
            .delete("moved".to_owned())
            .await
            .expect("deleted");
        assert!(!open(new).await, "a deleted connection is stopped");
        assert!(connections.list().await.expect("readable").is_empty());
    }

    #[tokio::test]
    async fn an_unusable_key_file_is_a_failure_and_an_edit_clears_it() {
        let app = App::with_profile("broken", false, "not a key").await;
        let connections = &app.connections;
        connections
            .connect("broken", None, false)
            .await
            .expect("shown as a state");
        let state = app.only().await.status.state;
        assert!(matches!(state, TunnelState::Failed { .. }));

        let edit = app.edit(json!({ "server_port": 2222 })).await;
        let saved = connections.save(edit, PassphraseChange::Keep).await;
        assert!(saved.is_err(), "the key file is still unusable");
        let good = app.dir.path().join("good");
        private_file::create(&good, key(None).as_bytes()).expect("writable");
        let changes = json!({ "key_path": good });
        let edit = app.edit(changes).await;
        connections
            .save(edit, PassphraseChange::Keep)
            .await
            .expect("saved");
        assert_eq!(app.only().await.status.state, TunnelState::Disconnected);
    }

    #[tokio::test]
    async fn a_preview_says_whom_the_invite_names() {
        let app = App::with_profile("other", false, &key(None)).await;
        let person = |is_admin| InviteFor::Person {
            username: "alice".to_owned(),
            is_admin,
        };
        for (tenant, kind, expected) in [
            ("acme", person(false), (Some("acme/alice"), false)),
            ("acme", person(true), (Some("acme/alice"), true)),
            ("acme", InviteFor::Seat, (None, false)),
            ("service", person(true), (Some("service/alice"), true)),
        ] {
            let invite = invite_for(tenant, kind);
            let preview = app.connections.offer(invite, None).await.expect("readable");
            let found = (preview.username.as_deref(), preview.is_admin);
            assert_eq!(found, expected, "{tenant}");
        }
    }

    #[tokio::test]
    async fn a_seat_code_is_redeemed_by_a_person_with_a_login_name() {
        let app = App::with_profile("other", false, &key(None)).await;
        let seat = invite_for("acme", InviteFor::Seat).encode();
        for (login_name, is_sent) in [("jane.doe", true), ("Jane Doe", false), ("", false)] {
            let mut new = new_connection(&seat, "127.0.0.1", false);
            new.person = Some(Person {
                first_name: "Jane".to_owned(),
                last_name: "Doe".to_owned(),
                username: login_name.to_owned(),
            });
            let refused = app.connections.join(new).await.expect_err("no server");
            // Only what passes the checks is on its way to the server, which port 1 is not.
            let was_sent = matches!(refused, AppError::Unreachable(_));
            assert_eq!(was_sent, is_sent, "{login_name:?}: {refused}");
            let was_marked = matches!(refused, AppError::LoginName);
            assert_eq!(was_marked, !is_sent, "{login_name:?}");
        }
    }

    #[tokio::test]
    async fn only_a_service_admin_has_no_address_for_programs() {
        let app = App::with_profile("realm", false, &key(None)).await;
        for (login, has_url) in [
            ("acme/alice", true),
            ("service/anna", false),
            ("services/anna", true),
        ] {
            let edit = app.edit(json!({ "username": login })).await;
            let keep = PassphraseChange::Keep;
            app.connections.save(edit, keep).await.expect("saved");
            assert_eq!(app.only().await.url.is_some(), has_url, "{login}");
        }
    }

    #[tokio::test]
    async fn an_invite_suggests_a_port_that_no_other_connection_uses() {
        let app = App::with_profile("taken", false, &key(None)).await;
        for (is_admin, taken, expected) in [
            (false, 9000, 8080),
            (false, 8080, 8081),
            (true, 8080, 8081),
            (true, 8081, 8082),
        ] {
            let edit = app.edit(json!({ "bind_port": taken })).await;
            let keep = PassphraseChange::Keep;
            app.connections.save(edit, keep).await.expect("saved");
            let invite = Invite::decode(&invite(is_admin)).expect("valid");
            let preview = app.connections.offer(invite, None).await.expect("readable");
            assert_eq!(
                preview.bind_port, expected,
                "admin {is_admin}, {taken} taken"
            );
        }
    }
}
