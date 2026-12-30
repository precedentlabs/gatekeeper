//! Settings that an admin changes in the web UI, and when retention last ran.
//!
//! The public address is one of the service alone and wins over the one in `gatekeeper.toml`; the
//! period of request records and the warning level of monthly limits are of a tenant alone.

use std::{fmt::Display, ops::RangeInclusive};

use jiff::{SignedDuration, Timestamp};
use rusqlite::{Connection, OptionalExtension as _, Transaction, params, types::Type};
use serde::{Deserialize, Deserializer, Serialize, de::DeserializeOwned};

use super::{Change, audit::Stream};
use crate::{
    audit::{Actor, Kind, Severity, to_json},
    config::{ADDRESS_RULE, Config, PublicAddress},
    error::ApiError,
    realm::Realm,
};

const PUBLIC_ADDRESS: &str = "public_address";
const AUDIT_RETENTION_DAYS: &str = "audit_retention_days";
const USAGE_RETENTION_DAYS: &str = "usage_retention_days";
const WARN_PERCENT: &str = "warn_percent";
/// Unix milliseconds.
const LAST_PURGE: &str = "last_purge";

const DEFAULT_RETENTION_DAYS: i64 = 365;
const RETENTION_DAYS: RangeInclusive<i64> = 30..=3650;
const RETENTION_RULE: &str = "A retention period is a whole number of days from 30 to 3650.";
pub const DEFAULT_WARN_PERCENT: u8 = 80;
const WARN_PERCENTS: RangeInclusive<u8> = 1..=99;
const WARN_RULE: &str = "A warning level is a whole number from 1 to 99.";
const OTHER_REALM: &str = "The public address is a setting of the service, the period of request \
                           records and the warning level are settings of an organization.";
const PREVIEW_RULE: &str = "A preview needs every period that is a setting here.";

pub const DAY: SignedDuration = SignedDuration::from_hours(24);

/// For how many days entries are kept.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
pub struct Periods {
    pub audit_retention_days: i64,
    /// The service has no request records, so it always has the default here.
    pub usage_retention_days: i64,
}

/// Other periods than the stored ones, to see what they would remove.
#[derive(Debug, Default, Clone, Copy, Deserialize)]
pub struct Preview {
    pub audit_retention_days: Option<i64>,
    pub usage_retention_days: Option<i64>,
}

/// What an admin can change.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct Stored {
    /// `None` for the config file's value, and always in a tenant.
    public_address: Option<PublicAddress>,
    #[serde(flatten)]
    periods: Periods,
    /// The service has no policies, so it always has the default here.
    warn_percent: u8,
}

/// `*_next_purge` is how many entries the next purge removes; fewer when it finds the export behind.
#[derive(Debug, Serialize)]
#[serde(untagged)]
pub enum Settings {
    Service {
        public_address: Option<PublicAddress>,
        config_public_address: PublicAddress,
        audit_retention_days: i64,
        audit_next_purge: i64,
    },
    Tenant {
        #[serde(flatten)]
        periods: Periods,
        warn_percent: u8,
        audit_next_purge: i64,
        usage_next_purge: i64,
    },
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
    #[serde(deserialize_with = "not_null")]
    pub warn_percent: Option<i64>,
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

/// The settings of the realm, with what the next purge removes. `preview` shows other periods than
/// the stored ones, without saving them.
pub fn read(
    conn: &Connection,
    realm: Realm,
    config: &Config,
    now: Timestamp,
    preview: Preview,
) -> Result<Settings, ApiError> {
    let Stored {
        public_address,
        periods: stored,
        warn_percent,
    } = Stored::read(conn)?;
    let Preview {
        audit_retention_days,
        usage_retention_days,
    } = preview;
    let periods = match (realm, audit_retention_days, usage_retention_days) {
        (_, None, None) => stored,
        (Realm::Service, Some(audit_retention_days), None) => Periods {
            audit_retention_days,
            ..stored
        },
        (Realm::Tenant(_), Some(audit_retention_days), Some(usage_retention_days)) => Periods {
            audit_retention_days,
            usage_retention_days,
        },
        _ => return Err(ApiError::InvalidRequest(PREVIEW_RULE)),
    };
    if !periods.is_valid() {
        return Err(ApiError::InvalidRequest(RETENTION_RULE));
    }
    let next_purge = next_purge(conn, now)?;
    let count =
        |stream: Stream| stream.count_expired(conn, next_purge, periods.before(stream, next_purge));
    let audit_next_purge = count(Stream::Audit)?;
    Ok(match realm {
        Realm::Service => Settings::Service {
            public_address,
            config_public_address: config.public_address.clone(),
            audit_retention_days: periods.audit_retention_days,
            audit_next_purge,
        },
        Realm::Tenant(_) => Settings::Tenant {
            periods,
            warn_percent,
            audit_next_purge,
            usage_next_purge: count(Stream::Usage)?,
        },
    })
}

pub fn update(
    transaction: &Transaction<'_>,
    now: Timestamp,
    actor: Actor<'_>,
    realm: Realm,
    update: &SettingsUpdate,
) -> Result<(), ApiError> {
    let is_of_realm = match realm {
        Realm::Service => update.usage_retention_days.is_none() && update.warn_percent.is_none(),
        Realm::Tenant(_) => matches!(update.public_address, AddressUpdate::Keep),
    };
    if !is_of_realm {
        return Err(ApiError::InvalidRequest(OTHER_REALM));
    }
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
    if let Some(percent) = update.warn_percent {
        new.warn_percent = valid_warn_percent(percent)?;
        set(transaction, WARN_PERCENT, &percent)?;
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

pub(super) fn valid_warn_percent(percent: impl TryInto<u8>) -> Result<u8, ApiError> {
    let percent = percent.try_into().ok();
    let valid = percent.filter(|percent| WARN_PERCENTS.contains(percent));
    valid.ok_or(ApiError::InvalidRequest(WARN_RULE))
}

/// From how many percent of a policy's monthly limit on to warn.
pub fn warn_percent(conn: &Connection) -> rusqlite::Result<u8> {
    let percent = get(conn, WARN_PERCENT)?.unwrap_or(DEFAULT_WARN_PERCENT);
    if WARN_PERCENTS.contains(&percent) {
        Ok(percent)
    } else {
        Err(invalid(WARN_PERCENT, WARN_RULE))
    }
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
            warn_percent: warn_percent(conn)?,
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

    const TENANT: Realm = Realm::Tenant(1);

    fn config() -> Config {
        Config::new("10.20.0.5:2222".parse().expect("valid"))
    }

    async fn put(db: &Db, realm: Realm, change: Value) -> Result<(), ApiError> {
        let change: SettingsUpdate = serde_json::from_value(change).expect("an update");
        write(db, move |t| update(t, NOW, ADMIN, realm, &change)).await
    }

    async fn get(db: &Db, realm: Realm, preview: Preview) -> Result<Value, ApiError> {
        let settings = db.read(move |conn| read(conn, realm, &config(), NOW, preview));
        Ok(serde_json::to_value(settings.await?).expect("serialises"))
    }

    #[tokio::test]
    async fn settings_have_the_shape_that_the_web_ui_expects() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let year = NOW - SignedDuration::from_hours(24 * 365);
        add_entries(&db, (-37..5).map(move |n| year.as_millisecond() + n)).await;
        add_requests(&db, (-214..5).map(move |n| year.as_millisecond() + n)).await;
        put(
            &db,
            Realm::Service,
            json!({ "public_address": "gate.example.com:2222" }),
        )
        .await
        .expect("valid");
        for (realm, golden) in [
            (
                TENANT,
                include_str!("../../../../ui/shared/fixtures/settings.json"),
            ),
            (
                Realm::Service,
                include_str!("../../../../ui/shared/fixtures/service_settings.json"),
            ),
        ] {
            let golden: Value = serde_json::from_str(golden).expect("JSON");
            let shown = get(&db, realm, Preview::default()).await.expect("valid");
            assert_eq!(shown, golden, "{realm:?}");
        }
    }

    #[tokio::test]
    async fn an_update_changes_and_audits_only_what_it_carries() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        for (realm, change) in [
            (TENANT, json!({ "audit_retention_days": 400 })),
            (TENANT, json!({ "audit_retention_days": 400 })),
            (
                TENANT,
                json!({ "audit_retention_days": 30, "usage_retention_days": 3650 }),
            ),
            (
                Realm::Service,
                json!({ "public_address": "[2001:db8::1]:22" }),
            ),
            (TENANT, json!({ "usage_retention_days": 3649 })),
            (TENANT, json!({})),
            (TENANT, json!({ "warn_percent": 1 })),
            (TENANT, json!({ "warn_percent": 99 })),
            (Realm::Service, json!({ "public_address": null })),
            (Realm::Service, json!({ "public_address": null })),
        ] {
            put(&db, realm, change).await.expect("valid");
        }
        assert_eq!(
            audit(&db).await,
            [
                r#"info admin.changed root {"new":{"audit_retention_days":400},"object":"setting","old":{"audit_retention_days":365}}"#,
                r#"warning admin.changed root {"new":{"audit_retention_days":30,"usage_retention_days":3650},"object":"setting","old":{"audit_retention_days":400,"usage_retention_days":365}}"#,
                r#"warning admin.changed root {"new":{"public_address":"[2001:db8::1]:22"},"object":"setting","old":{"public_address":null}}"#,
                r#"warning admin.changed root {"new":{"usage_retention_days":3649},"object":"setting","old":{"usage_retention_days":3650}}"#,
                r#"info admin.changed root {"new":{"warn_percent":1},"object":"setting","old":{"warn_percent":80}}"#,
                r#"info admin.changed root {"new":{"warn_percent":99},"object":"setting","old":{"warn_percent":1}}"#,
                r#"warning admin.changed root {"new":{"public_address":null},"object":"setting","old":{"public_address":"[2001:db8::1]:22"}}"#,
            ]
        );
        let settings = async |realm| get(&db, realm, Preview::default()).await.expect("valid");
        let of_service = settings(Realm::Service).await;
        assert_eq!(of_service["public_address"], Value::Null);
        assert_eq!(of_service["config_public_address"], "10.20.0.5:2222");
        assert_eq!(of_service["audit_retention_days"], 30);
        assert_eq!(settings(TENANT).await["usage_retention_days"], 3649);
        assert_eq!(db.read(warn_percent).await, Ok(99));
    }

    #[tokio::test]
    async fn invalid_values_change_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let db = open(&dir);
        let service = Realm::Service;
        for (realm, change, rule) in [
            (
                TENANT,
                json!({ "audit_retention_days": 29 }),
                RETENTION_RULE,
            ),
            (
                TENANT,
                json!({ "audit_retention_days": 3651 }),
                RETENTION_RULE,
            ),
            (
                TENANT,
                json!({ "usage_retention_days": -1 }),
                RETENTION_RULE,
            ),
            (
                TENANT,
                json!({ "usage_retention_days": i64::MAX }),
                RETENTION_RULE,
            ),
            (
                service,
                json!({ "public_address": "gate.example" }),
                ADDRESS_RULE,
            ),
            (
                service,
                json!({ "public_address": "gate\u{200b}.example:22", "audit_retention_days": 40 }),
                ADDRESS_RULE,
            ),
            (
                service,
                json!({ "public_address": "gate.example:22", "audit_retention_days": 1 }),
                RETENTION_RULE,
            ),
            (TENANT, json!({ "warn_percent": 0 }), WARN_RULE),
            (TENANT, json!({ "warn_percent": 100 }), WARN_RULE),
            (TENANT, json!({ "warn_percent": 336 }), WARN_RULE),
            (service, json!({ "usage_retention_days": 40 }), OTHER_REALM),
            (service, json!({ "warn_percent": 50 }), OTHER_REALM),
            (
                TENANT,
                json!({ "public_address": "gate.example:22", "audit_retention_days": 40 }),
                OTHER_REALM,
            ),
            (TENANT, json!({ "public_address": null }), OTHER_REALM),
        ] {
            let result = put(&db, realm, change.clone()).await;
            assert!(
                matches!(result, Err(ApiError::InvalidRequest(text)) if text == rule),
                "{realm:?} {change}"
            );
        }
        for wrong in [
            json!({ "public_adress": null }),
            json!({ "audit_retention_days": 30.5 }),
            json!({ "audit_retention_days": null }),
            json!({ "usage_retention_days": null }),
            json!({ "warn_percent": null }),
        ] {
            assert!(
                serde_json::from_value::<SettingsUpdate>(wrong.clone()).is_err(),
                "{wrong}"
            );
        }
        assert_eq!(audit(&db).await, [""; 0]);
        let settings = get(&db, service, Preview::default()).await.expect("valid");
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
        let periods = |audit_retention_days, usage_retention_days| Preview {
            audit_retention_days,
            usage_retention_days,
        };
        // The next purge is due in a day, when one more entry is over 30 days old. The export has
        // written nothing yet, but may have by then.
        let both = periods(Some(30), Some(60));
        let preview = get(&db, TENANT, both).await.expect("valid");
        assert_eq!(preview["audit_retention_days"], 30);
        assert_eq!(preview["audit_next_purge"], 3);
        assert_eq!(preview["usage_next_purge"], 1);
        // The service keeps one period, a tenant both.
        let service = Realm::Service;
        let one = periods(Some(30), None);
        let preview = get(&db, service, one).await.expect("valid");
        assert_eq!(preview["audit_next_purge"], 3);
        for (realm, wrong, rule) in [
            (TENANT, periods(Some(29), Some(60)), RETENTION_RULE),
            (TENANT, periods(Some(30), Some(3651)), RETENTION_RULE),
            (service, periods(Some(29), None), RETENTION_RULE),
            (TENANT, one, PREVIEW_RULE),
            (service, both, PREVIEW_RULE),
        ] {
            let result = get(&db, realm, wrong).await;
            assert!(
                matches!(result, Err(ApiError::InvalidRequest(text)) if text == rule),
                "{realm:?} {wrong:?}"
            );
        }
        let stored = get(&db, TENANT, Preview::default()).await.expect("valid");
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
