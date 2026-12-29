//! Invites: a one-time code that registers a key for a user.

use gk_proto::{invite::Invite, invite::code_hash};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{OptionalExtension as _, Transaction, params};
use russh::keys::{PublicKey, ssh_key::Fingerprint};
use serde_json::{Map, Value};

use super::{keys, settings, severity, users};
use crate::{
    audit::{self, Actor, Event, Kind},
    config::Config,
    error::ApiError,
};

const VALID_FOR: SignedDuration = SignedDuration::from_hours(72);

pub struct NewInvite<'a> {
    pub user_id: i64,
    pub is_admin: bool,
    pub config: &'a Config,
    pub host_fingerprint: Fingerprint,
}

/// Holds the code, so it has no `Debug`.
pub struct Created {
    pub invite: Invite,
    pub expires_at: Timestamp,
}

/// Creates an invite. Only the hash of its code is stored, so the answer is the only copy.
pub fn create(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    new: &NewInvite<'_>,
) -> Result<Created, ApiError> {
    let user = users::get(transaction, new.user_id)?;
    let address = settings::public_address(transaction, new.config)?;
    let code: [u8; 32] = rand::random();
    let expires_at = now + VALID_FOR;
    transaction
        .prepare_cached(
            "INSERT INTO invite (user_id, code_hash, is_admin, expires_at) VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![
            user.id,
            code_hash(&code),
            new.is_admin,
            expires_at.as_millisecond()
        ])?;
    append(
        transaction,
        now,
        actor,
        Kind::InviteCreated,
        (&user.username, new.is_admin),
    )?;
    Ok(Created {
        invite: Invite {
            host: address.host,
            port: address.port,
            fingerprint: new.host_fingerprint,
            username: user.username,
            code,
            is_admin: new.is_admin,
        },
        expires_at,
    })
}

/// Someone presenting a code, with the key to register.
pub struct Redemption<'a> {
    pub code: &'a [u8; 32],
    pub key_name: &'a str,
    pub public_key: &'a PublicKey,
}

pub enum Redeemed {
    Joined {
        username: String,
        is_admin: bool,
    },
    /// Nothing was changed. The caller audits it: refusals are subject to flood control.
    Refused {
        reason: &'static str,
        /// Username and admin flag, when the code names an invite.
        invite: Option<(String, bool)>,
    },
}

/// Uses up the invite with this code and registers the key for its user.
pub fn redeem(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    redemption: &Redemption<'_>,
) -> Result<Redeemed, ApiError> {
    let invite = transaction
        .prepare_cached(
            "SELECT invite.id, user_id, username, is_admin, expires_at, used_at IS NOT NULL, \
             enabled FROM invite JOIN user ON user.id = user_id WHERE code_hash = ?1",
        )?
        .query_row([code_hash(redemption.code)], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, bool>(5)?,
                row.get::<_, bool>(6)?,
            ))
        })
        .optional()?;
    let Some((id, user_id, username, is_admin, expires_at, is_used, enabled)) = invite else {
        return Ok(Redeemed::Refused {
            reason: "unknown",
            invite: None,
        });
    };
    let now_ms = now.as_millisecond();
    let refusal = if is_used {
        Some("used")
    } else if expires_at <= now_ms {
        Some("expired")
    } else if !enabled {
        Some("user_disabled")
    } else {
        None
    };
    if let Some(reason) = refusal {
        return Ok(Redeemed::Refused {
            reason,
            invite: Some((username, is_admin)),
        });
    }
    transaction
        .prepare_cached("UPDATE invite SET used_at = ?2 WHERE id = ?1")?
        .execute(params![id, now_ms])?;
    let key = keys::NewKey {
        name: redemption.key_name,
        public_key: redemption.public_key,
        is_admin,
    };
    keys::insert(transaction, now, user_id, &key)?;
    append(
        transaction,
        now,
        actor,
        Kind::InviteUsed,
        (&username, is_admin),
    )?;
    Ok(Redeemed::Joined { username, is_admin })
}

fn append(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    kind: Kind,
    (username, is_admin): (&str, bool),
) -> rusqlite::Result<()> {
    let event = Event {
        kind,
        severity: severity(is_admin),
        actor,
        target: Some(username.into()),
        detail: Map::from_iter([("is_admin".to_owned(), Value::Bool(is_admin))]),
    };
    audit::append(transaction, now, &event).map(drop)
}

#[cfg(test)]
mod tests {
    use super::{
        super::testing::{NOW, add_user, audit, invite, key, open, set_enabled, write},
        *,
    };
    use crate::db::Db;

    /// `joined` or the reason why not.
    async fn join(db: &Db, code: [u8; 32], now: Timestamp) -> &'static str {
        let public_key = key();
        let redeemed = write(db, move |t| {
            let redemption = Redemption {
                code: &code,
                key_name: "laptop",
                public_key: &public_key,
            };
            redeem(t, now, Actor::default(), &redemption)
        });
        match redeemed.await.expect("no error") {
            Redeemed::Joined { username, .. } => {
                assert_eq!(username, "bob");
                "joined"
            }
            Redeemed::Refused { reason, .. } => reason,
        }
    }

    #[tokio::test]
    async fn an_invite_works_once_and_for_72_hours() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let first = invite(&db, NOW, true).await.expect("creates").invite.code;
        let second = invite(&db, NOW, false).await.expect("creates");
        let third = invite(&db, NOW, false).await.expect("creates").invite.code;
        let in_time = NOW + SignedDuration::from_hours(72) - SignedDuration::from_millis(1);
        assert_eq!(join(&db, [0; 32], NOW).await, "unknown");
        let both = tokio::join!(join(&db, first, in_time), join(&db, first, in_time));
        assert_eq!(both, ("joined", "used"));
        assert_eq!(
            join(&db, second.invite.code, second.expires_at).await,
            "expired"
        );
        assert_eq!(join(&db, third, in_time).await, "joined");
        assert_eq!(
            audit(&db).await[1..],
            [
                r#"warning invite.created root bob {"is_admin":true}"#,
                r#"info invite.created root bob {"is_admin":false}"#,
                r#"info invite.created root bob {"is_admin":false}"#,
                r#"warning invite.used - bob {"is_admin":true}"#,
                r#"info invite.used - bob {"is_admin":false}"#,
            ]
        );
        let keys = write(&db, |t| {
            Ok(keys::list(t, users::by_username(t, "bob")?.id)?)
        })
        .await;
        let is_admin: Vec<_> = keys.expect("bob").iter().map(|key| key.is_admin).collect();
        assert_eq!(is_admin, [true, false]);
    }

    #[tokio::test]
    async fn an_invite_of_a_disabled_user_waits_until_the_user_is_enabled() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let bob = add_user(&db, "bob").await;
        let code = invite(&db, NOW, false).await.expect("creates").invite.code;
        for (enabled, expected) in [(false, "user_disabled"), (true, "joined")] {
            set_enabled(&db, bob, enabled).await.expect("bob exists");
            assert_eq!(join(&db, code, NOW).await, expected);
        }
    }

    #[tokio::test]
    async fn a_key_that_cannot_be_registered_does_not_use_up_the_invite() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let code = invite(&db, NOW, false).await.expect("creates").invite.code;
        let public_key = key();
        let result = write(&db, move |t| {
            let redemption = Redemption {
                code: &code,
                key_name: "\n",
                public_key: &public_key,
            };
            redeem(t, NOW, Actor::default(), &redemption)
        });
        assert!(matches!(result.await, Err(ApiError::InvalidRequest(_))));
        assert_eq!(join(&db, code, NOW).await, "joined");
    }

    #[tokio::test]
    async fn an_invite_names_the_effective_public_address() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let created = invite(&db, NOW, false).await.expect("creates");
        assert_eq!(created.invite.host, "config.example");

        let set = |value: &'static str| {
            let set = "INSERT OR REPLACE INTO setting VALUES ('public_address', ?1)";
            db.write(move |transaction| transaction.execute(set, [value]))
        };
        set(r#""[2001:db8::1]:22""#).await.expect("a valid query");
        let created = invite(&db, NOW, false).await.expect("creates");
        assert_eq!(
            (created.invite.host.as_str(), created.invite.port),
            ("2001:db8::1", 22)
        );

        let entries = audit(&db).await.len();
        set(r#""no port""#).await.expect("a valid query");
        let Err(ApiError::Internal(error)) = invite(&db, NOW, false).await else {
            panic!("a broken setting must not fall back")
        };
        assert!(format!("{error:#}").contains("public_address"), "{error:#}");
        assert_eq!(audit(&db).await.len(), entries);
    }
}
