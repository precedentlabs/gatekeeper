//! What every connection and request shares.

use std::{sync::Arc, time::Duration};

use anyhow::Context as _;
use arc_swap::ArcSwap;
use foldhash::HashMap;
use gk_policy::{Compiled, Counters, Engine, PolicySet};
use jiff::Timestamp;
use rusqlite::Connection;
use russh::keys::ssh_key::Fingerprint;
use tokio::sync::Semaphore;

use crate::{
    audit::Audit,
    catalog::{Catalog, Model, UserToken},
    config::Config,
    conns::Conns,
    db::Db,
    error::ApiError,
    proxy::{ProxyState, balance::Balancer},
    seal::Cipher,
    store::{groups, models, policies, providers, user_tokens},
};

/// Usage reports at once. One can take half a second, and any key may ask for as many as it likes.
const MAX_REPORTS: usize = 4;
/// Lists of models asked for with a user's token at once, of all users together: one user may start
/// many checks at the same moment, and each answer holds up to 8 MiB and more once it is parsed.
const MAX_USER_LISTS: usize = 16;

#[expect(clippy::disallowed_types, reason = "held while the database is read")]
type ReloadLock = tokio::sync::Mutex<()>;

pub struct AppState {
    pub config: Config,
    pub db: Arc<Db>,
    pub audit: Audit,
    pub conns: Arc<Conns>,
    /// A usage report holds a permit until it has left the blocking pool, which logins and
    /// [`Self::reload`] need too.
    pub reports: Arc<Semaphore>,
    /// A request with a user's token for a list of models holds a permit until the list is parsed.
    pub user_lists_at_once: Arc<Semaphore>,
    pub cipher: Arc<Cipher>,
    /// Of the SSH host key; every invite carries it.
    pub host_fingerprint: Fingerprint,
    /// What the policies have counted; goes on over a [`Self::reload`].
    pub counters: Counters,
    pub balancer: Arc<Balancer>,
    /// For all requests to endpoints.
    pub upstream: reqwest::Client,
    pub proxy: ProxyState,
    /// Load it once per request: two loads may see different states.
    pub live: ArcSwap<Snapshot>,
    /// Keeps an older read of the database from replacing a newer one.
    reload: ReloadLock,
}

/// Policies, models and user tokens of one state of the database.
pub struct Snapshot {
    pub policy: Compiled,
    pub catalog: Catalog,
    /// By user and provider; only of providers that require them.
    pub tokens: HashMap<(i64, i64), Arc<UserToken>>,
}

impl AppState {
    /// Grants nothing until the first [`Self::reload`].
    pub fn new(
        config: Config,
        db: Arc<Db>,
        cipher: Cipher,
        host_fingerprint: Fingerprint,
    ) -> anyhow::Result<Self> {
        let session_idle = Duration::from_mins(config.session_idle_minutes.get().into());
        Ok(Self {
            config,
            audit: Audit::new(Arc::clone(&db)),
            db,
            conns: Arc::new(Conns::new(Timestamp::now())),
            reports: Arc::new(Semaphore::new(MAX_REPORTS)),
            user_lists_at_once: Arc::new(Semaphore::new(MAX_USER_LISTS)),
            cipher: Arc::new(cipher),
            host_fingerprint,
            counters: Counters::default(),
            balancer: Arc::new(Balancer::new(session_idle)),
            upstream: upstream_client()?,
            proxy: ProxyState::default(),
            live: ArcSwap::from_pointee(Snapshot {
                policy: Engine::compile(&PolicySet::default()),
                catalog: Catalog::default(),
                tokens: HashMap::default(),
            }),
            reload: ReloadLock::default(),
        })
    }

    /// Puts the stored policies, groups, models, endpoints, prices and user tokens into force. Call
    /// it after every commit that changes one of them. After an error the previous state stays in
    /// force; discovery calls it again every few minutes, so a committed change is not lost.
    pub async fn reload(&self) -> Result<(), ApiError> {
        let _turn = self.reload.lock().await;
        let cipher = Arc::clone(&self.cipher);
        let snapshot = self
            .db
            .read(move |conn| Snapshot::read(conn, &cipher))
            .await?;
        // Before any request sees the new endpoints: the balancer refuses those it does not know.
        self.balancer.refresh(&snapshot.catalog);
        self.live.store(Arc::new(snapshot));
        Ok(())
    }
}

impl Snapshot {
    fn read(conn: &Connection, cipher: &Cipher) -> rusqlite::Result<Self> {
        let catalog = models::catalog(conn, providers::served(conn, cipher)?)?;
        let groups = groups::list(conn)?.into_iter();
        let policies = PolicySet {
            policies: policies::list(conn)?,
            group_members: groups.map(|group| (group.id, group.user_ids)).collect(),
            published: catalog
                .models()
                .map(|model| (model.id, model.provider_id))
                .collect(),
        };
        Ok(Self {
            policy: Engine::compile(&policies),
            catalog,
            tokens: user_tokens::all(conn, cipher)?,
        })
    }

    /// Whether a policy lets the user reach a published model of the provider.
    pub fn has_access(&self, user: i64, provider_id: i64) -> bool {
        let mut models = self.catalog.models();
        models.any(|model| model.provider_id == provider_id && self.policy.can_use(user, model.id))
    }

    /// The user's token for the provider of `model`: `None` when it requires none, an error when it
    /// is missing. The one place that decides this; whether the user may use the model at all has
    /// to be known before.
    pub fn user_token(
        &self,
        user: i64,
        model: &Model,
    ) -> Result<Option<&Arc<UserToken>>, ApiError> {
        if !model.per_user_token {
            return Ok(None);
        }
        let token = self.tokens.get(&(user, model.provider_id));
        token.map(Some).ok_or_else(|| ApiError::UserTokenRequired {
            provider: model.provider.clone(),
        })
    }
}

fn upstream_client() -> anyhow::Result<reqwest::Client> {
    reqwest::Client::builder()
        .connect_timeout(Duration::from_secs(10))
        // Between two reads: a model may think for minutes before the next byte.
        .read_timeout(Duration::from_mins(15))
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .build()
        .context("creating the HTTP client for endpoints")
}

#[cfg(test)]
mod tests {
    use gk_policy::{Policy, Target};
    use tokio::time::Instant;

    use super::*;
    use crate::{
        catalog::{Api, AuthStyle, Credential},
        prices::Prices,
        proxy::balance::Want,
        server::testing::state,
        store::{
            prices::{self, PriceRow},
            providers::OnNewHost,
            testing::{
                ADMIN, NOW, add_endpoint, add_endpoint_with, add_model, add_policy, add_provider,
                add_user, endpoint, model, policy, require_tokens, set_token, token_options, write,
            },
        },
    };

    /// What a request of `user` for `name` finds: the upstream name and output price, if allowed.
    fn found(state: &AppState, user: i64, name: &str) -> Option<(String, Option<i64>)> {
        let live = state.live.load();
        let model = live.catalog.by_name(name)?;
        let route = &model.routes[0];
        live.policy
            .can_use(user, model.id)
            .then(|| (route.upstream_name.to_string(), route.prices.output))
    }

    fn grant(user_id: i64, provider_id: i64) -> Policy {
        let targets = [Target::User { user_id }, Target::Provider { provider_id }];
        let mut policy = policy("all", &targets, &[(0, 1)]);
        policy.blocks[1].settings.all_models = true;
        policy
    }

    #[tokio::test]
    async fn a_reload_puts_every_change_into_force_at_once_or_none() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let db = &state.db;
        let alice = add_user(db, "alice").await;
        let local = add_provider(db, "local").await;
        let gpu = add_endpoint(db, local, "gpu").await;
        let qwen = add_model(db, local, "qwen", &[gpu]).await;
        let mut hidden = model("hidden", &[gpu]);
        hidden.published = false;
        write(db, move |t| models::create(t, NOW, ADMIN, local, &hidden))
            .await
            .expect("a new model");
        let all = add_policy(db, grant(alice, local)).await.expect("valid");
        assert_eq!(found(&state, alice, "qwen"), None, "not in force yet");
        state.reload().await.expect("reloads");
        assert_eq!(
            found(&state, alice, "qwen"),
            Some(("qwen".to_owned(), None))
        );
        assert_eq!(found(&state, alice, "hidden"), None);

        let running = state.live.load_full();
        let published = running.catalog.by_name("qwen").expect("published");
        let shown = [
            &published.display_name,
            &published.description,
            &published.provider,
        ];
        assert_eq!(
            shown.map(|text| &**text),
            ["qwen (shown)", "About qwen.", "local"]
        );
        let want = Want {
            user: alice,
            model: published,
            api: Api::Chat,
            session: None,
            forced: None,
            tried: &[],
            arrived: Instant::now(),
        };
        let picked = state.balancer.try_pick(&want, true);
        assert!(picked.is_ok(), "the balancer knows the endpoint");
        drop(picked);

        let mut renamed = model("qwen3", &[gpu]);
        "Qwen/Qwen3".clone_into(&mut renamed.endpoints[0].upstream_name);
        write(db, move |t| {
            models::update(t, NOW, ADMIN, qwen, &renamed)?;
            let prices = Prices {
                output: Some(4),
                ..Prices::default()
            };
            let row = PriceRow {
                model_id: qwen,
                endpoint_id: gpu,
                prices,
            };
            prices::put(t, NOW, ADMIN, &[row])?;
            // As if the row was damaged.
            t.execute("UPDATE policy_block SET settings = '{'", [])?;
            Ok(())
        })
        .await
        .expect("valid changes");
        state
            .reload()
            .await
            .expect_err("the policy is not readable");
        assert_eq!(
            found(&state, alice, "qwen"),
            Some(("qwen".to_owned(), None)),
            "the old state stays whole"
        );

        // Once the row is readable, the next reload catches up with all of it.
        let settings = serde_json::to_string(&all.blocks[1].settings).expect("serialises");
        write(db, move |t| {
            t.execute("UPDATE policy_block SET settings = ?1", [settings])?;
            Ok(())
        })
        .await
        .expect("a valid statement");
        state.reload().await.expect("reloads");
        assert_eq!(found(&state, alice, "qwen"), None);
        assert_eq!(
            found(&state, alice, "qwen3"),
            Some(("Qwen/Qwen3".to_owned(), Some(4)))
        );
        // A request that started before keeps what it was admitted with.
        assert_eq!(published.routes[0].prices.output, None);
    }

    /// Whether the endpoint is in use and takes user tokens, and what each user would send.
    fn sent(state: &AppState, users: [i64; 3]) -> (bool, bool, [Result<String, String>; 3]) {
        let live = state.live.load();
        let model = live.catalog.by_name("qwen").expect("published");
        let endpoint = &model.routes[0].endpoint;
        let is_per_user = matches!(endpoint.credential, Credential::PerUser(AuthStyle::Bearer));
        let tokens = users.map(|user| match live.user_token(user, model) {
            Ok(token) => Ok(token.and_then(|t| t.header(AuthStyle::Bearer)).map_or_else(
                || "none".to_owned(),
                |(_, value)| value.to_str().expect("text").to_owned(),
            )),
            Err(error) => Err(error.to_string()),
        });
        (endpoint.enabled, is_per_user, tokens)
    }

    #[tokio::test]
    async fn a_provider_with_user_tokens_needs_no_key_of_its_own_but_each_user_a_usable_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let (db, cipher) = (&state.db, &state.cipher);
        let local = add_provider(db, "local").await;
        let mut gpu = endpoint("gpu");
        gpu.auth_style = AuthStyle::Bearer;
        let gpu = add_endpoint_with(db, local, gpu).await;
        add_model(db, local, "qwen", &[gpu]).await;
        let users = [
            add_user(db, "alice").await,
            add_user(db, "bob").await,
            add_user(db, "carol").await,
        ];
        let [alice, bob, _] = users;
        require_tokens(db, local, OnNewHost::Delete).await;
        for user in [alice, bob] {
            let set = set_token(db, cipher, ADMIN, (user, local), "sk-user").await;
            set.expect("the switch is on");
        }
        write(db, move |t| {
            t.execute("UPDATE endpoint SET api_key_enc = 'v1:damaged'", [])?;
            t.execute(
                "UPDATE user_token SET token_enc = 'v1:damaged' WHERE user_id = ?1",
                [bob],
            )?;
            Ok(())
        })
        .await
        .expect("valid statements");
        state.reload().await.expect("reloads");
        let missing = "The provider local needs your own token. Set it on the Models page of \
                       GateKeeper.";
        let missing = || Err(missing.to_owned());
        let expected = [Ok("Bearer sk-user".to_owned()), missing(), missing()];
        assert_eq!(sent(&state, users), (true, true, expected));

        // Without the switch the endpoint's own key counts again, and that one is damaged.
        write(db, token_options(local, false, Some(OnNewHost::Delete)))
            .await
            .expect("off with the choice");
        state.reload().await.expect("reloads");
        let none = [(); 3].map(|()| Ok("none".to_owned()));
        assert_eq!(sent(&state, users), (false, false, none));
    }
}
