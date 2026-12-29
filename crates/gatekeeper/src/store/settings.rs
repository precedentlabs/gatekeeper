//! Settings that an admin changes in the web UI, and when retention last ran. The public address
//! wins over the one in `gatekeeper.toml`.

use std::{fmt::Display, ops::RangeInclusive};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params, types::Type};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

use super::{Change, audit::Stream};
use crate::{
    audit::{Actor, Kind, Severity, to_json},
    config::{ADDRESS_RULE, Config, PublicAddress},
    error::ApiError,
};

const PUBLIC_ADDRESS: &str = "public_address";
const AUDIT_RETENTION_DAYS: &str = "audit_retention_days";
const USAGE_RETENTION_DAYS: &str = "usage_retention_days";
/// Unix milliseconds.
const LAST_PURGE: &str = "last_purge";

const DEFAULT_RETENTION_DAYS: i64 = 365;
const RETENTION_DAYS: RangeInclusive<i64> = 30..=3650;
const RETENTION_RULE: &str = "A retention period is a whole number of days from 30 to 3650.";

pub const DAY: SignedDuration = SignedDuration::from_hours(24);

/// For how many days entries are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct Periods {
    pub audit_retention_days: i64,
    pub usage_retention_days: i64,
}

/// What an admin can change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Stored {
    /// `None` for the config file's value.
    public_address: Option<PublicAddress>,
    #[serde(flatten)]
    periods: Periods,
}

#[derive(Debug, Serialize)]
pub struct Settings {
    #[serde(flatten)]
    stored: Stored,
    config_public_address: PublicAddress,
    /// How many entries the next purge removes; fewer when it finds the export behind.
    audit_next_purge: i64,
    usage_next_purge: i64,
}

/// Changes only the fields it carries.
#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SettingsUpdate {
    pub public_address: AddressUpdate,
    #[serde(deserialize_with = "not_null")]
    pub audit_retention_days: Option<i64>,
    #[serde(deserialize_with = "not_null")]
    pub usage_retention_days: Option<i64>,
}

/// `null` must not count as absent.
fn not_null<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Option<i64>, D::Error> {
    i64::deserialize(deserializer).map(Some)
}

/// As JSON: absent, `null` or `host:port`.
#[derive(Debug, Default, Deserialize)]
#[serde(from = "Option<String>")]
pub enum AddressUpdate {
    #[default]
    Keep,
    UseConfig,
    Set(String),
}

impl From<Option<String>> for AddressUpdate {
    fn from(address: Option<String>) -> Self {
        address.map_or(Self::UseConfig, Self::Set)
    }
}

impl Periods {
    /// Older rows have expired at `now`.
    pub fn before(self, stream: Stream, now: Timestamp) -> Timestamp {
        let days = match stream {
            Stream::Audit => self.audit_retention_days,
            Stream::Usage => self.usage_retention_days,
        };
        now - SignedDuration::from_hours(24 * days)
    }

    fn is_valid(self) -> bool {
        RETENTION_DAYS.contains(&self.audit_retention_days)
            && RETENTION_DAYS.contains(&self.usage_retention_days)
    }
}

/// The settings, with what the next purge removes. `preview` shows other periods than the stored
/// ones, without saving them.
pub fn read(
    conn: &Connection,
    config: &Config,
    now: Timestamp,
    preview: Option<Periods>,
) -> Result<Settings, ApiError> {
    let mut stored = Stored::read(conn)?;
    if let Some(periods) = preview {
        stored.periods = periods;
    }
    if !stored.periods.is_valid() {
        return Err(ApiError::InvalidRequest(RETENTION_RULE));
    }
    let next_purge = next_purge(conn, now)?;
    let count = |stream: Stream| {
        stream.count_expired(conn, next_purge, stored.periods.before(stream, next_purge))
    };
    Ok(Settings {
        audit_next_purge: count(Stream::Audit)?,
        usage_next_purge: count(Stream::Usage)?,
        config_public_address: config.public_address.clone(),
        stored,
    })
}

pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    update: &SettingsUpdate,
) -> Result<(), ApiError> {
    let old = Stored::read(transaction)?;
    let mut new = old.clone();
    match &update.public_address {
        AddressUpdate::Keep => {}
        AddressUpdate::UseConfig => {
            new.public_address = None;
            transaction
                .prepare_cached("DELETE FROM setting WHERE key = ?1")?
                .execute([PUBLIC_ADDRESS])?;
        }
        AddressUpdate::Set(address) => {
            let address: PublicAddress = address
                .parse()
                .map_err(|_| ApiError::InvalidRequest(ADDRESS_RULE))?;
            set(transaction, PUBLIC_ADDRESS, &address)?;
            new.public_address = Some(address);
        }
    }
    if let Some(days) = update.audit_retention_days {
        new.periods.audit_retention_days = days;
        set(transaction, AUDIT_RETENTION_DAYS, &days)?;
    }
    if let Some(days) = update.usage_retention_days {
        new.periods.usage_retention_days = days;
        set(transaction, USAGE_RETENTION_DAYS, &days)?;
    }
    if !new.periods.is_valid() {
        return Err(ApiError::InvalidRequest(RETENTION_RULE));
    }
    let is_warning = new.public_address != old.public_address
        || new.periods.audit_retention_days < old.periods.audit_retention_days
        || new.periods.usage_retention_days < old.periods.usage_retention_days;
    let change = Change {
        kind: Kind::AdminChanged,
        severity: if is_warning {
            Severity::Warning
        } else {
            Severity::Info
        },
        object: "setting",
        target: None,
        old: serde_json::to_value(&old).map_err(anyhow::Error::from)?,
        new: serde_json::to_value(&new).map_err(anyhow::Error::from)?,
    };
    change.append(transaction, now, actor)?;
    Ok(())
}

/// The address that invites tell clients to connect to, from the service's database. The service's
/// [`reload`](crate::state::AppState::reload) reads it for the server, and the command line for
/// itself.
pub fn public_address(conn: &Connection, config: &Config) -> rusqlite::Result<PublicAddress> {
    let stored = get(conn, PUBLIC_ADDRESS)?;
    Ok(stored.unwrap_or_else(|| config.public_address.clone()))
}

pub fn periods(conn: &Connection) -> rusqlite::Result<Periods> {
    let days = |key| {
        let days = get(conn, key)?.unwrap_or(DEFAULT_RETENTION_DAYS);
        if RETENTION_DAYS.contains(&days) {
            Ok(days)
        } else {
            Err(invalid(key, RETENTION_RULE))
        }
    };
    Ok(Periods {
        audit_retention_days: days(AUDIT_RETENTION_DAYS)?,
        usage_retention_days: days(USAGE_RETENTION_DAYS)?,
    })
}

/// When the next purge is due: a day after the last one, however often the server restarts. `now`
/// when it is overdue, when there was none yet and when the clock was set back.
pub fn next_purge(conn: &Connection, now: Timestamp) -> rusqlite::Result<Timestamp> {
    let last: Option<i64> = get(conn, LAST_PURGE)?;
    let last = last.and_then(|last| Timestamp::from_millisecond(last).ok());
    Ok(match last {
        Some(last) if last <= now => now.max(last + DAY),
        _ => now,
    })
}

pub fn set_last_purge(transaction: &Transaction<'_>, now: Timestamp) -> rusqlite::Result<()> {
    set(transaction, LAST_PURGE, &now.as_millisecond())
}

impl Stored {
    fn read(conn: &Connection) -> rusqlite::Result<Self> {
        Ok(Self {
            public_address: get(conn, PUBLIC_ADDRESS)?,
            periods: periods(conn)?,
        })
    }
}

fn get<T: DeserializeOwned>(conn: &Connection, key: &str) -> rusqlite::Result<Option<T>> {
    let stored = conn
        .prepare_cached("SELECT value FROM setting WHERE key = ?1")?
        .query_row([key], |row| row.get::<_, String>(0))
        .optional()?;
    let value = stored.map(|stored| serde_json::from_str(&stored));
    value.transpose().map_err(|error| invalid(key, error))
}

fn invalid(key: &str, reason: impl Display) -> rusqlite::Error {
    let error = format!("the setting {key} is not valid: {reason}");
    rusqlite::Error::FromSqlConversionFailure(0, Type::Text, error.into())
}

fn set(transaction: &Transaction<'_>, key: &str, value: &impl Serialize) -> rusqlite::Result<()> {
    transaction
        .prepare_cached("INSERT OR REPLACE INTO setting (key, value) VALUES (?1, ?2)")?
        .execute(params![key, to_json(value)?])
        .map(drop)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{
        super::testing::{ADMIN, NOW, add_entries, add_requests, audit, open, write},
        *,
    };
    use crate::db::Db;

    fn config() -> Config {
        Config::new("10.20.0.5:2222".parse().expect("valid"))
    }

    async fn put(db: &Db, change: Value) -> Result<(), ApiError> {
        let change: SettingsUpdate = serde_json::from_value(change).expect("an update");
        write(db, move |t| update(t, NOW, ADMIN, &change)).await
    }

    async fn get(db: &Db, now: Timestamp, preview: Option<Periods>) -> Result<Value, ApiError> {
        let settings = db.read(move |conn| read(conn, &config(), now, preview));
        Ok(serde_json::to_value(settings.await?).expect("serialises"))
    }

    #[tokio::test]
    async fn settings_have_the_shape_that_the_web_ui_expects() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let year = NOW - SignedDuration::from_hours(24 * 365);
        add_entries(&db, (-37..5).map(move |n| year.as_millisecond() + n)).await;
        add_requests(&db, (-214..5).map(move |n| year.as_millisecond() + n)).await;
        put(&db, json!({ "public_address": "gate.example.com:2222" }))
            .await
            .expect("valid");
        let golden = include_str!("../../../../ui/shared/fixtures/settings.json");
        let golden: Value = serde_json::from_str(golden).expect("JSON");
        assert_eq!(get(&db, NOW, None).await.expect("valid"), golden);
    }

    #[tokio::test]
    async fn an_update_changes_and_audits_only_what_it_carries() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        for change in [
            json!({ "audit_retention_days": 400 }),
            json!({ "audit_retention_days": 400 }),
            json!({ "audit_retention_days": 30, "usage_retention_days": 3650 }),
            json!({ "public_address": "[2001:db8::1]:22" }),
            json!({ "usage_retention_days": 3649 }),
            json!({}),
            json!({ "public_address": null }),
            json!({ "public_address": null }),
        ] {
            put(&db, change).await.expect("valid");
        }
        assert_eq!(
            audit(&db).await,
            [
                r#"info admin.changed root {"new":{"audit_retention_days":400},"object":"setting","old":{"audit_retention_days":365}}"#,
                r#"warning admin.changed root {"new":{"audit_retention_days":30,"usage_retention_days":3650},"object":"setting","old":{"audit_retention_days":400,"usage_retention_days":365}}"#,
                r#"warning admin.changed root {"new":{"public_address":"[2001:db8::1]:22"},"object":"setting","old":{"public_address":null}}"#,
                r#"warning admin.changed root {"new":{"usage_retention_days":3649},"object":"setting","old":{"usage_retention_days":3650}}"#,
                r#"warning admin.changed root {"new":{"public_address":null},"object":"setting","old":{"public_address":"[2001:db8::1]:22"}}"#,
            ]
        );
        let settings = get(&db, NOW, None).await.expect("valid");
        assert_eq!(settings["public_address"], Value::Null);
        assert_eq!(settings["config_public_address"], "10.20.0.5:2222");
        assert_eq!(settings["audit_retention_days"], 30);
        assert_eq!(settings["usage_retention_days"], 3649);
    }

    #[tokio::test]
    async fn invalid_values_change_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        for (change, rule) in [
            (json!({ "audit_retention_days": 29 }), RETENTION_RULE),
            (json!({ "audit_retention_days": 3651 }), RETENTION_RULE),
            (json!({ "usage_retention_days": -1 }), RETENTION_RULE),
            (json!({ "usage_retention_days": i64::MAX }), RETENTION_RULE),
            (json!({ "public_address": "gate.example" }), ADDRESS_RULE),
            (
                json!({ "public_address": "gate\u{200b}.example:22", "audit_retention_days": 40 }),
                ADDRESS_RULE,
            ),
            (
                json!({ "public_address": "gate.example:22", "audit_retention_days": 1 }),
                RETENTION_RULE,
            ),
        ] {
            let result = put(&db, change.clone()).await;
            assert!(
                matches!(result, Err(ApiError::InvalidRequest(text)) if text == rule),
                "{change}"
            );
        }
        for wrong in [
            json!({ "public_adress": null }),
            json!({ "audit_retention_days": 30.5 }),
            json!({ "audit_retention_days": null }),
            json!({ "usage_retention_days": null }),
        ] {
            assert!(
                serde_json::from_value::<SettingsUpdate>(wrong.clone()).is_err(),
                "{wrong}"
            );
        }
        assert_eq!(audit(&db).await, [""; 0]);
        let settings = get(&db, NOW, None).await.expect("valid");
        assert_eq!(settings["public_address"], Value::Null);
        assert_eq!(settings["audit_retention_days"], 365);
    }

    #[tokio::test]
    async fn a_preview_counts_what_the_next_purge_would_remove() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let days_ago = |days: i64| (NOW - SignedDuration::from_hours(24 * days)).as_millisecond();
        add_entries(&db, [40, 31, 30, 29, 1].map(days_ago)).await;
        add_requests(&db, [90, 50, 1].map(days_ago)).await;
        write(&db, |t| Ok(set_last_purge(t, NOW)?))
            .await
            .expect("stored");
        let periods = |audit_retention_days, usage_retention_days| {
            Some(Periods {
                audit_retention_days,
                usage_retention_days,
            })
        };
        // The next purge is due in a day, when one more entry is over 30 days old. The export has
        // written nothing yet, but may have by then.
        let preview = get(&db, NOW, periods(30, 60)).await.expect("valid");
        assert_eq!(preview["audit_retention_days"], 30);
        assert_eq!(preview["audit_next_purge"], 3);
        assert_eq!(preview["usage_next_purge"], 1);
        for wrong in [periods(29, 60), periods(30, 3651)] {
            let result = get(&db, NOW, wrong).await;
            assert!(matches!(
                result,
                Err(ApiError::InvalidRequest(RETENTION_RULE))
            ));
        }
        let stored = get(&db, NOW, None).await.expect("valid");
        assert_eq!(stored["audit_retention_days"], 365);
        assert_eq!(stored["audit_next_purge"], 0);
    }

    #[tokio::test]
    async fn a_purge_is_due_a_day_after_the_last() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let next = |now| db.read(move |conn| next_purge(conn, now));
        assert_eq!(next(NOW).await, Ok(NOW), "never purged");
        write(&db, |t| Ok(set_last_purge(t, NOW)?))
            .await
            .expect("stored");
        let hour = SignedDuration::from_hours(1);
        assert_eq!(next(NOW + hour).await, Ok(NOW + DAY));
        assert_eq!(
            next(NOW + DAY + hour).await,
            Ok(NOW + DAY + hour),
            "overdue"
        );
        assert_eq!(next(NOW - hour).await, Ok(NOW - hour), "clock set back");
    }
}
