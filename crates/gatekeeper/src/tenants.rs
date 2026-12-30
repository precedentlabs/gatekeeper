//! The realms that a server serves: the service and its tenants.

use std::{iter, sync::Arc, time::Duration};

use anyhow::Context as _;
use arc_swap::ArcSwap;
use axum::Router;
use foldhash::HashMap;
use gk_proto::login;
use jiff::Timestamp;
use tokio::{
    sync::OwnedMutexGuard,
    task::{JoinHandle, spawn_blocking},
    time::sleep,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::Instrument as _;

use crate::{
    export, files,
    proxy::records,
    realm::{Realm, Standing},
    router,
    seal::MasterKey,
    state::{AppState, AsyncLock, Shared},
    store::{self, tenants::Tenant},
};

/// How often to look whether the connections of a deleted tenant are gone.
const LOOK_AGAIN: Duration = Duration::from_millis(50);

/// A realm and what its logged-in connections reach.
pub struct Served {
    pub state: Arc<AppState>,
    pub router: Router,
}

impl Served {
    pub fn new(state: Arc<AppState>) -> Self {
        Self {
            router: router::new(Arc::clone(&state)),
            state,
        }
    }
}

pub struct Tenants {
    pub service: Arc<Served>,
    realms: ArcSwap<Realms>,
    /// See [`Self::turn`].
    changing: Arc<AsyncLock>,
    /// Those that write the usage records of a tenant, and those that close a deleted one.
    tasks: TaskTracker,
    stop: CancellationToken,
}

#[derive(Clone, Default)]
struct Realms {
    by_slug: HashMap<Arc<str>, Open>,
    /// Deleted tenants whose databases are still open. Nobody can reach them.
    closing: Vec<Arc<AppState>>,
}

#[derive(Clone)]
struct Open {
    served: Arc<Served>,
    /// Ends the task that writes the usage records.
    stop: CancellationToken,
    records: TaskTracker,
}

impl Tenants {
    /// Runs until [`Self::end_records`].
    pub fn new(service: Served, tenants: impl IntoIterator<Item = Served>) -> Arc<Self> {
        let new = Self {
            service: Arc::new(service),
            realms: ArcSwap::default(),
            changing: Arc::default(),
            tasks: TaskTracker::new(),
            stop: CancellationToken::new(),
        };
        let tenants = tenants.into_iter().map(|tenant| new.start(tenant));
        new.realms.store(Arc::new(Realms {
            by_slug: tenants.collect(),
            closing: Vec::new(),
        }));
        let new = Arc::new(new);
        // A test may serve the same service twice; the first one stays.
        let _ = new.service.state.tenants.set(Arc::downgrade(&new));
        new
    }

    pub fn get(&self, slug: &str) -> Option<Arc<Served>> {
        let realms = self.realms.load();
        realms
            .by_slug
            .get(slug)
            .map(|open| Arc::clone(&open.served))
    }

    /// The realm that the first part of a login names.
    pub fn realm(&self, name: &str) -> Option<Arc<Served>> {
        if name == login::SERVICE {
            Some(Arc::clone(&self.service))
        } else {
            self.get(name)
        }
    }

    /// Those whose databases are open, the service first.
    pub fn realms(&self) -> Vec<Arc<AppState>> {
        let realms = self.realms.load();
        let served = realms.by_slug.values().map(|open| &open.served.state);
        iter::once(&self.service.state)
            .chain(served)
            .chain(&realms.closing)
            .map(Arc::clone)
            .collect()
    }

    /// Whether a tenant beside this one is served, be it suspended or not.
    pub fn serves_another(&self, id: i64) -> bool {
        let realms = self.realms.load();
        let mut open = realms.by_slug.values();
        open.any(|open| open.served.state.realm != Realm::Tenant(id))
    }

    /// Whoever creates, changes or deletes a tenant holds this from before the commit until the
    /// change is in force: they take effect in the order in which they are stored. All others wait
    /// meanwhile, so it is not held while a tenant's database is read.
    pub async fn turn(&self) -> OwnedMutexGuard<()> {
        Arc::clone(&self.changing).lock_owned().await
    }

    /// Puts the stored tenant into force, if it is served.
    pub fn apply(&self, tenant: &Tenant) {
        if let Some(served) = self.get(&tenant.slug) {
            // First, because a login registers its connection and then reads the standing.
            served.state.standing.store(Arc::new(tenant.into()));
            close_refused(&served.state, Timestamp::now());
        }
    }

    /// Closes the connections of the tenants and of the users that are over at `now`.
    pub fn close_ended(&self, now: Timestamp) {
        self.service.state.conns.close_ended(now);
        for open in self.realms.load().by_slug.values() {
            open.served.state.conns.close_ended(now);
            close_refused(&open.served.state, now);
        }
    }

    fn change(&self, change: impl Fn(&mut Realms)) {
        self.realms.rcu(|realms| {
            let mut realms = Realms::clone(realms);
            change(&mut realms);
            realms
        });
    }

    /// Ends a deleted tenant and removes its folder. The task goes on without the caller; what a stop
    /// of the server interrupts goes on at the next start.
    pub fn close(self: &Arc<Self>, id: i64) -> JoinHandle<()> {
        let of_id = |open: &&Open| open.served.state.realm == Realm::Tenant(id);
        // One whose database could not be opened is not here.
        let open = self.realms.load().by_slug.values().find(of_id).cloned();
        self.remove(id, open)
    }

    /// Goes on with the deletion of a tenant that a stop of the server has interrupted. Without a
    /// `state` its database cannot be opened.
    pub fn close_deleted(self: &Arc<Self>, id: i64, state: Option<Arc<AppState>>) {
        let open = state.map(|state| self.start(Served::new(state)).1);
        self.remove(id, open);
    }

    fn remove(self: &Arc<Self>, id: i64, open: Option<Open>) -> JoinHandle<()> {
        if let Some(open) = &open {
            let state = &open.served.state;
            self.change(|realms| {
                let is_other = |open: &Open| !Arc::ptr_eq(&open.served.state, state);
                realms.by_slug.retain(|_, open| is_other(open));
                realms.closing.push(Arc::clone(state));
            });
        }
        let tenants = Arc::clone(self);
        self.tasks.spawn(async move {
            if let Some(open) = open
                && !tenants.finish(open).await
            {
                return;
            }
            let shared = Arc::clone(&tenants.service.state.shared);
            let removed = spawn_blocking(move || files::remove_tenant(&shared.config, id)).await;
            if let Err(error) = removed.map_err(anyhow::Error::from).flatten() {
                let error = format!("{error:#}");
                tracing::error!(
                    error,
                    "the folder of a deleted tenant is left until the next start"
                );
            }
        })
    }

    /// Stores and exports the last records of a deleted tenant and closes its database. `false` when
    /// the server stops meanwhile, which then does the same for all realms.
    async fn finish(&self, open: Open) -> bool {
        let state = &open.served.state;
        state.conns.close_all();
        // Each one stores its last records and notes its end in the log before it is gone.
        while state.conns.count() > 0 {
            sleep(LOOK_AGAIN).await;
        }
        open.stop.cancel();
        open.records.close();
        open.records.wait().await;
        state.span().in_scope(|| state.audit.flush());
        let exported = export::catch_up(state).instrument(state.span());
        if self.stop.run_until_cancelled(exported).await.is_none() {
            return false;
        }
        self.change(|realms| {
            let closing = &mut realms.closing;
            closing.retain(|closing| !Arc::ptr_eq(closing, state));
        });
        let state = Arc::clone(state);
        let closed = spawn_blocking(move || state.span().in_scope(|| state.db.close()));
        if let Err(error) = closed.await {
            tracing::error!(%error, "closing the database of a deleted tenant failed");
        }
        true
    }

    /// Serves the tenant that [`files::create_tenant`] has created, from now on.
    pub async fn open(&self, tenant: &Tenant) -> anyhow::Result<()> {
        let shared = Arc::clone(&self.service.state.shared);
        let (id, standing) = (tenant.id, tenant.into());
        let open = move || {
            let key = files::master_key(&shared.config)?;
            open_tenant(shared, &key, id, standing)
        };
        let state = Arc::new(spawn_blocking(open).await??);
        let context = "putting the policies of a new tenant into force";
        let reloaded = state.reload().instrument(state.span()).await;
        reloaded.context(context)?;
        let (slug, open) = self.start(Served::new(state));
        self.change(|realms| {
            realms.by_slug.insert(Arc::clone(&slug), open.clone());
        });
        Ok(())
    }

    fn start(&self, tenant: Served) -> (Arc<str>, Open) {
        let state = &tenant.state;
        let (stop, records) = (self.stop.child_token(), TaskTracker::new());
        let writer = records::run(Arc::clone(state), stop.clone()).instrument(state.span());
        self.tasks.spawn(records.track_future(writer));
        let slug = Arc::clone(&state.standing.load().slug);
        let open = Open {
            served: Arc::new(tenant),
            stop,
            records,
        };
        (slug, open)
    }

    /// Waits until every usage record is queued for its database and no deleted tenant is being
    /// closed. Only once no connection is left: one that still ran could not store its records.
    pub async fn end_records(&self) {
        self.stop.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }
}

fn close_refused(state: &AppState, now: Timestamp) {
    if state.refusal(now).is_some() {
        state.conns.close_all();
    }
}

/// The state of a tenant with its own database. Nothing is in force yet. Blocks.
pub(crate) fn open_tenant(
    shared: Arc<Shared>,
    key: &MasterKey,
    id: i64,
    standing: Standing,
) -> anyhow::Result<AppState> {
    let realm = Realm::Tenant(id);
    let slug = Arc::clone(&standing.slug);
    let context = || format!("opening the database of {slug}");
    let db = files::database(&shared.config, realm).with_context(context)?;
    let counted = db
        .read_blocking(store::monthly_use::all)
        .with_context(context)?;
    let cipher = key.cipher(realm);
    let state = AppState::new(shared, (realm, standing), Arc::new(db), cipher);
    // What the policies have counted goes on where the server stopped.
    for (of, month, spent) in counted {
        state.counters.restore(of, month, spent);
    }
    Ok(state)
}

#[cfg(test)]
mod tests {
    use serde_json::Map;
    use tokio::time::timeout;

    use super::*;
    use crate::{
        audit::{Actor, Event, Kind, Severity},
        conns::Holder,
        server::testing,
    };

    #[tokio::test]
    async fn a_tenant_is_removed_once_the_end_of_its_last_connection_is_exported() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = testing::tenants(&dir);
        let state = Arc::clone(&tenants.get("acme").expect("a tenant").state);
        let config = &state.shared.config;
        tokio::spawn(export::run(Arc::clone(&tenants), CancellationToken::new()));
        let holder = Holder {
            user_id: 1,
            key_id: 1,
            ends_at: None,
        };
        let conn = state.conns.register(holder, None).expect("the first one");

        let mut closed = tenants.close(1);
        conn.close.cancelled().await;
        // As when the client does not answer the goodbye.
        let early = timeout(Duration::from_millis(500), &mut closed).await;
        assert!(early.is_err(), "the connection is still open");
        state.audit.note(&Event {
            kind: Kind::ConnectionClosed,
            severity: Severity::Info,
            actor: Actor::default(),
            target: None,
            detail: Map::new(),
        });
        drop(conn);
        let closed = timeout(Duration::from_secs(10), closed).await;
        closed.expect("it is not held up").expect("no panic");
        let exported = config.audit_file.as_ref().expect("the export is on");
        let exported = tokio::fs::read_to_string(exported).await;
        let exported = exported.expect("the export file");
        assert!(exported.contains("connection.closed"), "{exported}");
        assert!(!files::tenant_folder(config, 1).exists());
    }

    #[tokio::test]
    async fn users_are_cut_off_at_their_end_date_in_every_realm() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = testing::tenants(&dir);
        let end = Timestamp::constant(1_800_000_000, 0);
        let realms = tenants.realms();
        let conns: Vec<_> = realms
            .iter()
            .map(|state| {
                let holder = Holder {
                    user_id: 1,
                    key_id: 1,
                    ends_at: Some(end),
                };
                state.conns.register(holder, None).expect("the first one")
            })
            .collect();

        tenants.close_ended(end);
        let closed = conns.iter().map(|conn| conn.close.is_cancelled());
        assert_eq!(closed.collect::<Vec<_>>(), [true, true]);
    }
}
