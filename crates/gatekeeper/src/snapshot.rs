//! One state of the database as the requests see it, which
//! [`AppState::reload`](crate::state::AppState::reload) reads: policies, models, user tokens, what
//! monthly limits show, and in the service what tenants may use.
//!
//! The catalog of a tenant names its global models too, but a tenant that is busy reloads late:
//! whether it may still use one, and on which terms, only [`Globals`] tells.

use std::sync::Arc;

use foldhash::{HashMap, HashSet};
use gk_policy::{Compiled, Engine, PolicySet};
use jiff::tz::TimeZone;
use rusqlite::Connection;
use uuid::Uuid;

use crate::{
    catalog::{Catalog, Model, UserToken},
    error::ApiError,
    realm::Realm,
    seal::Cipher,
    store::{
        assignments::{self, Assignment},
        groups, mirror, models, policies, providers, settings, user_tokens,
    },
};

/// Policies, models, user tokens and what monthly limits show, of one state of the database.
pub struct Snapshot {
    pub policy: Compiled,
    pub catalog: Catalog,
    /// By user and provider; only of providers that require them.
    pub tokens: HashMap<(i64, i64), Arc<UserToken>>,
    /// From how many percent of a policy's monthly limit on to warn.
    pub warn_percent: u8,
    /// The name of what each block with a monthly limit stands for.
    pub block_names: HashMap<Uuid, String>,
    /// The mirrored providers of a tenant, as (id at the service, id in the tenant), in the order of
    /// [`mirror::list`].
    pub mirrored: Vec<(i64, i64)>,
}

impl Snapshot {
    pub(crate) fn read(
        conn: &Connection,
        cipher: &Cipher,
        realm: Realm,
        globals: &Globals,
    ) -> rusqlite::Result<Self> {
        let mut catalog = models::catalog(conn, providers::served(conn, cipher)?)?;
        let mut mirrored = Vec::new();
        if let Realm::Tenant(tenant) = realm {
            for provider in &mirror::list(conn)? {
                mirrored.push((provider.service_id, provider.id));
                let assigned = globals.assigned_models(tenant, provider);
                assigned.for_each(|model| catalog.add_global(model));
            }
        }
        let groups = groups::list(conn)?.into_iter();
        let policies = PolicySet {
            policies: policies::list(conn)?,
            group_members: groups.map(|group| (group.id, group.user_ids)).collect(),
            published: catalog
                .models()
                .map(|model| (model.id, model.provider_id))
                .collect(),
        };
        let mut block_names = HashMap::default();
        let blocks = policies.policies.iter().flat_map(|policy| &policy.blocks);
        for block in blocks.filter(|block| block.settings.has_monthly_limit()) {
            if let Some(name) = policies::target_name(conn, block.target)? {
                block_names.insert(block.id, name);
            }
        }
        Ok(Self {
            policy: Engine::compile(&policies),
            catalog,
            tokens: user_tokens::all(conn, cipher)?,
            warn_percent: settings::warn_percent(conn)?,
            block_names,
            mirrored,
        })
    }

    /// Whether a policy lets the user reach a published model of the provider.
    pub fn has_access(&self, user: i64, provider_id: i64) -> bool {
        self.policy.has_access(user, provider_id)
    }

    /// The published models that a policy lets the user reach.
    pub fn models_of(&self, user: i64) -> impl Iterator<Item = &Arc<Model>> {
        let reached: HashSet<i64> = self.policy.models(user).collect();
        let models = self.catalog.models();
        models.filter(move |model| reached.contains(&model.id))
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
    pub fn assignment(&self, tenant: i64, provider_id: i64) -> Option<&Arc<Assignment>> {
        let mut assignments = self.assigned_to(tenant).iter();
        assignments.find(|assignment| assignment.provider_id == provider_id)
    }

    /// The published model with this id of the service and its assignment, if the tenant may use it.
    fn find_offer(&self, tenant: i64, model_id: i64) -> Option<(&Arc<Assignment>, &Model)> {
        let model = self.models.get(&model_id)?;
        let assignment = self.assignment(tenant, model.provider_id)?;
        assignment.covers(model).then_some((assignment, model))
    }

    /// The models of a mirrored provider that the tenant may use, under the ids of their mirrors.
    fn assigned_models(
        &self,
        tenant: i64,
        provider: &mirror::Provider,
    ) -> impl Iterator<Item = Model> {
        provider.models.iter().filter_map(move |mirror| {
            let (assignment, model) = self.find_offer(tenant, mirror.service_id)?;
            Some(model.assigned([mirror.id, provider.id], assignment))
        })
    }

    /// Whether a realm may still use a model of its catalog; its own ones always.
    pub fn is_offered(&self, model: &Model) -> bool {
        let global = model.global.as_ref();
        global.is_none_or(|global| {
            self.find_offer(global.assignment.tenant_id, global.model_id)
                .is_some()
        })
    }

    /// A model of a realm's catalog with the assignment, prices and endpoints that are in force
    /// now, however old the catalog is. `None` if the realm may not use it any more.
    pub fn in_force(&self, model: &Arc<Model>) -> Option<Arc<Model>> {
        let Some(global) = &model.global else {
            return Some(Arc::clone(model));
        };
        let (assignment, of_service) =
            self.find_offer(global.assignment.tenant_id, global.model_id)?;
        // Each state of the service has assignments of its own.
        Some(if Arc::ptr_eq(assignment, &global.assignment) {
            Arc::clone(model)
        } else {
            Arc::new(of_service.assigned([model.id, model.provider_id], assignment))
        })
    }

    /// Each assignment of the tenant with the published models that it covers.
    pub fn offered(
        &self,
        tenant: i64,
    ) -> impl Iterator<Item = (&Assignment, impl Iterator<Item = &Model>)> {
        self.assigned_to(tenant).iter().map(|assignment| {
            let models = self.models.values().map(|model| &**model);
            (
                &**assignment,
                models.filter(|model| assignment.covers(model)),
            )
        })
    }
}
