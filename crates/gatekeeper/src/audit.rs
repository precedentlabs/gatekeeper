//! The security audit log: who came in, from where, what was refused and who changed the rules.
//!
//! Metadata only: no prompt or response text, API key, invite code or passphrase may reach an
//! event. Entries form a hash chain (`chain`), repeated refusals are counted (`flood`).

mod chain;
mod flood;

use std::{borrow::Cow, net::IpAddr, sync::Arc};

use gk_proto::display;
use jiff::Timestamp;
use parking_lot::Mutex;
use rusqlite::{Row, Transaction};
use serde::{Serialize, Serializer, ser::Error as _};
use serde_json::{Map, Value, value::RawValue};

pub use self::chain::{Broken, Expired, remove_start, verify};
use self::flood::{Flood, Source};
use crate::db::Db;

/// The key in [`Event::detail`] that says why something was refused. Repeated refusals are counted
/// per kind, IP (IPv6: /64), user and this value.
pub const REASON: &str = "reason";

/// Longest text of an entry, in characters.
const MAX_TEXT: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Kind {
    LoginAccepted,
    LoginRefused,
    LoginBurst,
    LoginPreauthDropped,
    ConnectionClosed,
    TunnelRefused,
    InviteCreated,
    InviteUsed,
    InviteRefused,
    GuardBlocked,
    AdminDenied,
    AdminChanged,
    TokenChanged,
    AccessRefused,
    AuditPurged,
    AdminOpened,
    LimitWarning,
    LimitUsedUp,
}

impl Kind {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LoginAccepted => "login.accepted",
            Self::LoginRefused => "login.refused",
            Self::LoginBurst => "login.burst",
            Self::LoginPreauthDropped => "login.preauth_dropped",
            Self::ConnectionClosed => "connection.closed",
            Self::TunnelRefused => "tunnel.refused",
            Self::InviteCreated => "invite.created",
            Self::InviteUsed => "invite.used",
            Self::InviteRefused => "invite.refused",
            Self::GuardBlocked => "guard.blocked",
            Self::AdminDenied => "admin.denied",
            Self::AdminChanged => "admin.changed",
            Self::TokenChanged => "token.changed",
            Self::AccessRefused => "access.refused",
            Self::AuditPurged => "audit.purged",
            Self::AdminOpened => "admin.opened",
            Self::LimitWarning => "limit.warning",
            Self::LimitUsedUp => "limit.used_up",
        }
    }

    /// Whether anyone can cause it at will, so that repeats are counted instead of written.
    const fn is_refusal(self) -> bool {
        matches!(
            self,
            Self::LoginRefused
                | Self::LoginPreauthDropped
                | Self::TunnelRefused
                | Self::InviteRefused
                | Self::GuardBlocked
                | Self::AdminDenied
                | Self::AccessRefused
        )
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Severity {
    Info,
    Warning,
}

impl Severity {
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Info => "info",
            Self::Warning => "warning",
        }
    }
}

/// Something worth an entry. Text may come from a client: it is cut and escaped here.
pub struct Event<'a> {
    pub kind: Kind,
    pub severity: Severity,
    pub actor: Actor<'a>,
    /// What it was done to.
    pub target: Option<Cow<'a, str>>,
    /// Built by the server, never parsed from client data.
    pub detail: Map<String, Value>,
}

/// Who did it, as far as known.
#[derive(Clone, Copy, Default)]
pub struct Actor<'a> {
    pub user_id: Option<i64>,
    pub username: Option<&'a str>,
    pub key_fingerprint: Option<&'a str>,
    pub conn_id: Option<u64>,
    pub ip: Option<IpAddr>,
}

/// An entry as stored, without its hash. Its JSON is the canonical form that the hash covers:
/// fields in this order, no white space, `detail` exactly as stored.
#[derive(Debug, Serialize)]
pub struct Record {
    pub id: i64,
    /// Unix milliseconds.
    pub ts: i64,
    pub severity: Cow<'static, str>,
    pub kind: Cow<'static, str>,
    pub user_id: Option<i64>,
    pub username: Option<String>,
    pub key_fingerprint: Option<String>,
    pub conn_id: Option<i64>,
    pub ip: Option<String>,
    pub target: Option<String>,
    /// JSON.
    #[serde(serialize_with = "as_json")]
    pub detail: String,
    /// How many events the entry stands for.
    pub count: i64,
}

impl Record {
    /// The columns that [`Record::from_row`] reads, in order.
    pub const COLUMNS: &str = "id, ts, severity, kind, user_id, username, key_fingerprint, \
                               conn_id, ip, target, detail, count";

    pub fn from_row(row: &Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            ts: row.get(1)?,
            severity: Cow::Owned(row.get(2)?),
            kind: Cow::Owned(row.get(3)?),
            user_id: row.get(4)?,
            username: row.get(5)?,
            key_fingerprint: row.get(6)?,
            conn_id: row.get(7)?,
            ip: row.get(8)?,
            target: row.get(9)?,
            detail: row.get(10)?,
            count: row.get(11)?,
        })
    }

    /// `count` events like `event`, written at `now`. The chain sets the id.
    fn new(now: Timestamp, event: &Event<'_>, count: i64) -> Self {
        let Actor {
            user_id,
            username,
            key_fingerprint,
            conn_id,
            ip,
        } = event.actor;
        let detail = event.detail.iter();
        let detail: Value = detail
            .map(|(key, value)| (key.as_str(), clean_value(value)))
            .collect();
        Self {
            id: 0,
            ts: now.as_millisecond(),
            severity: Cow::Borrowed(event.severity.as_str()),
            kind: Cow::Borrowed(event.kind.as_str()),
            user_id,
            username: username.map(clean),
            key_fingerprint: key_fingerprint.map(clean),
            conn_id: conn_id.and_then(|id| i64::try_from(id).ok()),
            ip: ip.map(|ip| ip.to_string()),
            target: event.target.as_deref().map(clean),
            detail: detail.to_string(),
            count,
        }
    }
}

/// Appends an entry inside the caller's transaction: a change and its entry are stored together or
/// not at all. Returns the id of the entry.
pub fn append(
    transaction: &Transaction<'_>,
    now: Timestamp,
    event: &Event<'_>,
) -> rusqlite::Result<i64> {
    chain::append(transaction, Record::new(now, event, 1))
}

/// Records events that are not changes, without delaying the caller.
pub struct Audit {
    db: Arc<Db>,
    flood: Mutex<Flood>,
}

impl Audit {
    pub fn new(db: Arc<Db>) -> Self {
        Self {
            db,
            flood: Mutex::default(),
        }
    }

    /// Queues an entry for `event`. A refusal that repeats within 60 s is only counted; the count
    /// becomes one entry when the 60 s are over.
    pub fn note(&self, event: &Event<'_>) {
        self.note_at(Timestamp::now(), event);
    }

    /// Queues the counts whose 60 s are over. [`Audit::note`] does this too, so calling it now and
    /// then only matters when nothing else happens.
    pub fn write_due(&self) {
        self.write_due_at(Timestamp::now());
    }

    /// Queues every open count. Call at shutdown, before the database is closed.
    pub fn flush(&self) {
        let counts = self.flood.lock().take_all(Timestamp::now());
        self.write(counts);
    }

    fn note_at(&self, now: Timestamp, event: &Event<'_>) {
        let source = event.kind.is_refusal().then(|| Source::of(event));
        let mut flood = self.flood.lock();
        let mut records = flood.take_due(now);
        let is_written = source.is_none_or(|source| flood.is_first(source, event.actor.ip, now));
        drop(flood);
        if is_written {
            records.push(Record::new(now, event, 1));
        }
        self.write(records);
    }

    fn write_due_at(&self, now: Timestamp) {
        let counts = self.flood.lock().take_due(now);
        self.write(counts);
    }

    fn write(&self, records: Vec<Record>) {
        if records.is_empty() {
            return;
        }
        self.db.write_detached("audit", move |transaction| {
            for record in records {
                chain::append(transaction, record)?;
            }
            Ok(())
        });
    }
}

/// Cuts to [`MAX_TEXT`] characters and escapes those that are unsafe to display. Apply once: the
/// escaped text may be longer.
pub fn clean(text: &str) -> String {
    let text = cut(text);
    let mut clean = String::with_capacity(text.len());
    for c in text.chars() {
        if display::is_unsafe(c) {
            clean.extend(c.escape_default());
        } else {
            clean.push(c);
        }
    }
    clean
}

fn cut(text: &str) -> &str {
    let end = text.char_indices().nth(MAX_TEXT);
    end.map_or(text, |(end, _)| &text[..end])
}

fn clean_value(value: &Value) -> Value {
    match value {
        Value::String(text) => Value::String(clean(text)),
        Value::Array(values) => values.iter().map(clean_value).collect(),
        Value::Object(fields) => fields
            .iter()
            .map(|(key, value)| (key.as_str(), clean_value(value)))
            .collect(),
        Value::Null | Value::Bool(_) | Value::Number(_) => value.clone(),
    }
}

/// `value` as JSON, for a column or a hash.
pub fn to_json(value: &impl Serialize) -> rusqlite::Result<String> {
    serde_json::to_string(value)
        .map_err(|error| rusqlite::Error::ToSqlConversionFailure(error.into()))
}

fn as_json<S: Serializer>(detail: &str, serializer: S) -> Result<S::Ok, S::Error> {
    let raw: &RawValue = serde_json::from_str(detail).map_err(S::Error::custom)?;
    // `RawValue` drops white space around the value, which the hash would then not cover.
    if raw.get().len() != detail.len() {
        return Err(S::Error::custom("white space around the JSON"));
    }
    // It could end the line of an export and start a forged one. `Record::new` escapes them.
    if detail.contains(char::is_control) {
        return Err(S::Error::custom("a control character in the JSON"));
    }
    raw.serialize(serializer)
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use jiff::ToSpan as _;
    use rusqlite::Connection;

    use super::*;
    use crate::db::Schema;

    const NOW: Timestamp = Timestamp::constant(1_800_000_000, 0);

    fn detail(reason: &str) -> Map<String, Value> {
        Map::from_iter([(REASON.to_owned(), reason.into())])
    }

    fn refusal(kind: Kind, ip: IpAddr) -> Event<'static> {
        Event {
            kind,
            severity: Severity::Warning,
            actor: Actor {
                username: Some("alice"),
                ip: Some(ip),
                ..Actor::default()
            },
            target: None,
            detail: detail("unknown_key"),
        }
    }

    fn change(target: &str) -> Event<'_> {
        Event {
            kind: Kind::AdminChanged,
            severity: Severity::Info,
            actor: Actor {
                user_id: Some(1),
                username: Some("root"),
                key_fingerprint: Some("SHA512:x"),
                conn_id: Some(7),
                ip: Some([192, 0, 2, 1].into()),
            },
            target: Some(target.into()),
            detail: Map::from_iter([("new".to_owned(), 5.into())]),
        }
    }

    fn open(dir: &Path) -> (Arc<Db>, Connection) {
        let path = dir.join("db");
        Db::create(&path, Schema::Tenant, |_| Ok(())).expect("a new file");
        let db = Arc::new(Db::open(&path).expect("opens"));
        (db, Connection::open(path).expect("opens beside it"))
    }

    fn append_changes(conn: &mut Connection, count: i64) {
        let transaction = conn.transaction().expect("begins");
        for id in 1..=count {
            let appended = append(&transaction, NOW, &change("policy")).expect("appends");
            assert_eq!(appended, id);
        }
        transaction.commit().expect("commits");
    }

    fn records(conn: &Connection) -> Vec<Record> {
        conn.prepare(&format!(
            "SELECT {} FROM audit_event ORDER BY id",
            Record::COLUMNS
        ))
        .expect("a valid query")
        .query_map([], Record::from_row)
        .expect("runs")
        .collect::<rusqlite::Result<_>>()
        .expect("valid rows")
    }

    /// Runs `note` against a new log and returns what was written, after checking the chain.
    fn written(note: impl FnOnce(&Audit)) -> Vec<Record> {
        let dir = tempfile::tempdir().expect("temp dir");
        let (db, conn) = open(dir.path());
        let audit = Audit::new(db);
        note(&audit);
        drop(audit); // ends the writer, which runs everything queued
        let records = records(&conn);
        let checked = verify(&conn).expect("readable").expect("an intact chain");
        assert_eq!(usize::try_from(checked), Ok(records.len()));
        records
    }

    #[test]
    fn an_entry_is_hashed_as_documented() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (_db, mut conn) = open(dir.path());
        append_changes(&mut conn, 2);
        let json = serde_json::to_string(&records(&conn)[1]).expect("serialises");
        assert_eq!(
            json,
            concat!(
                r#"{"id":2,"ts":1800000000000,"severity":"info","kind":"admin.changed","user_id":1,"#,
                r#""username":"root","key_fingerprint":"SHA512:x","conn_id":7,"ip":"192.0.2.1","#,
                r#""target":"policy","detail":{"new":5},"count":1}"#
            )
        );
        let hash = |id: i64| -> String {
            conn.query_row("SELECT hash FROM audit_event WHERE id = ?1", [id], |row| {
                row.get(0)
            })
            .expect("the entry exists")
        };
        // printf '%s' '<the JSON of entry 1>' | sha384sum, then printf '%s%s' '<that>' '<entry 2>'
        assert_eq!(
            hash(1),
            "c960a97cd8955e29c9292d292d1aefca6b08337c1c98888a8607c69203a586643262c7de3be60ba31fb0f63ffb625cd5"
        );
        assert_eq!(
            hash(2),
            "5eb55071534d2de096bafe0629471fd6da1d8c5ff75e471e282fe777c8b6cd0d806e06ba5d045f3e244aaf45c9f0f41c"
        );
    }

    #[test]
    fn verify_names_the_first_broken_entry() {
        let swap = "UPDATE audit_event SET id = -3 WHERE id = 3;
                    UPDATE audit_event SET id = 3 WHERE id = 5;
                    UPDATE audit_event SET id = 5 WHERE id = -3";
        let moved_anchor =
            "UPDATE audit_anchor SET (id, hash) = (SELECT id, hash FROM audit_event WHERE id = 2);
             DELETE FROM audit_event WHERE id <= 2";
        for (case, tampering, expected) in [
            ("untouched", "", Ok(6)),
            (
                "edited text",
                "UPDATE audit_event SET username = 'eve' WHERE id = 3",
                Err(Broken::Entry(3)),
            ),
            (
                "edited detail",
                "UPDATE audit_event SET detail = '{\"new\":6}' WHERE id = 3",
                Err(Broken::Entry(3)),
            ),
            (
                "detail is not JSON",
                "UPDATE audit_event SET detail = '{' WHERE id = 3",
                Err(Broken::Entry(3)),
            ),
            (
                "padded detail",
                "UPDATE audit_event SET detail = ' ' || detail || char(10) WHERE id = 3",
                Err(Broken::Entry(3)),
            ),
            (
                "line feed in detail",
                "UPDATE audit_event SET detail = replace(detail, ':', ':' || char(10)) WHERE id = 3",
                Err(Broken::Entry(3)),
            ),
            (
                "edited hash",
                "UPDATE audit_event SET hash = 'x' WHERE id = 3",
                Err(Broken::Entry(3)),
            ),
            (
                "hash is not UTF-8",
                "UPDATE audit_event SET hash = CAST(x'ff' AS TEXT) WHERE id = 3",
                Err(Broken::Entry(3)),
            ),
            (
                "deleted in the middle",
                "DELETE FROM audit_event WHERE id = 3",
                Err(Broken::Entry(4)),
            ),
            ("swapped", swap, Err(Broken::Entry(3))),
            (
                "oldest deleted",
                "DELETE FROM audit_event WHERE id <= 2",
                Err(Broken::Entry(3)),
            ),
            (
                "oldest removed as if by retention",
                moved_anchor,
                Err(Broken::Anchor(2)),
            ),
        ] {
            let dir = tempfile::tempdir().expect("temp dir");
            let (_db, mut conn) = open(dir.path());
            append_changes(&mut conn, 6);
            conn.execute_batch(tampering).expect(case);
            let result = verify(&conn).expect(case);
            assert_eq!(result, expected, "{case}");
        }
    }

    #[tokio::test]
    async fn a_rolled_back_change_leaves_no_entry() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (db, conn) = open(dir.path());
        db.write(|transaction| -> anyhow::Result<()> {
            append(transaction, NOW, &change("policy"))?;
            anyhow::bail!("refused")
        })
        .await
        .expect_err("refused");
        assert!(records(&conn).is_empty());
    }

    #[test]
    fn repeated_refusals_are_counted() {
        let counts = |records: &[Record]| -> Vec<i64> { records.iter().map(|r| r.count).collect() };
        let event = refusal(Kind::LoginRefused, [192, 0, 2, 1].into());
        let records = written(|audit| {
            for n in 0..5000 {
                audit.note_at(NOW + (n * 10).milliseconds(), &event); // within 50 s
            }
            audit.write_due_at(NOW + 59.seconds()); // too early
            audit.note_at(NOW + 60.seconds(), &event); // writes the count itself
            audit.note_at(NOW + 61.seconds(), &event);
            audit.write_due_at(NOW + 120.seconds());
            audit.note_at(NOW + 121.seconds(), &event);
            audit.note_at(NOW + 122.seconds(), &event);
            audit.note_at(NOW + 123.seconds(), &event);
            audit.flush();
        });
        assert_eq!(counts(&records), [1, 4999, 1, 1, 1, 2]);
        assert_eq!(records[1].ts, (NOW + 60.seconds()).as_millisecond());
        assert_eq!(records[1].username.as_deref(), Some("alice"));
        assert_eq!(records[1].ip.as_deref(), Some("192.0.2.1"));
        assert_eq!(
            records[1].detail,
            r#"{"reason":"unknown_key","since":1800000000000}"#
        );
    }

    #[test]
    fn a_clock_set_back_does_not_mute_refusals() {
        let [alice, bob] = [1, 2].map(|n| refusal(Kind::LoginRefused, [192, 0, 2, n].into()));
        let records = written(|audit| {
            audit.note_at(NOW, &alice);
            audit.note_at(NOW - 1.second(), &alice); // still the same 60 s
            audit.note_at(NOW - 2.seconds(), &alice);
            for minute in 0..3 {
                let now = NOW - 1.hour() + minute.minutes();
                audit.note_at(now, &alice);
                audit.note_at(now, &bob);
            }
        });
        let counts: Vec<_> = records.iter().map(|record| record.count).collect();
        assert_eq!(counts, [1, 2, 1, 1, 1, 1, 1, 1]);
    }

    #[test]
    fn only_equal_refusals_are_counted_together() {
        let ip = |last| IpAddr::from([192, 0, 2, last]);
        let ipv6 = |ip: &str| ip.parse().expect("an IP");
        let mut other_reason = refusal(Kind::LoginRefused, ip(1));
        other_reason.detail = detail("user_disabled");
        let mut other_user = refusal(Kind::LoginRefused, ip(1));
        other_user.actor.username = Some("bob");
        let events = [
            refusal(Kind::LoginRefused, ip(1)),
            refusal(Kind::LoginRefused, ip(2)),
            refusal(Kind::TunnelRefused, ip(1)),
            other_reason,
            other_user,
            refusal(Kind::LoginRefused, ipv6("2001:db8:0:1::1")),
            refusal(Kind::LoginRefused, ipv6("2001:db8::1")),
        ];
        let same_network = refusal(Kind::LoginRefused, ipv6("2001:db8::2"));
        let records = written(|audit| {
            for event in events.iter().chain([&same_network]) {
                audit.note_at(NOW, event);
            }
            audit.flush();
        });
        let ips: Vec<_> = records.iter().map(|r| r.ip.as_deref()).collect();
        assert_eq!(ips.len(), events.len() + 1);
        assert_eq!(ips[events.len() - 1..], [Some("2001:db8::1"); 2]);
    }

    #[test]
    fn only_refusals_are_counted() {
        for (kind, entries) in [
            (Kind::LoginAccepted, 3),
            (Kind::LoginRefused, 1),
            (Kind::LoginBurst, 3),
            (Kind::LoginPreauthDropped, 1),
            (Kind::ConnectionClosed, 3),
            (Kind::TunnelRefused, 1),
            (Kind::InviteCreated, 3),
            (Kind::InviteUsed, 3),
            (Kind::InviteRefused, 1),
            (Kind::GuardBlocked, 1),
            (Kind::AdminDenied, 1),
            (Kind::AdminChanged, 3),
            (Kind::TokenChanged, 3),
            (Kind::AccessRefused, 1),
            (Kind::AuditPurged, 3),
            (Kind::AdminOpened, 3),
            (Kind::LimitWarning, 3),
            (Kind::LimitUsedUp, 3),
        ] {
            let event = refusal(kind, [192, 0, 2, 1].into());
            let records = written(|audit| (0..3).for_each(|_| audit.note_at(NOW, &event)));
            assert_eq!(records.len(), entries, "{kind:?}");
        }
    }

    #[test]
    fn the_table_of_counts_is_bounded_and_loses_nothing() {
        let is_first = |flood: &mut Flood, kind, n: u32| {
            let ip = IpAddr::from(n.to_be_bytes());
            flood.is_first(Source::of(&refusal(kind, ip)), Some(ip), NOW)
        };
        let mut flood = Flood::default();
        let first = (0..20_000).filter(|&n| is_first(&mut flood, Kind::LoginRefused, n));
        assert_eq!(first.count(), 10_000);
        assert!(!is_first(&mut flood, Kind::GuardBlocked, 1));
        assert!(
            !is_first(&mut flood, Kind::LoginRefused, 1),
            "still counted on its own"
        );
        assert_eq!(
            flood.sources(),
            10_002,
            "one shared count for each kind on top"
        );

        let records = flood.take_all(NOW);
        assert_eq!(
            records[1].detail,
            r#"{"reason":"too_many_sources","since":1800000000000}"#
        );
        let counts: Vec<_> = records
            .into_iter()
            .map(|record| (record.kind, record.ip, record.count))
            .collect();
        let entry = |kind: Kind, ip: Option<&str>, count| {
            (Cow::from(kind.as_str()), ip.map(str::to_owned), count)
        };
        assert_eq!(
            counts,
            [
                entry(Kind::LoginRefused, Some("0.0.0.1"), 1),
                entry(Kind::LoginRefused, None, 10_000),
                entry(Kind::GuardBlocked, None, 1),
            ]
        );
        assert_eq!(flood.sources(), 0);
    }

    #[test]
    fn text_is_cut_and_escaped_once() {
        let long = "\u{e9}".repeat(10_000);
        let control = "\n".repeat(10_000);
        let mut event = refusal(Kind::AdminChanged, [192, 0, 2, 1].into());
        event.actor.username = Some(&control);
        event.target = Some("a\r\n\u{1b}[31m\u{202e}\u{61c}\u{200b}\u{feff}b".into());
        event.detail = Map::from_iter([("new".to_owned(), Value::from(vec![long.as_str()]))]);
        let records = written(|audit| audit.note_at(NOW, &event));
        assert_eq!(records[0].username, Some(r"\n".repeat(200)));
        assert_eq!(
            records[0].target.as_deref(),
            Some(r"a\r\n\u{1b}[31m\u{202e}\u{61c}\u{200b}\u{feff}b")
        );
        assert_eq!(
            records[0].detail,
            format!(r#"{{"new":["{}"]}}"#, "\u{e9}".repeat(200))
        );
    }
}
