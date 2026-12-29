//! One state of the database as the requests see it: the policies, models, user tokens and warning
//! level that [`AppState::reload`](crate::state::AppState::reload) reads.

use std::sync::Arc;

use foldhash::HashMap;
use gk_policy::{Compiled, Engine, PolicySet};
use rusqlite::Connection;

use crate::{
    catalog::{Catalog, Model, UserToken},
    error::ApiError,
    seal::Cipher,
    store::{groups, models, policies, providers, settings, user_tokens},
};

/// Policies, models, user tokens and warning level of one state of the database.
pub struct Snapshot {
    pub policy: Compiled,
    pub catalog: Catalog,
    /// By user and provider; only of providers that require them.
    pub tokens: HashMap<(i64, i64), Arc<UserToken>>,
    /// From how many percent of a policy's monthly limit on to warn.
    pub warn_percent: u8,
}

impl Snapshot {
    pub(crate) fn read(conn: &Connection, cipher: &Cipher) -> rusqlite::Result<Self> {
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
            warn_percent: settings::warn_percent(conn)?,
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
