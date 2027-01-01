//! Seat codes: each join with one creates a user, until all seats are taken.

use gk_proto::{invite::code_hash, join::Person};
use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension as _, Row, Transaction, params};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

use super::{
    Change, groups,
    invites::{self, Failed, Refused},
    name, users,
};
use crate::{
    audit::{Actor, Kind},
    end_date,
    error::ApiError,
};

const MAX_SEATS: u32 = 1000;
/// A year, also a leap year.
const MAX_VALID_FOR: SignedDuration = SignedDuration::from_hours(366 * 24);

#[derive(Deserialize)]
pub struct NewSeats {
    pub seats: u32,
    /// Unix milliseconds, as all times here.
    pub expires_at: i64,
    /// When the access of those who join ends; `None` is no end.
    #[serde(deserialize_with = "Option::deserialize")] // a plain `Option` may be missing
    pub access_ends_at: Option<i64>,
    /// The groups that they join.
    pub group_ids: Vec<i64>,
}

#[derive(Serialize)]
pub struct SeatInvite {
    pub id: i64,
    pub seats: u32,
    pub expires_at: i64,
    pub access_ends_at: Option<i64>,
    /// In ascending order.
    pub group_ids: Vec<i64>,
    pub used: usize,
    pub created_at: i64,
    pub created_by: Option<String>,
    pub closed_at: Option<i64>,
    /// In the order of joining.
    pub joined: Vec<Seat>,
}

/// A seat that is taken. It stays so when its user is deleted.
#[derive(Serialize)]
pub struct Seat {
    pub username: String,
    pub joined_at: i64,
    pub deleted: bool,
}

impl SeatInvite {
    const COLUMNS: &str =
        "id, seats, expires_at, access_ends_at, created_at, created_by, closed_at";

    fn from_row(conn: &Connection, row: &Row<'_>) -> rusqlite::Result<Self> {
        let id = row.get(0)?;
        let joined: Vec<_> = conn
            .prepare_cached(
                "SELECT username, joined_at, user_id IS NULL FROM seat WHERE invite_id = ?1 \
                 ORDER BY id",
            )?
            .query_map([id], |row| {
                Ok(Seat {
                    username: row.get(0)?,
                    joined_at: row.get(1)?,
                    deleted: row.get(2)?,
                })
            })?
            .collect::<rusqlite::Result<_>>()?;
        Ok(Self {
            id,
            seats: row.get(1)?,
            expires_at: row.get(2)?,
            access_ends_at: row.get(3)?,
            group_ids: group_ids(conn, id)?,
            used: joined.len(),
            created_at: row.get(4)?,
            created_by: row.get(5)?,
            closed_at: row.get(6)?,
            joined,
        })
    }
}

fn group_ids(conn: &Connection, id: i64) -> rusqlite::Result<Vec<i64>> {
    conn.prepare_cached(
        "SELECT group_id FROM seat_invite_group WHERE invite_id = ?1 ORDER BY group_id",
    )?
    .query_map([id], |row| row.get(0))?
    .collect()
}

/// Every seat code, newest first.
pub fn list(conn: &Connection) -> rusqlite::Result<Vec<SeatInvite>> {
    conn.prepare_cached(&format!(
        "SELECT {} FROM seat_invite ORDER BY id DESC",
        SeatInvite::COLUMNS
    ))?
    .query_map([], |row| SeatInvite::from_row(conn, row))?
    .collect()
}

pub fn get(conn: &Connection, id: i64) -> Result<SeatInvite, ApiError> {
    conn.prepare_cached(&format!(
        "SELECT {} FROM seat_invite WHERE id = ?1",
        SeatInvite::COLUMNS
    ))?
    .query_row([id], |row| SeatInvite::from_row(conn, row))
    .optional()?
    .ok_or(ApiError::NotFound)
}

/// Returns the code. Only its hash is stored, so this is the only copy.
pub fn create(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    new: &NewSeats,
) -> Result<[u8; 32], ApiError> {
    if !(1..=MAX_SEATS).contains(&new.seats) {
        return Err(ApiError::InvalidRequest("A seat code has 1 to 1000 seats."));
    }
    if end_date::is_over(Some(new.expires_at), now)
        || new.expires_at > (now + MAX_VALID_FOR).as_millisecond()
    {
        return Err(ApiError::InvalidRequest(
            "A seat code must expire in the future and within a year.",
        ));
    }
    end_date::parse(new.access_ends_at)?;
    if end_date::is_over(new.access_ends_at, now) {
        return Err(ApiError::InvalidRequest(
            "The access must end in the future.",
        ));
    }
    let code: [u8; 32] = rand::random();
    transaction
        .prepare_cached(
            "INSERT INTO seat_invite (code_hash, seats, expires_at, access_ends_at, created_at, \
             created_by) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
        )?
        .execute(params![
            code_hash(&code),
            new.seats,
            new.expires_at,
            new.access_ends_at,
            now.as_millisecond(),
            actor.username
        ])?;
    let id = transaction.last_insert_rowid();
    // A repeated group is updated, so only an unknown one changes nothing.
    let mut add = transaction.prepare_cached(
        "INSERT INTO seat_invite_group (invite_id, group_id) SELECT ?1, id FROM grp WHERE id = ?2 \
         ON CONFLICT DO UPDATE SET group_id = excluded.group_id",
    )?;
    for &group_id in &new.group_ids {
        if add.execute([id, group_id])? == 0 {
            return Err(ApiError::InvalidRequest(groups::UNKNOWN));
        }
    }
    let groups: Vec<String> = transaction
        .prepare_cached(
            "SELECT name FROM grp JOIN seat_invite_group ON group_id = id WHERE invite_id = ?1 \
             ORDER BY name",
        )?
        .query_map([id], |row| row.get(0))?
        .collect::<rusqlite::Result<_>>()?;
    let mut detail = invites::detail(false);
    detail.extend([
        ("seat_invite".to_owned(), id.into()),
        ("seats".to_owned(), new.seats.into()),
        ("expires_at".to_owned(), new.expires_at.into()),
        ("access_ends_at".to_owned(), new.access_ends_at.into()),
        ("groups".to_owned(), groups.into()),
    ]);
    invites::append(transaction, now, actor, Kind::InviteCreated, (None, detail))?;
    Ok(code)
}

/// Lets nobody else join. A code that is closed already stays as it is.
pub fn close(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    id: i64,
) -> Result<(), ApiError> {
    let was_closed = get(transaction, id)?.closed_at.is_some();
    transaction
        .prepare_cached(
            "UPDATE seat_invite SET closed_at = ?2 WHERE id = ?1 AND closed_at IS NULL",
        )?
        .execute([id, now.as_millisecond()])?;
    Change::edited(
        "seat_invite",
        &id.to_string(),
        json!({ "closed": was_closed }),
        json!({ "closed": true }),
    )
    .append(transaction, now, actor)
}

/// A seat code that works, with a free seat.
pub struct Open {
    id: i64,
    access_ends_at: Option<i64>,
    created_by: Option<String>,
}

/// The seat code with this hash; `None` when it is none.
pub(super) fn find(
    conn: &Connection,
    now: Timestamp,
    hash: &[u8; 48],
) -> Result<Option<Open>, Failed> {
    let found = conn
        .prepare_cached(
            "SELECT id, access_ends_at, created_by, expires_at, closed_at IS NOT NULL, \
             (SELECT count(*) FROM seat WHERE invite_id = seat_invite.id) >= seats \
             FROM seat_invite WHERE code_hash = ?1",
        )?
        .query_row([hash], |row| {
            let open = Open {
                id: row.get(0)?,
                access_ends_at: row.get(1)?,
                created_by: row.get(2)?,
            };
            Ok((open, row.get(3)?, row.get(4)?, row.get(5)?))
        })
        .optional()?;
    let Some((open, expires_at, is_closed, is_full)) = found else {
        return Ok(None);
    };
    let reason = if is_closed {
        "closed"
    } else if end_date::is_over(Some(expires_at), now)
        || end_date::is_over(open.access_ends_at, now)
    {
        "expired"
    } else if is_full {
        "full"
    } else {
        return Ok(Some(open));
    };
    let refused = Refused {
        detail: open.detail(),
        ..Refused::invalid(reason)
    };
    Err(refused.into())
}

impl Open {
    /// Names the code in the audit log without telling it.
    pub(super) fn detail(&self) -> Map<String, Value> {
        let mut detail = invites::detail(false);
        detail.extend([
            ("seat_invite".to_owned(), self.id.into()),
            ("created_by".to_owned(), self.created_by.as_deref().into()),
        ]);
        detail
    }

    /// Creates the user who takes a seat and returns the id. `max_users` is the tenant's quota.
    pub(super) fn take(
        &self,
        transaction: &Transaction<'_>,
        now: Timestamp,
        actor: Actor<'_>,
        (person, max_users): (&Person, Option<u32>),
    ) -> Result<i64, Failed> {
        let Person {
            first_name,
            last_name,
            username,
        } = person;
        let display_name = format!("{} {}", name::valid(first_name)?, name::valid(last_name)?);
        let new = (&**username, &*display_name, self.access_ends_at);
        let user_id = users::create(transaction, now, actor, new, max_users).map_err(|error| {
            let reason = match error {
                ApiError::NameTaken => "name_taken",
                ApiError::QuotaReached(_) => "quota",
                error => return error.into(),
            };
            let refused = Refused {
                reason,
                target: Some(username.clone()),
                detail: self.detail(),
                error,
            };
            Failed::from(refused)
        })?;
        let groups = group_ids(transaction, self.id)?;
        groups::add_to_groups(transaction, now, actor, (user_id, &**username), &groups)?;
        transaction
            .prepare_cached(
                "INSERT INTO seat (invite_id, user_id, username, joined_at) \
                 VALUES (?1, ?2, ?3, ?4)",
            )?
            .execute(params![self.id, user_id, username, now.as_millisecond()])?;
        Ok(user_id)
    }
}

#[cfg(test)]
mod tests {
    use super::{
        super::testing::{ADMIN, NOW, audit, open, write},
        *,
    };

    const HOUR: i64 = 3_600_000;

    #[tokio::test]
    async fn only_a_code_within_its_limits_is_created() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        write(&db, |t| {
            Ok(t.execute("INSERT INTO grp VALUES (1, 'team')", [])?)
        })
        .await
        .expect("a new group");
        let now = NOW.as_millisecond();
        let year = now + 366 * 24 * HOUR;
        for (seats, expires_at, access_ends_at, group_ids, is_accepted) in [
            (1, now + 1, None, vec![], true),
            (1000, year, Some(now + 1), vec![1, 1], true),
            (0, now + 1, None, vec![], false),
            (1001, now + 1, None, vec![], false),
            (1, now, None, vec![], false),
            (1, year + 1, None, vec![], false),
            (1, i64::MAX, None, vec![], false),
            (1, now + 1, Some(now), vec![], false),
            (1, now + 1, Some(i64::MAX), vec![], false),
            (1, now + 1, None, vec![9], false),
        ] {
            let case = format!("{seats} {expires_at} {access_ends_at:?} {group_ids:?}");
            let new = NewSeats {
                seats,
                expires_at,
                access_ends_at,
                group_ids,
            };
            let created = write(&db, move |t| create(t, NOW, ADMIN, &new));
            match created.await {
                Ok(_) => assert!(is_accepted, "{case}"),
                Err(ApiError::InvalidRequest(_)) => assert!(!is_accepted, "{case}"),
                Err(error) => panic!("{case}: {error}"),
            }
        }
        for _ in 0..2 {
            write(&db, |t| close(t, NOW, ADMIN, 1))
                .await
                .expect("it exists");
        }
        let missing = write(&db, |t| close(t, NOW, ADMIN, 99)).await;
        assert!(matches!(missing, Err(ApiError::NotFound)));
        let end = now + 1;
        assert_eq!(
            audit(&db).await,
            [
                format!(
                    r#"info invite.created root {{"access_ends_at":null,"expires_at":{end},"groups":[],"is_admin":false,"seat_invite":1,"seats":1}}"#
                ),
                format!(
                    r#"info invite.created root {{"access_ends_at":{end},"expires_at":{year},"groups":["team"],"is_admin":false,"seat_invite":2,"seats":1000}}"#
                ),
                r#"info admin.changed root 1 {"new":{"closed":true},"object":"seat_invite","old":{"closed":false}}"#.to_owned(),
            ]
        );
    }
}
