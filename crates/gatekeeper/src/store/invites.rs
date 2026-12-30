//! Codes that register a key: an invite is for one person, once; a seat code ([`seats`]) is for
//! several, who become users with it.

use gk_proto::{
    invite::{Invite, InviteFor, code_hash},
    join::Person,
};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use russh::keys::{PublicKey, ssh_key::Fingerprint};
use serde_json::{Map, Value};

use super::{keys, seats, severity, users};
use crate::{
    audit::{self, Actor, Event, Kind},
    config::PublicAddress,
    end_date,
    error::ApiError,
};

const VALID_FOR: SignedDuration = SignedDuration::from_hours(72);

/// What every invite to a realm of this server says.
pub struct Origin {
    /// The slug of the tenant, or `login::SERVICE`.
    pub tenant: String,
    /// Where clients reach the server.
    pub address: PublicAddress,
    pub host_fingerprint: Fingerprint,
}

impl Origin {
    pub fn invite(self, code: [u8; 32], kind: InviteFor) -> Invite {
        Invite {
            host: self.address.host,
            port: self.address.port,
            fingerprint: self.host_fingerprint,
            tenant: self.tenant,
            code,
            kind,
        }
    }
}

pub struct NewInvite {
    pub user_id: i64,
    pub is_admin: bool,
    pub origin: Origin,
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
    new: NewInvite,
) -> Result<Created, ApiError> {
    let user = users::get(transaction, new.user_id)?;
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
        (Some(&user.username), detail(new.is_admin)),
    )?;
    let kind = InviteFor::Person {
        username: user.username,
        is_admin: new.is_admin,
    };
    Ok(Created {
        invite: new.origin.invite(code, kind),
        expires_at,
    })
}

/// A code that is not accepted. Nothing was changed. The caller audits it: refusals are subject to
/// flood control.
pub struct Refused {
    pub reason: &'static str,
    /// Whom the invite is for, or who asked for a seat.
    pub target: Option<String>,
    /// What else the audit log says about the invite.
    pub detail: Map<String, Value>,
    /// The answer.
    pub error: ApiError,
}

pub enum Failed {
    Refused(Box<Refused>),
    Error(ApiError),
}

impl Refused {
    /// A code that leads nowhere, whatever the reason: the answer does not tell it.
    pub fn invalid(reason: &'static str) -> Self {
        Self {
            reason,
            target: None,
            detail: Map::new(),
            error: ApiError::InvalidInvite,
        }
    }
}

impl From<Refused> for Failed {
    fn from(refused: Refused) -> Self {
        Self::Refused(Box::new(refused))
    }
}

impl From<ApiError> for Failed {
    fn from(error: ApiError) -> Self {
        Self::Error(error)
    }
}

impl From<rusqlite::Error> for Failed {
    fn from(error: rusqlite::Error) -> Self {
        Self::Error(error.into())
    }
}

/// What a code that works leads to.
pub enum Usable {
    Person {
        id: i64,
        user_id: i64,
        username: String,
        is_admin: bool,
    },
    Seat(seats::Open),
}

/// The invite with this [`code_hash`], if it can be used now.
pub fn find(conn: &Connection, now: Timestamp, hash: &[u8; 48]) -> Result<Usable, Failed> {
    if let Some(seat) = seats::find(conn, now, hash)? {
        return Ok(Usable::Seat(seat));
    }
    let invite = conn
        .prepare_cached(
            "SELECT invite.id, user_id, username, is_admin, expires_at, used_at IS NOT NULL, \
             enabled, ends_at FROM invite JOIN user ON user.id = user_id WHERE code_hash = ?1",
        )?
        .query_row([hash], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, i64>(4)?,
                row.get::<_, bool>(5)?,
                row.get::<_, bool>(6)?,
                row.get::<_, Option<i64>>(7)?,
            ))
        })
        .optional()?;
    let Some((id, user_id, username, is_admin, expires_at, is_used, enabled, ends_at)) = invite
    else {
        return Err(Refused::invalid("unknown").into());
    };
    let reason = if is_used {
        "used"
    } else if end_date::is_over(Some(expires_at), now) {
        "expired"
    } else if users::barred(enabled, ends_at, now).is_some() {
        "user_disabled"
    } else {
        return Ok(Usable::Person {
            id,
            user_id,
            username,
            is_admin,
        });
    };
    let refused = Refused {
        target: Some(username),
        detail: detail(is_admin),
        ..Refused::invalid(reason)
    };
    Err(refused.into())
}

/// Someone with a code that works, and the key to register.
pub struct Redemption<'a> {
    pub key_name: &'a str,
    pub public_key: &'a PublicKey,
    /// Who takes the seat.
    pub person: Option<&'a Person>,
    /// The tenant's quota.
    pub max_users: Option<u32>,
}

pub struct Joined {
    pub username: String,
    pub is_admin: bool,
}

impl Usable {
    /// Uses up the invite or a seat and registers the key for its user.
    pub fn redeem(
        self,
        transaction: &Transaction<'_>,
        now: Timestamp,
        actor: Actor<'_>,
        redemption: &Redemption<'_>,
    ) -> Result<Joined, Failed> {
        let (user_id, joined, detail) = match (self, redemption.person) {
            (
                Self::Person {
                    id,
                    user_id,
                    username,
                    is_admin,
                },
                None,
            ) => {
                transaction
                    .prepare_cached("UPDATE invite SET used_at = ?2 WHERE id = ?1")?
                    .execute(params![id, now.as_millisecond()])?;
                let joined = Joined { username, is_admin };
                (user_id, joined, detail(is_admin))
            }
            (Self::Seat(seat), Some(person)) => {
                let who = (person, redemption.max_users);
                let user_id = seat.take(transaction, now, actor, who)?;
                let joined = Joined {
                    username: person.username.clone(),
                    is_admin: false,
                };
                (user_id, joined, seat.detail())
            }
            _ => {
                return Err(ApiError::InvalidRequest(
                    "A seat code needs first name, last name and username, and an invite for one \
                     person takes none.",
                )
                .into());
            }
        };
        let key = keys::NewKey {
            name: redemption.key_name,
            public_key: redemption.public_key,
            is_admin: joined.is_admin,
        };
        keys::insert(transaction, now, user_id, &key)?;
        append(
            transaction,
            now,
            actor,
            Kind::InviteUsed,
            (Some(&joined.username), detail),
        )?;
        Ok(joined)
    }
}

/// What every audit entry about an invite says.
pub(super) fn detail(is_admin: bool) -> Map<String, Value> {
    Map::from_iter([("is_admin".to_owned(), Value::Bool(is_admin))])
}

pub(super) fn append(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    kind: Kind,
    (username, detail): (Option<&str>, Map<String, Value>),
) -> rusqlite::Result<()> {
    let event = Event {
        kind,
        severity: severity(detail["is_admin"] == true),
        actor,
        target: username.map(Into::into),
        detail,
    };
    audit::append(transaction, now, &event).map(drop)
}

#[cfg(test)]
mod tests {
    use super::{
        super::testing::{NOW, add_user, audit, invite, key, open, set_access, write},
        *,
    };
    use crate::db::Db;

    async fn try_join(
        db: &Db,
        code: [u8; 32],
        now: Timestamp,
        key_name: &'static str,
    ) -> Result<Joined, Failed> {
        let public_key = key();
        let redeemed = db.write(move |t| {
            let redemption = Redemption {
                key_name,
                public_key: &public_key,
                person: None,
                max_users: None,
            };
            find(t, now, &code_hash(&code))?.redeem(t, now, Actor::default(), &redemption)
        });
        redeemed.await
    }

    /// `joined` or the reason why not.
    async fn join(db: &Db, code: [u8; 32], now: Timestamp) -> &'static str {
        match try_join(db, code, now, "laptop").await {
            Ok(joined) => {
                assert_eq!(joined.username, "bob");
                "joined"
            }
            Err(Failed::Refused(refused)) => refused.reason,
            Err(Failed::Error(error)) => panic!("{error}"),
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
        let now = NOW.as_millisecond();
        for (access, expected) in [
            ((false, None), "user_disabled"),
            ((true, Some(now)), "user_disabled"),
            ((true, Some(now + 1)), "joined"),
        ] {
            set_access(&db, bob, access).await.expect("bob exists");
            assert_eq!(join(&db, code, NOW).await, expected, "{access:?}");
        }
    }

    #[tokio::test]
    async fn a_key_that_cannot_be_registered_does_not_use_up_the_invite() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let code = invite(&db, NOW, false).await.expect("creates").invite.code;
        let result = try_join(&db, code, NOW, "\n").await;
        assert!(matches!(
            result,
            Err(Failed::Error(ApiError::InvalidRequest(_)))
        ));
        assert_eq!(join(&db, code, NOW).await, "joined");
    }
}
