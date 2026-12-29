//! `/admin/access-review`: who can get in and what they reach, also as CSV for auditors.

use std::sync::Arc;

use axum::{Json, Router, extract::State, response::Response, routing::get};
use gk_policy::{Counters, PathAccess, Qos, Via, Weekday, Window};
use jiff::{SignedDuration, Timestamp};
use rusqlite::Connection;
use serde::Serialize;
use serde_json::json;
use uuid::Uuid;

use super::{attachment, by_id};
use crate::{
    catalog,
    error::ApiError,
    state::{AppState, Snapshot},
    store::{audit, groups, keys, users},
};

/// A key that was not used for this long stands out.
const STALE_AFTER: SignedDuration = SignedDuration::from_hours(24 * 90);

const CSV_COLUMNS: [&str; 20] = [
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
    "windows",
    "qos",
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
    windows: String,
    qos: Qos,
}

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/access-review", get(show))
        .route("/access-review.csv", get(download))
}

async fn review(state: &AppState) -> Result<AccessReview, ApiError> {
    let live = state.live.load_full();
    let counters = state.counters.clone();
    let review = state
        .db
        .read(move |conn| AccessReview::read(conn, &live, &counters, Timestamp::now()));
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
        counters: &Counters,
        now: Timestamp,
    ) -> Result<Self, ApiError> {
        let groups = groups::list(conn)?;
        let logins = audit::last_logins(conn)?;
        let published = by_id(&live.catalog);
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
                // A policy grants published models only.
                .filter_map(|access| Some((*published.get(&access.model)?, access.paths)))
                .flat_map(|(model, paths)| {
                    let paths = paths.into_iter();
                    paths.map(move |path| AccessModel::new(model, &path))
                });
            let groups = groups
                .iter()
                .filter(|group| group.user_ids.contains(&user.id));
            reviewed.push(AccessUser {
                user_id: user.id,
                username: user.username,
                display_name: user.display_name,
                enabled: user.enabled,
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
        let mut line = |key: [&str; 7], model: [&str; 8]| {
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
            line(columns, [""; 8]);
        }
        for model in &self.models {
            let block = model.block_id.to_string();
            let (via, qos) = (json!(model.via), json!(model.qos));
            let limit = |limit: Option<u32>| {
                limit.map_or_else(|| "unlimited".to_owned(), |n| n.to_string())
            };
            let columns = [
                model.provider.as_str(),
                via.as_str().unwrap_or_default(),
                &model.policy,
                &block,
                &limit(model.rpm),
                &limit(model.concurrency),
                &model.windows,
                qos.as_str().unwrap_or_default(),
            ];
            line(["model", &model.public_name, "", "", "", "", ""], columns);
        }
        if self.keys.is_empty() && self.models.is_empty() {
            line(["user", "", "", "", "", "", ""], [""; 8]);
        }
    }
}

impl AccessModel {
    fn new(model: &catalog::Model, path: &PathAccess<'_>) -> Self {
        Self {
            public_name: model.public_name.as_ref().to_owned(),
            provider: model.provider.as_ref().to_owned(),
            via: path.via,
            policy: path.policy.to_owned(),
            block_id: path.block,
            rpm: path.rpm.map(|usage| usage.limit),
            concurrency: path.concurrency.map(|usage| usage.limit),
            windows: path.schedule.map_or_else(
                || "always".to_owned(),
                |schedule| in_words(&schedule.windows, &schedule.timezone),
            ),
            qos: path.qos,
        }
    }
}

/// The allowed hours, such as `mon-fri 22:00-06:00; sat, sun 00:00-00:00 UTC` or `never`.
fn in_words(windows: &[Window], timezone: &str) -> String {
    let windows: Vec<String> = windows
        .iter()
        .filter(|window| !window.days.is_empty())
        .map(|Window { days, from, to }| {
            let (from, to) = (from.strftime("%H:%M"), to.strftime("%H:%M"));
            format!("{} {from}-{to}", day_names(days))
        })
        .collect();
    if windows.is_empty() {
        "never".to_owned()
    } else {
        format!("{} {timezone}", windows.join("; "))
    }
}

/// In the order of the week; three or more days in a row become `mon-wed`.
fn day_names(days: &[Weekday]) -> String {
    const NAMES: [&str; 7] = ["mon", "tue", "wed", "thu", "fri", "sat", "sun"];
    let mut is_named = [false; 7];
    for &day in days {
        is_named[day as usize] = true;
    }
    let mut names = Vec::new();
    let mut first = 0;
    while first < NAMES.len() {
        let run = is_named[first..].iter().take_while(|&&named| named).count();
        match run {
            0 => {}
            1 | 2 => names.extend(NAMES[first..first + run].iter().map(|&day| day.to_owned())),
            _ => names.push(format!("{}-{}", NAMES[first], NAMES[first + run - 1])),
        }
        first += run.max(1);
    }
    names.join(", ")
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
    use jiff::civil::Time;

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

    #[test]
    fn hours_are_said_in_words() {
        use Weekday::{Fri, Mon, Sat, Sun, Thu, Tue, Wed};
        let window = |days: &[Weekday]| Window {
            days: days.to_vec(),
            from: Time::midnight(),
            to: Time::constant(6, 30, 0, 0),
        };
        for (windows, expected) in [
            (vec![], "never"),
            (vec![window(&[])], "never"),
            (
                vec![window(&[]), window(&[Mon]), window(&[Sat, Sun])],
                "mon 00:00-06:30; sat, sun 00:00-06:30 UTC",
            ),
        ] {
            assert_eq!(in_words(&windows, "UTC"), expected);
        }
        for (days, expected) in [
            (&[Mon, Tue, Wed, Thu, Fri][..], "mon-fri"),
            (&[Sun, Sat], "sat, sun"),
            (&[Wed, Mon, Mon], "mon, wed"),
            (&[Mon, Tue, Wed, Fri, Sat, Sun], "mon-wed, fri-sun"),
            (&[Mon, Tue, Wed, Thu, Fri, Sat, Sun], "mon-sun"),
        ] {
            assert_eq!(day_names(days), expected, "{days:?}");
        }
    }
}
