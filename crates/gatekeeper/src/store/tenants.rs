//! The tenants of the service, in the service's database.

use gk_proto::username;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde_json::json;

use super::{Change, name, name_is_free};
use crate::{audit::Actor, error::ApiError, realm::Standing};

pub struct NewTenant<'a> {
    pub slug: &'a str,
    pub name: &'a str,
    /// Whether the endpoints of its own providers are reached at public addresses only.
    pub public_only: bool,
}

/// [`username::is_valid_slug`] in words, for people.
pub const SLUG_RULE: &str = "A short name has 1 to 32 characters: a-z, 0-9, dot, hyphen and \
                             underscore, with a letter or digit first. The names join and service \
                             are reserved.";

const COLUMNS: &str = "id, slug, name, suspended, ends_at, max_users, max_connections, \
                       max_providers, public_only";

/// The name of a tenant without surrounding white space.
pub fn valid_name(name: &str) -> Result<&str, ApiError> {
    name::valid(name)
}

fn from_row(row: &Row<'_>) -> rusqlite::Result<(i64, Standing)> {
    let ends_at: Option<i64> = row.get(4)?;
    let ends_at = ends_at.map(|ms| {
        let time = Timestamp::from_millisecond(ms);
        time.map_err(|_| rusqlite::Error::IntegralValueOutOfRange(4, ms))
    });
    let standing = Standing {
        slug: row.get(1)?,
        name: row.get(2)?,
        suspended: row.get(3)?,
        ends_at: ends_at.transpose()?,
        max_users: row.get(5)?,
        max_connections: row.get(6)?,
        max_providers: row.get(7)?,
        public_only: row.get(8)?,
    };
    Ok((row.get(0)?, standing))
}

/// Every tenant that is not deleted, by its id.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<(i64, Standing)>> {
    conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM tenant WHERE deleted_at IS NULL ORDER BY id"
    ))?
    .query_map([], from_row)?
    .collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<Standing, ApiError> {
    conn.prepare_cached(&format!(
        "SELECT {COLUMNS} FROM tenant WHERE id = ?1 AND deleted_at IS NULL"
    ))?
    .query_row([id], from_row)
    .optional()?
    .map(|(_, standing)| standing)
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
    new: &NewTenant<'_>,
) -> Result<i64, ApiError> {
    let &NewTenant {
        slug,
        name,
        public_only,
    } = new;
    if !username::is_valid_slug(slug) {
        return Err(ApiError::InvalidRequest(SLUG_RULE));
    }
    let name = valid_name(name)?;
    name_is_free(
        transaction
            .prepare_cached(
                "INSERT INTO tenant (slug, name, company, contact, email, note, created_at, \
                 suspended, public_only) VALUES (?1, ?2, '', '', '', '', ?3, 0, ?4) \
                 ON CONFLICT DO NOTHING",
            )?
            .execute(params![slug, name, now.as_millisecond(), public_only])?,
    )?;
    let id = transaction.last_insert_rowid();
    let new = json!({ "name": name, "public_only": public_only });
    Change::created("tenant", slug, new).append(transaction, now, actor)?;
    Ok(id)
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
            let new = NewTenant {
                slug,
                name,
                public_only: true,
            };
            let created = write(&db, move |t| create(t, NOW, ADMIN, &new)).await;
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
                r#"info admin.changed root acme {"new":{"name":"Acme GmbH","public_only":true},"object":"tenant","old":null}"#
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
        let listed: Vec<_> = listed.iter().map(|(id, s)| (*id, &*s.name)).collect();
        assert_eq!(listed, [(again, "New")]);
    }
}
