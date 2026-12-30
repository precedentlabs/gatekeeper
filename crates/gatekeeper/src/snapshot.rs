//! One state of the database as the requests see it, which
//! [`AppState::reload`](crate::state::AppState::reload) reads: the policies, models, user tokens and
//! warning level, and in the service what tenants may use.

use std::sync::Arc;

use foldhash::HashMap;
use gk_policy::{Compiled, Engine, PolicySet};
use jiff::tz::TimeZone;
use rusqlite::Connection;

use crate::{
    catalog::{Catalog, Model, UserToken},
    error::ApiError,
    seal::Cipher,
    store::{
        assignments::{self, Assignment},
        groups, models, policies, providers, settings, user_tokens,
    },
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

/// The models of the service, and what is assigned of them to tenants.
#[derive(Default)]
pub struct Globals {
    /// The published ones, by the service's id.
    pub models: HashMap<i64, Arc<Model>>,
    /// By tenant, and then ordered by the service's id of the provider.
    pub assignments: HashMap<i64, Vec<Arc<Assignment>>>,
}

impl Globals {
    /// `catalog` is that of the service, from the same state of its database.
    pub(crate) fn read(
        conn: &Connection,
        catalog: &Catalog,
        zone: &TimeZone,
    ) -> rusqlite::Result<Self> {
        let models = catalog.models();
        Ok(Self {
            models: models.map(|model| (model.id, Arc::clone(model))).collect(),
            assignments: assignments::all(conn, zone)?,
        })
    }

    pub fn assigned_to(&self, tenant: i64) -> &[Arc<Assignment>] {
        self.assignments.get(&tenant).map_or(&[], Vec::as_slice)
    }

    /// The assignment of one provider, by the service's id.
    pub fn assignment(&self, tenant: i64, provider_id: i64) -> Option<&Assignment> {
        let mut assignments = self.assigned_to(tenant).iter();
        let assignment = assignments.find(|assignment| assignment.provider_id == provider_id);
        assignment.map(|assignment| &**assignment)
    }

    /// Each assignment of the tenant with the published models that it covers.
    pub fn offered(
        &self,
        tenant: i64,
    ) -> impl Iterator<Item = (&Assignment, impl Iterator<Item = &Model>)> {
        self.assigned_to(tenant).iter().map(|assignment| {
            let models = self.models.values().map(|model| &**model);
            let covered = models.filter(|model| {
                model.provider_id == assignment.provider_id
                    && assignment.terms.models.contains(model.id)
            });
            (&**assignment, covered)
        })
    }
}
