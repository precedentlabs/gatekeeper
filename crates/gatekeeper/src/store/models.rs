//! Models that users can ask for, and the endpoints that serve them.

use std::sync::Arc;

use foldhash::{HashMap, HashSet};
use gk_policy::Target;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Change, name, name_is_free, policies, prices, providers};
use crate::{
    audit::Actor,
    catalog::{self, Catalog, Route},
    error::ApiError,
    prices::Prices,
    realm::Realm,
};

#[derive(Serialize)]
pub struct Model {
    pub id: i64,
    pub provider_id: i64,
    pub public_name: String,
    pub display_name: String,
    pub description: String,
    pub published: bool,
    #[serde(flatten)]
    pub prices: Prices,
    /// Whether its reported cost is too low.
    pub unpriced: bool,
    /// By endpoint id.
    pub endpoints: Vec<ModelEndpoint>,
}

/// An endpoint that serves a model.
#[derive(Serialize)]
pub struct ModelEndpoint {
    pub endpoint_id: i64,
    pub upstream_name: String,
}

/// Everything about a model that can change, except its prices.
#[derive(Deserialize)]
pub struct ModelUpdate {
    pub public_name: String,
    pub display_name: String,
    pub description: String,
    pub published: bool,
    pub endpoints: Vec<ServedBy>,
}

/// An endpoint and the name of the model there.
#[derive(Deserialize)]
pub struct ServedBy {
    pub endpoint_id: i64,
    pub upstream_name: String,
}

impl Model {
    const COLUMNS: &str = "id, provider_id, public_name, display_name, description, published";

    fn from_row(conn: &Connection, row: &Row<'_>) -> rusqlite::Result<Self> {
        let id = row.get(0)?;
        let prices = prices::from_row(row, 6)?;
        Ok(Self {
            id,
            provider_id: row.get(1)?,
            public_name: row.get(2)?,
            display_name: row.get(3)?,
            description: row.get(4)?,
            published: row.get(5)?,
            prices,
            unpriced: prices.unpriced(),
            endpoints: conn
                .prepare_cached(
                    "SELECT endpoint_id, upstream_name FROM model_endpoint \
                     WHERE model_id = ?1 ORDER BY endpoint_id",
                )?
                .query_map([id], |row| {
                    Ok(ModelEndpoint {
                        endpoint_id: row.get(0)?,
                        upstream_name: row.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<_>>()?,
        })
    }
}

/// Every own model, oldest first.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Model>> {
    conn.prepare_cached(&format!(
        "SELECT {}, {} FROM model WHERE service_id IS NULL ORDER BY id",
        Model::COLUMNS,
        prices::COLUMNS
    ))?
    .query_map([], |row| Model::from_row(conn, row))?
    .collect()
}

/// `NotFound` also for the mirror of a global model, so that every change to one is refused.
pub fn get(conn: &Connection, id: i64) -> Result<Model, ApiError> {
    conn.prepare_cached(&format!(
        "SELECT {}, {} FROM model WHERE id = ?1 AND service_id IS NULL",
        Model::COLUMNS,
        prices::COLUMNS
    ))?
    .query_row([id], |row| Model::from_row(conn, row))
    .optional()?
    .ok_or(ApiError::NotFound)
}

/// The provider of every model, mirrors too: a policy may name them.
pub(super) fn providers(conn: &Connection) -> rusqlite::Result<HashMap<i64, i64>> {
    conn.prepare_cached("SELECT id, provider_id FROM model")?
        .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))?
        .collect()
}

/// The published own models, served by `endpoints`, which has to hold every endpoint.
pub fn catalog(conn: &Connection, endpoints: Vec<catalog::Endpoint>) -> rusqlite::Result<Catalog> {
    let endpoints: HashMap<i64, Arc<catalog::Endpoint>> = endpoints
        .into_iter()
        .map(|endpoint| (endpoint.id, Arc::new(endpoint)))
        .collect();
    let mut routes = conn.prepare_cached(
        "SELECT endpoint_id, upstream_name FROM model_endpoint \
         WHERE model_id = ?1 ORDER BY endpoint_id",
    )?;
    conn.prepare_cached(&format!(
        "SELECT model.id, provider_id, public_name, display_name, description, provider.name, \
         per_user_token, {} \
         FROM model JOIN provider ON provider.id = provider_id \
         WHERE published AND model.service_id IS NULL",
        prices::COLUMNS
    ))?
    .query_map([], |row| {
        let id = row.get(0)?;
        let routes = routes.query_map([id], |row| {
            let endpoint = endpoints.get(&row.get(0)?);
            Ok(Route {
                // A foreign key and one read transaction: it is there.
                endpoint: Arc::clone(endpoint.ok_or(rusqlite::Error::QueryReturnedNoRows)?),
                upstream_name: row.get(1)?,
            })
        })?;
        Ok(catalog::Model {
            id,
            provider_id: row.get(1)?,
            public_name: row.get(2)?,
            display_name: row.get(3)?,
            description: row.get(4)?,
            provider: row.get(5)?,
            per_user_token: row.get(6)?,
            prices: prices::from_row(row, 7)?,
            routes: routes.collect::<rusqlite::Result<_>>()?,
            global: None,
        })
    })?
    .collect()
}

/// Call it after every write that publishes a model or changes prices: what an invoice names has all
/// four prices, so nothing else is published in the service.
pub fn check_priced(conn: &Connection, realm: Realm) -> Result<(), ApiError> {
    let has_unpriced = || {
        conn.prepare_cached(
            "SELECT 1 FROM model WHERE published AND (price_in IS NULL \
             OR price_cache_read IS NULL OR price_cache_write IS NULL OR price_out IS NULL)",
        )?
        .exists([])
    };
    if realm == Realm::Service && has_unpriced()? {
        return Err(ApiError::PricesMissing);
    }
    Ok(())
}

/// Returns the id of the new model.
pub fn create(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    provider_id: i64,
    model: &ModelUpdate,
) -> Result<i64, ApiError> {
    providers::provider_name(transaction, provider_id)?;
    let public_name = name::valid_model(&model.public_name)?;
    let display_name = name::display(&model.display_name)?;
    let description = name::description(&model.description)?;
    name_is_free(
        transaction
            .prepare_cached(
                "INSERT INTO model \
                   (provider_id, public_name, display_name, description, published) \
                 VALUES (?1, ?2, ?3, ?4, ?5) \
                 ON CONFLICT (public_name) WHERE service_id IS NULL DO NOTHING",
            )?
            .execute(params![
                provider_id,
                public_name,
                display_name,
                description,
                model.published
            ])?,
    )?;
    let id = transaction.last_insert_rowid();
    set_endpoints(transaction, id, provider_id, &model.endpoints)?;
    let new = audited(transaction, &get(transaction, id)?)?;
    Change::created("model", public_name, new).append(transaction, now, actor)?;
    Ok(id)
}

pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    update: &ModelUpdate,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let old_fields = audited(transaction, &old)?;
    name_is_free(
        transaction
            .prepare_cached(
                "UPDATE OR IGNORE model SET public_name = ?2, display_name = ?3, \
                 description = ?4, published = ?5 WHERE id = ?1",
            )?
            .execute(params![
                id,
                name::valid_model(&update.public_name)?,
                name::display(&update.display_name)?,
                name::description(&update.description)?,
                update.published
            ])?,
    )?;
    set_endpoints(transaction, id, old.provider_id, &update.endpoints)?;
    let new = audited(transaction, &get(transaction, id)?)?;
    Change::edited("model", &old.public_name, old_fields, new).append(transaction, now, actor)
}

/// Deletes the model with its prices and policy blocks.
pub fn delete(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let old_fields = audited(transaction, &old)?;
    policies::raise_versions(transaction, Target::Model { model_id: id })?;
    transaction
        .prepare_cached("DELETE FROM model WHERE id = ?1")?
        .execute([id])?;
    Change::deleted("model", &old.public_name, old_fields).append(transaction, now, actor)
}

/// Only endpoints of the model's own provider are allowed: a request would wait forever for the
/// slot of another one.
fn set_endpoints(
    transaction: &Transaction<'_>,
    id: i64,
    provider_id: i64,
    endpoints: &[ServedBy],
) -> Result<(), ApiError> {
    let kept: HashSet<i64> = endpoints.iter().map(|to| to.endpoint_id).collect();
    if kept.len() < endpoints.len() {
        return Err(ApiError::InvalidRequest(
            "An endpoint can serve a model only once.",
        ));
    }
    for old in get(transaction, id)?.endpoints {
        if !kept.contains(&old.endpoint_id) {
            transaction
                .prepare_cached(
                    "DELETE FROM model_endpoint WHERE model_id = ?1 AND endpoint_id = ?2",
                )?
                .execute([id, old.endpoint_id])?;
        }
    }
    let mut upsert = transaction.prepare_cached(
        "INSERT INTO model_endpoint (model_id, endpoint_id, upstream_name) \
         SELECT ?1, id, ?4 FROM endpoint WHERE id = ?2 AND provider_id = ?3 \
         ON CONFLICT DO UPDATE SET upstream_name = excluded.upstream_name",
    )?;
    for ServedBy {
        endpoint_id,
        upstream_name,
    } in endpoints
    {
        let upstream_name = name::valid_model(upstream_name)?;
        if upsert.execute(params![id, endpoint_id, provider_id, upstream_name])? == 0 {
            return Err(ApiError::InvalidRequest(
                "A model can be served only by endpoints of its own provider.",
            ));
        }
    }
    Ok(())
}

/// The fields of a model that the audit log shows.
fn audited(conn: &Connection, model: &Model) -> rusqlite::Result<Value> {
    let endpoints: Vec<Value> = conn
        .prepare_cached(
            "SELECT name, upstream_name FROM model_endpoint \
             JOIN endpoint ON endpoint.id = endpoint_id WHERE model_id = ?1 ORDER BY endpoint_id",
        )?
        .query_map([model.id], |row| {
            let (name, upstream_name): (String, String) = (row.get(0)?, row.get(1)?);
            Ok(json!({ "endpoint": name, "upstream_name": upstream_name }))
        })?
        .collect::<rusqlite::Result<_>>()?;
    Ok(json!({
        "public_name": model.public_name,
        "display_name": model.display_name,
        "description": model.description,
        "published": model.published,
        "endpoints": endpoints,
    }))
}

#[cfg(test)]
mod tests {
    use super::{
        super::{
            prices::PriceRow,
            testing::{
                ADMIN, NOW, add_endpoint, add_model, add_provider, audit, model, open, write,
            },
        },
        *,
    };
    use crate::prices::Prices;

    #[tokio::test]
    async fn an_edit_keeps_the_prices_of_the_model() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let local = add_provider(&db, "local").await;
        let [a, b, c] = [
            add_endpoint(&db, local, "a").await,
            add_endpoint(&db, local, "b").await,
            add_endpoint(&db, local, "c").await,
        ];
        let qwen = add_model(&db, local, "qwen", &[a, b]).await;
        let priced = Prices {
            input: Some(5),
            output: Some(0),
            ..Prices::default()
        };
        let entries = audit(&db).await.len();
        write(&db, move |t| {
            let row = PriceRow {
                model_id: qwen,
                prices: priced,
            };
            prices::put(t, NOW, ADMIN, &[row])
        })
        .await
        .expect("valid prices");
        let mut change = model("qwen3", &[a, c]);
        "Qwen/Qwen3".clone_into(&mut change.endpoints[0].upstream_name);
        write(&db, move |t| update(t, NOW, ADMIN, qwen, &change))
            .await
            .expect("a valid change");

        let stored = db.read(move |conn| get(conn, qwen)).await.expect("exists");
        let endpoints: Vec<_> = stored
            .endpoints
            .iter()
            .map(|to| (to.endpoint_id, to.upstream_name.as_str()))
            .collect();
        assert_eq!(endpoints, [(a, "Qwen/Qwen3"), (c, "qwen3")]);
        assert!(stored.prices == priced, "{:?}", stored.prices);
        assert!(!stored.unpriced);

        write(&db, move |t| delete(t, NOW, ADMIN, qwen))
            .await
            .expect("exists");
        assert_eq!(
            audit(&db).await[entries + 1..],
            [
                r#"info admin.changed root qwen {"new":{"description":"About qwen3.","display_name":"qwen3 (shown)","endpoints":[{"endpoint":"a","upstream_name":"Qwen/Qwen3"},{"endpoint":"c","upstream_name":"qwen3"}],"public_name":"qwen3"},"object":"model","old":{"description":"About qwen.","display_name":"qwen (shown)","endpoints":[{"endpoint":"a","upstream_name":"qwen"},{"endpoint":"b","upstream_name":"qwen"}],"public_name":"qwen"}}"#,
                r#"info admin.changed root qwen3 {"new":null,"object":"model","old":{"description":"About qwen3.","display_name":"qwen3 (shown)","endpoints":[{"endpoint":"a","upstream_name":"Qwen/Qwen3"},{"endpoint":"c","upstream_name":"qwen3"}],"public_name":"qwen3","published":true}}"#,
            ]
        );
    }

    #[tokio::test]
    async fn refused_changes_change_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let local = add_provider(&db, "local").await;
        let other = add_provider(&db, "other").await;
        let own = add_endpoint(&db, local, "own").await;
        let foreign = add_endpoint(&db, other, "foreign").await;
        let qwen = add_model(&db, local, "qwen", &[own]).await;
        add_model(&db, local, "taken", &[]).await;
        let entries = audit(&db).await.len();
        for (case, name, endpoints, code) in [
            (
                "foreign endpoint",
                "x",
                &[own, foreign][..],
                "invalid_request",
            ),
            ("unknown endpoint", "x", &[99], "invalid_request"),
            ("endpoint twice", "x", &[own, own], "invalid_request"),
            ("name taken", "taken", &[own], "name_taken"),
            ("no name", " ", &[], "invalid_request"),
            ("long name", &"x".repeat(201), &[], "invalid_request"),
        ] {
            let [new, change] = [model(name, endpoints), model(name, endpoints)];
            let created = write(&db, move |t| create(t, NOW, ADMIN, local, &new)).await;
            let error = created.expect_err(case);
            assert_eq!(error.status_and_code().1, code, "create: {case}");
            let updated = write(&db, move |t| update(t, NOW, ADMIN, qwen, &change)).await;
            let error = updated.expect_err(case);
            assert_eq!(error.status_and_code().1, code, "update: {case}");
        }
        let orphan = write(&db, |t| create(t, NOW, ADMIN, 99, &model("x", &[]))).await;
        assert!(matches!(orphan, Err(ApiError::NotFound)));
        let models = db.read(list).await.expect("a valid query");
        let models: Vec<_> = models
            .iter()
            .map(|model| (model.public_name.as_str(), model.endpoints.len()))
            .collect();
        assert_eq!(models, [("qwen", 1), ("taken", 0)]);
        assert_eq!(audit(&db).await.len(), entries);
    }
}
