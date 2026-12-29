//! The realms that a server serves: the service and its tenants.

use std::{iter, sync::Arc};

use anyhow::Context as _;
use arc_swap::ArcSwap;
use axum::Router;
use foldhash::HashMap;
use gk_proto::login;
use tokio::task::spawn_blocking;
use tokio_util::{sync::CancellationToken, task::TaskTracker};
use tracing::Instrument as _;

use crate::{
    files,
    proxy::records,
    realm::{Realm, Standing},
    router,
    seal::MasterKey,
    state::{AppState, Shared},
    store,
};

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
    by_slug: ArcSwap<HashMap<Arc<str>, Arc<Served>>>,
    /// Those that write the usage records of a tenant.
    tasks: TaskTracker,
    stop: CancellationToken,
}

impl Tenants {
    /// Runs until [`Self::end_records`].
    pub fn new(service: Served, tenants: impl IntoIterator<Item = Served>) -> Arc<Self> {
        let new = Self {
            service: Arc::new(service),
            by_slug: ArcSwap::default(),
            tasks: TaskTracker::new(),
            stop: CancellationToken::new(),
        };
        let tenants = tenants.into_iter().map(|tenant| new.start(tenant));
        new.by_slug.store(Arc::new(tenants.collect()));
        let new = Arc::new(new);
        // A test may serve the same service twice; the first one stays.
        let _ = new.service.state.tenants.set(Arc::downgrade(&new));
        new
    }

    pub fn get(&self, slug: &str) -> Option<Arc<Served>> {
        self.by_slug.load().get(slug).map(Arc::clone)
    }

    /// The realm that the first part of a login names.
    pub fn realm(&self, name: &str) -> Option<Arc<Served>> {
        if name == login::SERVICE {
            Some(Arc::clone(&self.service))
        } else {
            self.get(name)
        }
    }

    /// Those served now, the service first.
    pub fn realms(&self) -> Vec<Arc<AppState>> {
        let tenants = self.by_slug.load();
        iter::once(&self.service)
            .chain(tenants.values())
            .map(|served| Arc::clone(&served.state))
            .collect()
    }

    /// Serves the tenant that [`files::create_tenant`] has created, from now on.
    pub async fn open(&self, id: i64) -> anyhow::Result<()> {
        let shared = Arc::clone(&self.service.state.shared);
        let read = shared
            .service_db
            .read(move |conn| store::tenants::get(conn, id));
        let standing = read.await?;
        let open = move || {
            let key = files::master_key(&shared.config)?;
            open_tenant(shared, &key, (id, standing))
        };
        let state = Arc::new(spawn_blocking(open).await??);
        let context = "putting the policies of a new tenant into force";
        let reloaded = state.reload().instrument(state.span()).await;
        reloaded.context(context)?;
        let (slug, served) = self.start(Served::new(state));
        self.by_slug.rcu(|tenants| {
            let mut tenants = HashMap::clone(tenants);
            tenants.insert(Arc::clone(&slug), Arc::clone(&served));
            tenants
        });
        Ok(())
    }

    fn start(&self, tenant: Served) -> (Arc<str>, Arc<Served>) {
        let state = &tenant.state;
        let records = records::run(Arc::clone(state), self.stop.clone());
        self.tasks.spawn(records.instrument(state.span()));
        let slug = Arc::clone(&state.standing.load().slug);
        (slug, Arc::new(tenant))
    }

    /// Waits until every usage record is queued for its database. Only once no connection is left:
    /// one that still ran could not store its records.
    pub async fn end_records(&self) {
        self.stop.cancel();
        self.tasks.close();
        self.tasks.wait().await;
    }
}

/// The state of a tenant with its own database. Nothing is in force yet. Blocks.
pub(crate) fn open_tenant(
    shared: Arc<Shared>,
    key: &MasterKey,
    (id, standing): (i64, Standing),
) -> anyhow::Result<AppState> {
    let realm = Realm::Tenant(id);
    let context = || format!("opening the database of {}", standing.slug);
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
