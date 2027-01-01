//! `/admin/access-review`: who can get in and what they reach, also as CSV for auditors.

use std::{iter, mem, sync::Arc};

use axum::{Router, extract::State, response::Response, routing::get};
use bytes::Bytes;
use foldhash::HashMap;
use gk_policy::{MonthlyKind, PathAccess, Qos, Via};
use jiff::{SignedDuration, Timestamp};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use super::{attachment, by_id, csv::push_line, json_pieces, pieces, usage};
use crate::{
    catalog,
    error::ApiError,
    hours,
    state::AppState,
    store::{audit, groups, keys, users},
};

/// A key that was not used for this long stands out.
const STALE_AFTER: SignedDuration = SignedDuration::from_hours(24 * 90);

const CSV_COLUMNS: [&str; 24] = [
    "username",
    "display_name",
    "enabled",
    "groups",
    "last_login",
    "entry",
    "name",
    "fingerprint",
    "admin_key",
    "created_at",
    "last_used_at",
    "stale",
    "provider",
    "via",
    "policy",
    "block_id",
    "rpm",
    "concurrency",
    "budget",
    "tokens_in",
    "tokens_out",
    "windows",
    "qos",
    "token_missing",
];

#[derive(Serialize)]
struct AccessUser {
    user_id: i64,
    username: String,
    display_name: String,
    enabled: bool,
    groups: Vec<String>,
    last_login: Option<i64>,
    keys: Vec<AccessKey>,
}

#[derive(Serialize)]
struct AccessKey {
    name: String,
    fingerprint: String,
    is_admin: bool,
    created_at: i64,
    last_used_at: Option<i64>,
    stale: bool,
}

/// One path to a model; `None` limits are unlimited.
#[derive(Serialize)]
struct AccessModel<'a> {
    public_name: &'a str,
    provider: &'a str,
    via: Via,
    policy: &'a str,
    block_id: Uuid,
    rpm: Option<u32>,
    concurrency: Option<u32>,
    /// Of a calendar month; the budget in micro-USD.
    budget: Option<u64>,
    tokens_in: Option<u64>,
    tokens_out: Option<u64>,
    windows: String,
    qos: Qos,
    /// The provider requires a token of the user's own, and there is no usable one.
    token_missing: bool,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/access-review", get(show))
        .route("/access-review.csv", get(download))
}

async fn review(state: &AppState, csv: bool) -> Result<Response, ApiError> {
    // Only the linear database read takes a place of a report.
    let (now, users) = usage::read(state, read_users).await?;
    let (live, globals) = (state.live.load_full(), state.shared.globals.load_full());
    let mut published = by_id(&live.catalog);
    published.retain(|_, model| globals.is_offered(model));
    let (published, counters) = (Arc::new(published), state.counters.clone());
    let mut head = String::new();
    if csv {
        push_line(&mut head, CSV_COLUMNS);
    } else {
        head = format!(r#"{{"generated_at":{},"users":["#, now.as_millisecond());
    }
    let close = move || (!csv).then_some(Ok(Bytes::from_static(b"]}")));
    // One part for each path and key: a user can have thousands of paths to one model, and each row
    // of the CSV repeats all groups of its user.
    let body = users.into_iter().enumerate().flat_map(move |(at, user)| {
        let user_id = user.user_id;
        // A model may have been withdrawn since the policies were read.
        let models = live.policy.models(user_id);
        let models: Vec<_> = models
            .filter_map(|id| published.get(&id).cloned())
            .collect();
        let (user_head, keys, prefix) = user_head(csv, at > 0, models.is_empty(), user);
        let prefix = Arc::new(prefix);
        let of_key = Arc::clone(&prefix);
        let keys = keys.into_iter().map(move |key| Ok(key_row(&of_key, &key)));
        let snapshot = Arc::clone(&live);
        let paths = models.into_iter().flat_map(move |model| {
            let missing = snapshot.user_token(user_id, &model).is_err();
            let links = snapshot.policy.links(user_id, model.id);
            links.map(move |link| (Arc::clone(&model), missing, link))
        });
        let (live, counters) = (Arc::clone(&live), counters.clone());
        let rows = paths.enumerate().map(move |(at, (model, missing, link))| {
            let of = (user_id, model.id, link);
            let mut buf = Vec::new();
            if let Some(path) = live.policy.describe_link(&counters, of, now) {
                let entry = AccessModel::new(&model, &path, missing);
                write_entry(csv, at > 0, &entry, &prefix, &mut buf)?;
            }
            Ok(Bytes::from(buf))
        });
        let parts = iter::once(user_head).chain(keys);
        parts.chain(rows).chain(close())
    });
    let stream = iter::once(Ok(Bytes::from(head))).chain(body).chain(close());
    if !csv {
        return Ok(json_pieces(stream));
    }
    let name = r#"attachment; filename="access-review.csv""#;
    Ok(attachment("text/csv; charset=utf-8", name, pieces(stream)))
}

async fn show(State(state): State<Arc<AppState>>) -> Result<Response, ApiError> {
    review(&state, false).await
}

async fn download(State(state): State<Arc<AppState>>) -> Result<Response, ApiError> {
    review(&state, true).await
}

/// All users, without their models, and the moment that this is true for.
fn read_users(conn: &Connection) -> Result<(Timestamp, Vec<AccessUser>), ApiError> {
    let now = Timestamp::now();
    let mut user_groups: HashMap<i64, Vec<String>> = HashMap::default();
    for group in groups::list(conn)? {
        for user_id in group.user_ids {
            let list = user_groups.entry(user_id).or_default();
            list.push(group.name.clone());
        }
    }
    let logins = audit::last_logins(conn)?;
    let stale_before = (now - STALE_AFTER).as_millisecond();
    let mut reviewed = Vec::new();
    for user in users::list(conn)? {
        let keys = keys::list(conn, user.id)?;
        // Retention may have removed the entry of a login that a key still knows of.
        let used = keys.iter().filter_map(|key| key.last_used_at);
        let last_login = used.chain(logins.get(&user.id).copied()).max();
        let enabled = user.is_enabled_at(now);
        reviewed.push(AccessUser {
            user_id: user.id,
            username: user.username,
            display_name: user.display_name,
            enabled,
            groups: user_groups.remove(&user.id).unwrap_or_default(),
            last_login,
            keys: keys
                .into_iter()
                .map(|key| AccessKey {
                    stale: key.last_used_at.unwrap_or(key.created_at) < stale_before,
                    name: key.name,
                    fingerprint: key.fingerprint,
                    is_admin: key.is_admin,
                    created_at: key.created_at,
                    last_used_at: key.last_used_at,
                })
                .collect(),
        });
    }
    Ok((now, reviewed))
}

/// What comes before the models of a user, and for the CSV the keys that are still to be written
/// and the cells that each row begins with.
fn user_head(
    csv: bool,
    comma: bool,
    no_models: bool,
    mut user: AccessUser,
) -> (
    Result<Bytes, serde_json::Error>,
    Vec<AccessKey>,
    [String; 5],
) {
    let mut buf = Vec::new();
    if !csv {
        if comma {
            buf.push(b',');
        }
        let head = serde_json::to_writer(&mut buf, &user).map(|()| {
            // Replace the closing `}` of `AccessUser` with its `models` array.
            buf.pop();
            buf.extend_from_slice(br#","models":["#);
            Bytes::from(buf)
        });
        return (head, Vec::new(), Default::default());
    }
    let keys = mem::take(&mut user.keys);
    let prefix = [
        user.username,
        user.display_name,
        yes_or_no(user.enabled).to_owned(),
        user.groups.join("; "),
        user.last_login.map(time).unwrap_or_default(),
    ];
    if keys.is_empty() && no_models {
        push_row(
            &mut buf,
            &prefix,
            ["user", "", "", "", "", "", ""],
            &[""; 12],
        );
    }
    (Ok(Bytes::from(buf)), keys, prefix)
}

fn key_row(prefix: &[String; 5], key: &AccessKey) -> Bytes {
    let created = time(key.created_at);
    let used = key.last_used_at.map(time).unwrap_or_default();
    let cols = [
        "key",
        &key.name,
        &key.fingerprint,
        yes_or_no(key.is_admin),
        &created,
        &used,
        yes_or_no(key.stale),
    ];
    let mut buf = Vec::new();
    push_row(&mut buf, prefix, cols, &[""; 12]);
    Bytes::from(buf)
}

fn write_entry(
    csv: bool,
    comma: bool,
    entry: &AccessModel<'_>,
    prefix: &[String; 5],
    buf: &mut Vec<u8>,
) -> Result<(), serde_json::Error> {
    if !csv {
        if comma {
            buf.push(b',');
        }
        return serde_json::to_writer(buf, entry);
    }
    let block = entry.block_id.to_string();
    let (via, qos) = (json!(entry.via), json!(entry.qos));
    let cols = [
        entry.provider,
        via.as_str().unwrap_or_default(),
        entry.policy,
        &block,
        &or_unlimited(entry.rpm),
        &or_unlimited(entry.concurrency),
        &or_unlimited(entry.budget),
        &or_unlimited(entry.tokens_in),
        &or_unlimited(entry.tokens_out),
        &entry.windows,
        qos.as_str().unwrap_or_default(),
        yes_or_no(entry.token_missing),
    ];
    push_row(
        buf,
        prefix,
        ["model", entry.public_name, "", "", "", "", ""],
        &cols,
    );
    Ok(())
}

fn push_row(buf: &mut Vec<u8>, prefix: &[String; 5], key: [&str; 7], model: &[&str; 12]) {
    let mut line = String::new();
    let cells = prefix.iter().map(String::as_str).chain(key).chain(*model);
    push_line(&mut line, cells);
    buf.extend_from_slice(line.as_bytes());
}

impl<'a> AccessModel<'a> {
    fn new(model: &'a catalog::Model, path: &PathAccess<'a>, token_missing: bool) -> Self {
        let monthly = |kind| {
            let limit = path.monthly.iter().find(|limit| limit.kind == kind);
            limit.map(|limit| kind.in_api_units(limit.limit))
        };
        Self {
            public_name: &model.public_name,
            provider: &model.provider,
            via: path.via,
            policy: path.policy,
            block_id: path.block,
            rpm: path.rpm.map(|usage| usage.limit),
            concurrency: path.concurrency.map(|usage| usage.limit),
            budget: monthly(MonthlyKind::Budget),
            tokens_in: monthly(MonthlyKind::TokensIn),
            tokens_out: monthly(MonthlyKind::TokensOut),
            windows: path.schedule.map_or_else(
                || "always".to_owned(),
                |schedule| hours::in_words(&schedule.windows, &schedule.timezone),
            ),
            qos: path.qos,
            token_missing,
        }
    }
}

fn or_unlimited(limit: Option<impl ToString>) -> String {
    limit.map_or_else(|| "unlimited".to_owned(), |limit| limit.to_string())
}

const fn yes_or_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

fn time(millis: i64) -> String {
    Timestamp::from_millisecond(millis).map_or_else(|_| millis.to_string(), |time| time.to_string())
}

#[cfg(test)]
mod tests {
    use std::{pin::pin, time::Duration};

    use axum::body::to_bytes;
    use serde_json::Value;
    use tokio::time::{pause, resume, timeout};

    use super::*;
    use crate::{server::testing::state, store::testing::add_user};

    #[tokio::test]
    async fn the_review_waits_for_a_place_and_is_dated_by_what_it_shows() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let taken = state.reports.acquire_many(4).await.expect("never closed");
        let mut answer = pin!(show(State(Arc::clone(&state))));
        // A stopped clock goes on only when nothing else is left to do, such as a database read.
        pause();
        let early = timeout(Duration::from_secs(1), answer.as_mut()).await;
        resume();
        assert!(early.is_err(), "no place is free");

        add_user(&state.db, "late").await;
        let added = Timestamp::now().as_millisecond();
        drop(taken);
        let body = answer.await.expect("the review").into_body();
        let body = to_bytes(body, usize::MAX).await.expect("a complete body");
        let review: Value = serde_json::from_slice(&body).expect("JSON");
        assert_eq!(review["users"][0]["username"], "late");
        let at = review["generated_at"].as_i64().expect("a time");
        assert!(at >= added, "{at} is before {added}");
    }
}
