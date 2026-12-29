//! Each user's own token for a provider that requires one, sealed like an API key.

use std::sync::Arc;

use anyhow::Context as _;
use foldhash::HashMap;
use jiff::Timestamp;
use rusqlite::{Connection, OptionalExtension as _, Transaction, params};
use serde_json::json;

use super::{Change, must_exist, secret};
use crate::{
    audit::{Actor, Kind},
    catalog::UserToken,
    error::ApiError,
    seal::{Cipher, Owner},
};

/// A provider that requires user tokens, and when the user's token was set.
pub struct StoredToken {
    pub provider_id: i64,
    pub provider: String,
    /// Unix milliseconds; `None` without a token that can be opened.
    pub set_at: Option<i64>,
}

/// The providers with the switch on, by name. A stored token that cannot be opened counts as not
/// set.
pub fn list(
    conn: &Connection,
    cipher: &Cipher,
    user_id: i64,
) -> Result<Vec<StoredToken>, ApiError> {
    must_exist(
        conn,
        "SELECT EXISTS (SELECT 1 FROM user WHERE id = ?1)",
        user_id,
    )?;
    let mut tokens = conn.prepare_cached(
        "SELECT provider.id, provider.name, token_enc, set_at, user_token.id FROM provider \
         LEFT JOIN user_token ON provider_id = provider.id AND user_id = ?1 \
         WHERE per_user_token ORDER BY provider.name",
    )?;
    let rows = tokens.query_map([user_id], |row| {
        let provider_id = row.get(0)?;
        let owner = Owner::UserToken {
            user_id,
            provider_id,
        };
        let is_usable = match row.get::<_, Option<String>>(2)? {
            Some(sealed) => usable(cipher, owner, row.get(4)?, &sealed).is_some(),
            None => false,
        };
        Ok(StoredToken {
            provider_id,
            provider: row.get(1)?,
            set_at: if is_usable { row.get(3)? } else { None },
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<_>>()?)
}

/// The usable tokens of the providers with the switch on, by user and provider.
pub fn all(
    conn: &Connection,
    cipher: &Cipher,
) -> rusqlite::Result<HashMap<(i64, i64), Arc<UserToken>>> {
    let mut tokens = conn.prepare_cached(
        "SELECT user_token.id, user_id, provider_id, token_enc FROM user_token \
         JOIN provider ON provider.id = provider_id WHERE per_user_token",
    )?;
    let rows = tokens.query_map([], |row| {
        let (user_id, provider_id) = (row.get(1)?, row.get(2)?);
        let owner = Owner::UserToken {
            user_id,
            provider_id,
        };
        let token = usable(cipher, owner, row.get(0)?, &row.get::<_, String>(3)?);
        Ok(token.map(|token| ((user_id, provider_id), Arc::new(token))))
    })?;
    rows.filter_map(Result::transpose).collect()
}

/// The token of row `id`. One that cannot be opened is logged, by the ids of its owner only, and
/// counts as not set.
fn usable(cipher: &Cipher, owner: Owner, id: i64, sealed: &str) -> Option<UserToken> {
    let token = cipher.open(owner, sealed).and_then(|token| {
        UserToken::new(id, &token).with_context(|| format!("the {owner} is not valid"))
    });
    token
        .inspect_err(|error| tracing::error!(error = format!("{error:#}"), "token ignored"))
        .ok()
}

/// Holds a secret, so it has no `Debug`.
pub struct NewToken<'a> {
    pub user_id: i64,
    pub provider_id: i64,
    pub token: &'a str,
}

/// Sets or replaces the user's token. A replaced token's row is deleted and a new one inserted: its
/// id, never reused, names the token's value.
pub fn set(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    cipher: &Cipher,
    &NewToken {
        user_id,
        provider_id,
        token,
    }: &NewToken<'_>,
) -> Result<(), ApiError> {
    let target = target(
        transaction,
        "SELECT username, provider.name FROM user, provider \
         WHERE user.id = ?1 AND provider.id = ?2 AND per_user_token",
        [user_id, provider_id],
    )?;
    let owner = Owner::UserToken {
        user_id,
        provider_id,
    };
    let sealed = cipher.seal(owner, secret::valid(token)?)?;
    let replaced = delete(transaction, user_id, provider_id)? > 0;
    transaction
        .prepare_cached(
            "INSERT INTO user_token (user_id, provider_id, token_enc, set_at) \
             VALUES (?1, ?2, ?3, ?4)",
        )?
        .execute(params![user_id, provider_id, sealed, now.as_millisecond()])?;
    let change = if replaced {
        Change::edited("token", &target, json!({}), json!({ "token": "changed" }))
    } else {
        Change::created("token", &target, json!({ "token": "set" }))
    };
    audited(change, actor, user_id).append(transaction, now, actor)
}

/// Works with the switch off too.
pub fn remove(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    user_id: i64,
    provider_id: i64,
) -> Result<(), ApiError> {
    let target = target(
        transaction,
        "SELECT username, provider.name FROM user_token \
         JOIN user ON user.id = user_id JOIN provider ON provider.id = provider_id \
         WHERE user_id = ?1 AND provider_id = ?2",
        [user_id, provider_id],
    )?;
    delete(transaction, user_id, provider_id)?;
    let change = Change::deleted("token", &target, json!({ "token": "set" }));
    audited(change, actor, user_id).append(transaction, now, actor)
}

/// What the audit log calls a token, `<username>/<provider>`, from a query for those two columns
/// over a user id and a provider id; `NotFound` without a row.
fn target(conn: &Connection, query: &'static str, ids: [i64; 2]) -> Result<String, ApiError> {
    let (username, provider) = conn
        .prepare_cached(query)?
        .query_row(ids, |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
        })
        .optional()?
        .ok_or(ApiError::NotFound)?;
    Ok(format!("{username}/{provider}"))
}

fn delete(
    transaction: &Transaction<'_>,
    user_id: i64,
    provider_id: i64,
) -> Result<usize, ApiError> {
    Ok(transaction
        .prepare_cached("DELETE FROM user_token WHERE user_id = ?1 AND provider_id = ?2")?
        .execute([user_id, provider_id])?)
}

/// A `token.changed` entry: a warning when it concerns another user's token.
fn audited<'a>(change: Change<'a>, actor: Actor<'_>, user_id: i64) -> Change<'a> {
    Change {
        kind: Kind::TokenChanged,
        ..change.warning_if(actor.user_id != Some(user_id))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::{
        super::{
            providers::{self, OnNewHost},
            testing::{
                ADMIN, NOW, add_provider, add_user, audit, ids, require_tokens, set_token,
                token_options, write,
            },
            users,
        },
        *,
    };
    use crate::{server::testing::state, state::AppState};

    /// The user's list as (provider id, name, set at).
    async fn listed(state: &AppState, user_id: i64) -> Vec<(i64, String, Option<i64>)> {
        let cipher = Arc::clone(&state.cipher);
        let listed = state
            .db
            .read(move |conn| list(conn, &cipher, user_id))
            .await;
        let listed = listed.unwrap_or_else(|error| panic!("{error:?}"));
        let shown = listed
            .into_iter()
            .map(|t| (t.provider_id, t.provider, t.set_at));
        shown.collect()
    }

    #[tokio::test]
    async fn tokens_are_set_replaced_and_removed_by_admins_and_their_users() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let (db, cipher) = (&state.db, &state.cipher);
        let openai = add_provider(db, "openai").await;
        let off = add_provider(db, "off").await;
        require_tokens(db, openai, OnNewHost::Delete).await;
        let alice = add_user(db, "alice").await;
        let bob = add_user(db, "bob").await;
        let own = Actor {
            user_id: Some(alice),
            username: Some("alice"),
            key_fingerprint: Some("SHA512:a"),
            conn_id: Some(8),
            ip: None,
        };
        assert_eq!(
            listed(&state, alice).await,
            [(openai, "openai".to_owned(), None)]
        );

        set_token(db, cipher, ADMIN, (alice, openai), " sk-alice-1 ")
            .await
            .expect("set by an admin");
        let first = ids(db, "user_token").await;
        let set_at = Some(NOW.as_millisecond());
        let provider = "openai".to_owned();
        assert_eq!(
            listed(&state, alice).await,
            [(openai, provider.clone(), set_at)]
        );
        assert_eq!(listed(&state, bob).await, [(openai, provider, None)]);
        set_token(db, cipher, own, (alice, openai), "sk-alice-2")
            .await
            .expect("replaced by its user");
        let second = ids(db, "user_token").await;
        assert_ne!(first, second, "a replaced token gets a new row");
        let removed = write(db, move |t| remove(t, NOW, own, alice, openai));
        removed.await.expect("removed by its user");
        set_token(db, cipher, own, (alice, openai), "sk-alice-3")
            .await
            .expect("set by its user");
        set_token(db, cipher, ADMIN, (alice, openai), "sk-alice-4")
            .await
            .expect("replaced by an admin");
        let removed = write(db, move |t| remove(t, NOW, ADMIN, alice, openai));
        removed.await.expect("removed by an admin");

        let entries = audit(db).await;
        assert_eq!(
            entries[entries.len() - 6..],
            [
                r#"warning token.changed root alice/openai {"new":{"token":"set"},"object":"token","old":null}"#,
                r#"info token.changed alice alice/openai {"new":{"token":"changed"},"object":"token","old":{}}"#,
                r#"info token.changed alice alice/openai {"new":null,"object":"token","old":{"token":"set"}}"#,
                r#"info token.changed alice alice/openai {"new":{"token":"set"},"object":"token","old":null}"#,
                r#"warning token.changed root alice/openai {"new":{"token":"changed"},"object":"token","old":{}}"#,
                r#"warning token.changed root alice/openai {"new":null,"object":"token","old":{"token":"set"}}"#,
            ]
        );
        assert!(entries.iter().all(|entry| !entry.contains("sk-alice")));
        for file in ["tenant.db", "tenant.db-wal", "tenant.db-shm"] {
            let path = state.shared.config.data_dir.join("tenants/1").join(file);
            let bytes = tokio::fs::read(&path).await.expect(file);
            let is_plain = bytes.windows(8).any(|at| at == b"sk-alice");
            assert!(!is_plain, "{file}");
        }

        // Refused: nothing changes and nothing is audited.
        let entries = entries.len();
        for (case, user_id, provider_id, token, code) in [
            ("unknown user", 99, openai, "sk", "not_found"),
            ("unknown provider", alice, 99, "sk", "not_found"),
            ("switch off", alice, off, "sk", "not_found"),
            ("empty", alice, openai, " ", "invalid_request"),
            ("unsendable", alice, openai, "a\nb", "invalid_request"),
        ] {
            let result = set_token(db, cipher, ADMIN, (user_id, provider_id), token).await;
            assert_eq!(result.expect_err(case).status_and_code().1, code, "{case}");
        }
        let gone = write(db, move |t| remove(t, NOW, ADMIN, alice, openai));
        assert!(matches!(gone.await, Err(ApiError::NotFound)), "no token");
        let cipher = Arc::clone(cipher);
        let unknown = db.read(move |conn| list(conn, &cipher, 99));
        assert!(matches!(unknown.await, Err(ApiError::NotFound)), "no user");
        assert_eq!(ids(db, "user_token").await, [0; 0]);
        assert_eq!(audit(db).await.len(), entries);
    }

    #[tokio::test]
    async fn tokens_outlive_the_switch_but_not_their_user_or_provider() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let (db, cipher) = (&state.db, &state.cipher);
        // Listed by name, not by id.
        let other = add_provider(db, "other").await;
        let openai = add_provider(db, "openai").await;
        let alice = add_user(db, "alice").await;
        let bob = add_user(db, "bob").await;
        for provider in [openai, other] {
            require_tokens(db, provider, OnNewHost::Keep).await;
        }
        for pair in [(alice, openai), (bob, openai), (alice, other), (bob, other)] {
            let set = set_token(db, cipher, ADMIN, pair, "sk-user");
            set.await.expect("the switch is on");
        }

        // Bob's row holds Alice's sealed token: it opens for her only.
        write(db, move |t| {
            t.execute(
                "UPDATE user_token SET token_enc = (SELECT token_enc FROM user_token \
                 WHERE user_id = ?1 AND provider_id = ?3) WHERE user_id = ?2 AND provider_id = ?3",
                [alice, bob, openai],
            )?;
            Ok(())
        })
        .await
        .expect("a valid statement");
        let set_at = Some(NOW.as_millisecond());
        let expected = [
            (openai, "openai".to_owned(), None),
            (other, "other".to_owned(), set_at),
        ];
        assert_eq!(listed(&state, bob).await, expected);

        write(db, token_options(openai, false, Some(OnNewHost::Keep)))
            .await
            .expect("off with the choice");
        assert_eq!(
            listed(&state, alice).await,
            [(other, "other".to_owned(), set_at)],
            "a provider with the switch off is not listed"
        );
        let again = set_token(db, cipher, ADMIN, (alice, openai), "sk-new").await;
        assert!(
            matches!(again, Err(ApiError::NotFound)),
            "no token while off"
        );
        assert_eq!(
            ids(db, "user_token").await.len(),
            4,
            "the switch keeps them"
        );
        let removed = write(db, move |t| remove(t, NOW, ADMIN, alice, openai));
        removed.await.expect("removing works while off");

        let deleted = write(db, move |t| users::delete(t, NOW, ADMIN, bob));
        deleted.await.expect("bob exists");
        let deleted = write(db, move |t| providers::delete(t, NOW, ADMIN, other));
        deleted.await.expect("the provider exists");
        assert_eq!(ids(db, "user_token").await, [0; 0]);
    }
}
