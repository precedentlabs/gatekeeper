//! The tenants of the service, in the service's database.

use gk_policy::Limit;
use gk_proto::username;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use super::{Change, name, name_is_free};
use crate::{audit::Actor, error::ApiError, realm::Standing};

#[derive(Serialize)]
pub struct Tenant {
    pub id: i64,
    pub slug: String,
    /// Unix milliseconds.
    pub created_at: i64,
    pub suspended: bool,
    #[serde(flatten)]
    pub terms: TenantUpdate,
}

/// Everything about a tenant that a form changes. [`suspend`] is an action of its own.
#[derive(Serialize, Deserialize)]
pub struct TenantUpdate {
    pub name: String,
    pub company: String,
    pub contact: String,
    pub email: String,
    pub note: String,
    /// Unix milliseconds.
    #[serde(deserialize_with = "Option::deserialize")] // a plain `Option` may be missing
    pub ends_at: Option<i64>,
    pub max_users: Limit<u32>,
    pub max_connections: Limit<u32>,
    /// 0 leaves the tenant with the providers of the service.
    pub max_providers: Limit<u32>,
    /// Whether the endpoints of its own providers are reached at public addresses only.
    pub public_only: bool,
}

impl TenantUpdate {
    /// Without contact data, an end date or quotas.
    pub fn new(name: &str, public_only: bool) -> Self {
        Self {
            name: name.to_owned(),
            company: String::new(),
            contact: String::new(),
            email: String::new(),
            note: String::new(),
            ends_at: None,
            max_users: Limit::Unlimited,
            max_connections: Limit::Unlimited,
            max_providers: Limit::Unlimited,
            public_only,
        }
    }
}

/// Emptied when the tenant is deleted, so the audit log names them without their values.
const CONTACT_FIELDS: [&str; 4] = ["company", "contact", "email", "note"];

/// [`username::is_valid_slug`] in words, for people.
pub const SLUG_RULE: &str = "A short name has 1 to 32 characters: a-z, 0-9, dot, hyphen and \
                             underscore, with a letter or digit first. The names join and service \
                             are reserved.";

const COLUMNS: &str = "id, slug, created_at, suspended, name, company, contact, email, note, \
                       ends_at, max_users, max_connections, max_providers, public_only";

/// The name of a tenant without surrounding white space.
pub fn valid_name(name: &str) -> Result<&str, ApiError> {
    name::valid(name)
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<Tenant> {
    let limit = |column| -> rusqlite::Result<_> {
        let max: Option<u32> = row.get(column)?;
        Ok(max.map_or(Limit::Unlimited, Limit::Max))
    };
    Ok(Tenant {
        id: row.get(0)?,
        slug: row.get(1)?,
        created_at: row.get(2)?,
        suspended: row.get(3)?,
        terms: TenantUpdate {
            name: row.get(4)?,
            company: row.get(5)?,
            contact: row.get(6)?,
            email: row.get(7)?,
            note: row.get(8)?,
            ends_at: row.get(9)?,
            max_users: limit(10)?,
            max_connections: limit(11)?,
            max_providers: limit(12)?,
            public_only: row.get(13)?,
        },
    })
}

/// `None` is unlimited.
const fn max(limit: Limit<u32>) -> Option<u32> {
    match limit {
        Limit::Unlimited => None,
        Limit::Max(max) => Some(max),
    }
}

impl From<&Tenant> for Standing {
    fn from(tenant: &Tenant) -> Self {
        let terms = &tenant.terms;
        Self {
            slug: tenant.slug.as_str().into(),
            name: terms.name.as_str().into(),
            suspended: tenant.suspended,
            ends_at: terms.ends_at,
            max_users: max(terms.max_users),
            max_connections: max(terms.max_connections),
            max_providers: max(terms.max_providers),
            public_only: terms.public_only,
        }
    }
}

/// Every tenant that is not deleted, by its id.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<Tenant>> {
    list_where(conn, "deleted_at IS NULL")
}

/// The deleted tenants.
pub fn deleted(conn: &Connection) -> rusqlite::Result<Vec<Tenant>> {
    list_where(conn, "deleted_at IS NOT NULL")
}

fn list_where(conn: &Connection, condition: &'static str) -> rusqlite::Result<Vec<Tenant>> {
    conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM tenant WHERE {condition} ORDER BY id"
    ))?
    .query_map([], from_row)?
    .collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<Tenant, ApiError> {
    conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM tenant WHERE id = ?1 AND deleted_at IS NULL"
    ))?
    .query_row([id], from_row)
    .optional()?
    .ok_or(ApiError::NotFound)
}

/// The id of the tenant that has the slug now.
pub fn by_slug(conn: &Connection, slug: &str) -> Result<i64, ApiError> {
    conn.prepare_cached("SELECT id FROM tenant WHERE slug = ?1 AND deleted_at IS NULL")?
        .query_row([slug], |row| row.get(0))
        .optional()?
        .ok_or(ApiError::NotFound)
}

/// The row alone and its audit entry; `files::create_tenant` makes the database too. Returns the
/// id.
pub fn create(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    slug: &str,
    terms: &TenantUpdate,
) -> Result<i64, ApiError> {
    if !username::is_valid_slug(slug) {
        return Err(ApiError::InvalidRequest(SLUG_RULE));
    }
    // The rest comes with the terms.
    let insert = "INSERT INTO tenant (slug, name, company, contact, email, note, created_at, \
                  suspended, public_only) VALUES (?1, '', '', '', '', '', ?2, 0, 1) \
                  ON CONFLICT DO NOTHING";
    let mut insert = transaction.prepare_cached(insert)?;
    name_is_free(insert.execute(params![slug, now.as_millisecond()])?)?;
    let id = transaction.last_insert_rowid();
    let (old, new) = set_terms(transaction, id, Value::Null, terms)?;
    Change::edited("tenant", slug, old, new).append(transaction, now, actor)?;
    Ok(id)
}

/// Commit, then call [`Tenants::apply`](crate::tenants::Tenants::apply).
pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    terms: &TenantUpdate,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    let (old_fields, new) = set_terms(transaction, id, json!(old.terms), terms)?;
    Change::edited("tenant", &old.slug, old_fields, new).append(transaction, now, actor)
}

/// Returns the `old` and the new terms for the log: of the contact fields only which ones changed.
fn set_terms(
    transaction: &Transaction<'_>,
    id: i64,
    mut old: Value,
    terms: &TenantUpdate,
) -> Result<(Value, Value), ApiError> {
    if let Some(ms) = terms.ends_at
        && Timestamp::from_millisecond(ms).is_err()
    {
        return Err(ApiError::InvalidRequest(
            "The end date is not a valid time.",
        ));
    }
    transaction
        .prepare_cached(
            "UPDATE tenant SET name = ?2, company = ?3, contact = ?4, email = ?5, note = ?6, \
             ends_at = ?7, max_users = ?8, max_connections = ?9, max_providers = ?10, \
             public_only = ?11 WHERE id = ?1",
        )?
        .execute(params![
            id,
            valid_name(&terms.name)?,
            name::contact(&terms.company)?,
            name::contact(&terms.contact)?,
            name::contact(&terms.email)?,
            name::note(&terms.note)?,
            terms.ends_at,
            max(terms.max_users),
            max(terms.max_connections),
            max(terms.max_providers),
            terms.public_only,
        ])?;
    let mut new = json!(get(transaction, id)?.terms);
    if let Some(new) = new.as_object_mut() {
        for field in CONTACT_FIELDS {
            let before = old.as_object_mut().and_then(|old| old.remove(field));
            // A new tenant had none.
            if new.remove(field) != before.or_else(|| Some("".into())) {
                new.insert(field.to_owned(), "changed".into());
            }
        }
    }
    Ok((old, new))
}

/// Commit, then call [`Tenants::apply`](crate::tenants::Tenants::apply).
pub fn suspend(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
    suspended: bool,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    transaction
        .prepare_cached("UPDATE tenant SET suspended = ?2 WHERE id = ?1")?
        .execute(params![id, suspended])?;
    let [old_fields, new] =
        [old.suspended, suspended].map(|suspended| json!({ "suspended": suspended }));
    Change::edited("tenant", &old.slug, old_fields, new).append(transaction, now, actor)
}

/// The row stays without its contact fields, for invoices. The caller knows that another tenant is
/// served. Commit, then call [`Tenants::close`](crate::tenants::Tenants::close).
pub fn delete(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
) -> Result<(), ApiError> {
    let old = get(transaction, id)?;
    if !old.suspended {
        return Err(ApiError::TenantActive);
    }
    transaction
        .prepare_cached(
            "UPDATE tenant SET deleted_at = ?2, company = '', contact = '', email = '', note = '' \
             WHERE id = ?1",
        )?
        .execute(params![id, now.as_millisecond()])?;
    let old_fields = json!({ "name": old.terms.name });
    Change::deleted("tenant", &old.slug, old_fields).append(transaction, now, actor)
}

#[cfg(test)]
mod tests {
    use super::{
        super::testing::{ADMIN, NOW, audit, open_as, write},
        *,
    };
    use crate::db::Schema;

    #[tokio::test]
    async fn a_slug_is_valid_and_taken_until_its_tenant_is_deleted() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open_as(&dir, Schema::Service);
        let add = async |slug: &'static str, name: &'static str| {
            let terms = TenantUpdate::new(name, true);
            let created = write(&db, move |t| create(t, NOW, ADMIN, slug, &terms)).await;
            created.map_err(|error| error.status_and_code().1)
        };
        assert_eq!(add("acme", " Acme GmbH ").await, Ok(1));
        assert_eq!(add("acme", "Other").await, Err("name_taken"));
        for (slug, name) in [("service", "x"), ("join", "x"), ("Acme", "x"), ("b", " ")] {
            assert_eq!(add(slug, name).await, Err("invalid_request"), "{slug}");
        }
        assert_eq!(
            audit(&db).await,
            [
                r#"info admin.changed root acme {"new":{"ends_at":null,"max_connections":"unlimited","max_providers":"unlimited","max_users":"unlimited","name":"Acme GmbH","public_only":true},"object":"tenant","old":null}"#
            ]
        );

        write(&db, |t| {
            Ok(t.execute("UPDATE tenant SET deleted_at = 1", [])?)
        })
        .await
        .expect("a valid statement");
        assert!(matches!(
            db.read(|conn| by_slug(conn, "acme")).await,
            Err(ApiError::NotFound)
        ));
        let again = add("acme", "New").await.expect("the slug is free");
        let listed = db.read(list).await.expect("a valid query");
        let listed: Vec<_> = listed.iter().map(|t| (t.id, &*t.terms.name)).collect();
        assert_eq!(listed, [(again, "New")]);
    }
}
