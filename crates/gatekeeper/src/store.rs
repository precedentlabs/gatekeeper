//! SQL, one module per entity: functions over `&Connection` or `&Transaction`.
//!
//! A function that changes something takes the acting [`Actor`] and appends its audit entry itself.
//! After an error the caller must roll the transaction back, as `Db::write` does.

pub mod invites;
pub mod keys;
pub mod settings;
pub mod users;

use jiff::Timestamp;
use rusqlite::Transaction;
use serde_json::{Map, Value};

use crate::{
    audit::{self, Actor, Event, Kind, Severity},
    error::ApiError,
};

/// A change for the audit log.
struct Change<'a> {
    severity: Severity,
    object: &'static str,
    /// Name of the changed object.
    target: &'a str,
    /// The fields before; `null` when it was created.
    old: Value,
    /// The fields after; `null` when it was deleted.
    new: Value,
}

impl Change<'_> {
    /// Appends the entry with only the fields that differ; none when all are equal.
    fn append(
        mut self,
        transaction: &Transaction<'_>,
        now: Timestamp,
        actor: Actor<'_>,
    ) -> rusqlite::Result<()> {
        if let (Value::Object(old), Value::Object(new)) = (&mut self.old, &mut self.new) {
            // An equal field leaves both sides.
            new.retain(|field, value| old.get(field) != Some(value) || old.remove(field).is_none());
            if old.is_empty() && new.is_empty() {
                return Ok(());
            }
        }
        let event = Event {
            kind: Kind::AdminChanged,
            severity: self.severity,
            actor,
            target: Some(self.target.into()),
            detail: Map::from_iter([
                ("object".to_owned(), self.object.into()),
                ("old".to_owned(), self.old),
                ("new".to_owned(), self.new),
            ]),
        };
        audit::append(transaction, now, &event).map(drop)
    }
}

/// Runs `change` and refuses it when it takes the last admin key that can log in.
fn keep_an_admin(
    transaction: &Transaction<'_>,
    change: impl FnOnce() -> rusqlite::Result<usize>,
) -> Result<(), ApiError> {
    let has_admin = || {
        transaction
            .prepare_cached(
                "SELECT EXISTS (SELECT 1 FROM user_key JOIN user ON user.id = user_id \
                 WHERE is_admin AND enabled)",
            )?
            .query_row([], |row| row.get::<_, bool>(0))
    };
    let had_admin = has_admin()?;
    change()?;
    if had_admin && !has_admin()? {
        return Err(ApiError::LastAdminKey);
    }
    Ok(())
}

/// What tests that need stored users, keys and invites share.
#[cfg(test)]
pub mod testing {
    use gk_proto::crypto;
    use rusqlite::Connection;
    use russh::keys::PublicKey;

    use super::{
        Actor, ApiError, Timestamp, Transaction,
        invites::{self, Created, NewInvite},
        keys::{self, NewKey},
        users::{self, UserUpdate},
    };
    use crate::{config::Config, db::Db};

    pub const NOW: Timestamp = Timestamp::constant(1_800_000_000, 0);

    pub const ADMIN: Actor<'_> = Actor {
        user_id: Some(77),
        username: Some("root"),
        key_fingerprint: Some("SHA512:x"),
        conn_id: Some(7),
        ip: None,
    };

    pub fn open(dir: &tempfile::TempDir) -> Db {
        Db::open(&dir.path().join("db")).expect("opens")
    }

    /// A new public key.
    pub fn key() -> PublicKey {
        let key = crypto::generate_key().expect("the key type is compiled in");
        key.public_key().clone()
    }

    pub async fn add_user(db: &Db, username: &'static str) -> i64 {
        write(db, move |t| users::create(t, NOW, ADMIN, username, ""))
            .await
            .expect("a new user")
    }

    pub async fn add_key(
        db: &Db,
        user_id: i64,
        name: &str,
        (public_key, is_admin): (PublicKey, bool),
    ) -> Result<i64, ApiError> {
        let name = name.to_owned();
        write(db, move |t| {
            let key = NewKey {
                name: &name,
                public_key: &public_key,
                is_admin,
            };
            keys::add(t, NOW, ADMIN, user_id, &key)
        })
        .await
    }

    pub async fn set_enabled(db: &Db, user_id: i64, enabled: bool) -> Result<(), ApiError> {
        let update = UserUpdate {
            display_name: String::new(),
            enabled,
        };
        write(db, move |t| users::update(t, NOW, ADMIN, user_id, &update)).await
    }

    /// An invite for bob, who is created when there is none.
    pub async fn invite(db: &Db, now: Timestamp, is_admin: bool) -> Result<Created, ApiError> {
        write(db, move |t| {
            let user_id = match users::by_username(t, "bob") {
                Ok(user) => user.id,
                Err(_) => users::create(t, now, ADMIN, "bob", "")?,
            };
            let config = Config::new("config.example:2222".parse().expect("valid"));
            let new = NewInvite {
                user_id,
                is_admin,
                config: &config,
                host_fingerprint: crypto::fingerprint(&key()),
            };
            invites::create(t, now, ADMIN, &new)
        })
        .await
    }

    pub async fn write<T: Send + 'static>(
        db: &Db,
        f: impl FnOnce(&Transaction<'_>) -> Result<T, ApiError> + Send + 'static,
    ) -> Result<T, ApiError> {
        db.write(f).await
    }

    fn entries(conn: &Connection) -> rusqlite::Result<Vec<String>> {
        conn.prepare(
            "SELECT concat_ws(' ', severity, kind, coalesce(username, '-'), target, detail) \
             FROM audit_event ORDER BY id",
        )?
        .query_map([], |row| row.get(0))?
        .collect()
    }

    /// `<severity> <kind> <actor> <target> <detail>` of every audit entry, also of those still
    /// queued for the writer.
    pub async fn audit(db: &Db) -> Vec<String> {
        write(db, |t| Ok(entries(t)?)).await.expect("a valid query")
    }
}
