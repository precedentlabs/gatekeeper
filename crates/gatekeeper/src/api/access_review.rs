//! `/admin/access-review`: who can get in and what they reach, also as CSV for auditors.

use std::sync::Arc;

use axum::{Json, Router, extract::State, response::Response, routing::get};
use foldhash::HashMap;
use gk_policy::{Counters, MonthlyKind, PathAccess, Qos, Via};
use jiff::{SignedDuration, Timestamp};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use super::{attachment, by_id};
use crate::{
    catalog,
    error::ApiError,
    hours,
    state::{AppState, Snapshot},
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
struct AccessReview {
    generated_at: i64,
    users: Vec<AccessUser>,
}

#[derive(Serialize)]
struct AccessUser {
    user_id: i64,
    username: String,
    display_name: String,
    enabled: bool,
    groups: Vec<String>,
    last_login: Option<i64>,
    keys: Vec<AccessKey>,
    /// What the policies grant, also to a user who is disabled and cannot log in.
    models: Vec<AccessModel>,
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
struct AccessModel {
    public_name: String,
    provider: String,
    via: Via,
    policy: String,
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

async fn review(state: &AppState) -> Result<AccessReview, ApiError> {
    let live = state.live.load_full();
    let globals = state.shared.globals.load_full();
    let (counters, realm) = (state.counters.clone(), state.realm);
    let review = state.db.read(move |conn| {
        let mut published = by_id(&live.catalog);
        published.retain(|_, model| globals.is_offered(realm, model));
        AccessReview::read(conn, &live, &published, &counters, Timestamp::now())
    });
    review.await
}

async fn show(State(state): State<Arc<AppState>>) -> Result<Json<AccessReview>, ApiError> {
    review(&state).await.map(Json)
}

async fn download(State(state): State<Arc<AppState>>) -> Result<Response, ApiError> {
    Ok(attachment(
        "text/csv; charset=utf-8",
        r#"attachment; filename="access-review.csv""#,
        review(&state).await?.csv(),
    ))
}

impl AccessReview {
    fn read(
        conn: &Connection,
        live: &Snapshot,
        published: &HashMap<i64, &catalog::Model>,
        counters: &Counters,
        now: Timestamp,
    ) -> Result<Self, ApiError> {
        let groups = groups::list(conn)?;
        let logins = audit::last_logins(conn)?;
        let stale_before = (now - STALE_AFTER).as_millisecond();
        let mut reviewed = Vec::new();
        for user in users::list(conn)? {
            let keys = keys::list(conn, user.id)?;
            // Retention may have removed the entry of a login that a key still knows of.
            let used = keys.iter().filter_map(|key| key.last_used_at);
            let last_login = used.chain(logins.get(&user.id).copied()).max();
            let access = live.policy.describe(counters, user.id, now);
            let models = access
                .into_iter()
                // A model may have been withdrawn since the policies were read.
                .filter_map(|access| Some((*published.get(&access.model)?, access.paths)))
                .flat_map(|(model, paths)| {
                    let token_missing = live.user_token(user.id, model).is_err();
                    let paths = paths.into_iter();
                    paths.map(move |path| AccessModel::new(model, &path, token_missing))
                });
            let groups = groups
                .iter()
                .filter(|group| group.user_ids.contains(&user.id));
            let enabled = user.is_enabled_at(now);
            reviewed.push(AccessUser {
                user_id: user.id,
                username: user.username,
                display_name: user.display_name,
                enabled,
                groups: groups.map(|group| group.name.clone()).collect(),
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
                models: models.collect(),
            });
        }
        Ok(Self {
            generated_at: now.as_millisecond(),
            users: reviewed,
        })
    }

    /// One line per key and per path to a model, each with its user; a user without either has one
    /// line.
    fn csv(&self) -> String {
        let mut csv = String::new();
        push_line(&mut csv, CSV_COLUMNS);
        for user in &self.users {
            user.push_lines(&mut csv);
        }
        csv
    }
}

impl AccessUser {
    fn push_lines(&self, csv: &mut String) {
        let groups = self.groups.join("; ");
        let last_login = self.last_login.map(time).unwrap_or_default();
        let user = [
            self.username.as_str(),
            &self.display_name,
            yes_or_no(self.enabled),
            &groups,
            &last_login,
        ];
        // The columns of a key, then those of a model.
        let mut line = |key: [&str; 7], model: [&str; 12]| {
            push_line(csv, user.into_iter().chain(key).chain(model));
        };
        for key in &self.keys {
            let created = time(key.created_at);
            let used = key.last_used_at.map(time).unwrap_or_default();
            let columns = [
                "key",
                &key.name,
                &key.fingerprint,
                yes_or_no(key.is_admin),
                &created,
                &used,
                yes_or_no(key.stale),
            ];
            line(columns, [""; 12]);
        }
        for model in &self.models {
            let block = model.block_id.to_string();
            let (via, qos) = (json!(model.via), json!(model.qos));
            let columns = [
                model.provider.as_str(),
                via.as_str().unwrap_or_default(),
                &model.policy,
                &block,
                &or_unlimited(model.rpm),
                &or_unlimited(model.concurrency),
                &or_unlimited(model.budget),
                &or_unlimited(model.tokens_in),
                &or_unlimited(model.tokens_out),
                &model.windows,
                qos.as_str().unwrap_or_default(),
                yes_or_no(model.token_missing),
            ];
            line(["model", &model.public_name, "", "", "", "", ""], columns);
        }
        if self.keys.is_empty() && self.models.is_empty() {
            line(["user", "", "", "", "", "", ""], [""; 12]);
        }
    }
}

impl AccessModel {
    fn new(model: &catalog::Model, path: &PathAccess<'_>, token_missing: bool) -> Self {
        let monthly = |kind| {
            let limit = path.monthly.iter().find(|limit| limit.kind == kind);
            limit.map(|limit| kind.in_api_units(limit.limit))
        };
        Self {
            public_name: model.public_name.as_ref().to_owned(),
            provider: model.provider.as_ref().to_owned(),
            via: path.via,
            policy: path.policy.to_owned(),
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

fn push_line<'a>(csv: &mut String, cells: impl IntoIterator<Item = &'a str>) {
    for (n, cell) in cells.into_iter().enumerate() {
        if n > 0 {
            csv.push(',');
        }
        push_cell(csv, cell);
    }
    csv.push_str("\r\n");
}

/// A `'` stands before what a spreadsheet would take for a formula (design step 12). With some
/// regional settings it splits at `;`, also within quotes that begin before the `;`, so what
/// follows one is treated like the start of the cell.
fn push_cell(csv: &mut String, cell: &str) {
    let is_quoted = cell.contains([',', '"', '\r', '\n']);
    if is_quoted {
        csv.push('"');
    }
    let mut is_start = true;
    for c in cell.chars() {
        if is_start && matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r') {
            csv.push('\'');
            is_start = false;
        } else {
            // After a `;` a spreadsheet takes quotes away, and maybe white space.
            is_start = c == ';' || is_start && (c == '"' || c.is_whitespace());
        }
        if c == '"' {
            csv.push('"');
        }
        csv.push(c);
    }
    if is_quoted {
        csv.push('"');
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_cell_cannot_start_a_formula_or_end_early() {
        for (cell, expected) in [
            ("alice", "alice"),
            ("", ""),
            ("a=b", "a=b"),
            ("=1+1", "'=1+1"),
            ("+1", "'+1"),
            ("-1", "'-1"),
            ("@sum", "'@sum"),
            ("\tx", "'\tx"),
            ("\rx", "\"'\rx\""),
            ("a,b", "\"a,b\""),
            ("=1,2", "\"'=1,2\""),
            ("x;y=1", "x;y=1"),
            ("x;=1+1;-y;z", "x;'=1+1;'-y;z"),
            ("a; \u{a0}@sum", "a; \u{a0}'@sum"),
            ("a,b;+1", "\"a,b;'+1\""),
            // A reader that splits at `;` drops the two quotes and is left with the formula.
            ("x;\"=1+1", "\"x;\"\"'=1+1\""),
            ("say \"hi\"", "\"say \"\"hi\"\"\""),
            ("a\nb", "\"a\nb\""),
        ] {
            let mut csv = String::new();
            push_cell(&mut csv, cell);
            assert_eq!(csv, expected, "{cell:?}");
        }
    }
}
