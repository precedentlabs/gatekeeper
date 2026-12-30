//! Which monthly limits the user has been told about, and in what words.

use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
};

use gk_proto::{
    display::{self, NAME_CHARS},
    limits::{LimitKind, LimitState, MonthlyLimit},
    private_file,
};
use russh::keys::ssh_key::Fingerprint;
use serde::{Deserialize, Serialize};

const FILE_NAME: &str = "notified.json";
/// Two ends of a month that are closer are of the same one: a limit may get another timezone.
const HALF_MONTH_MS: i64 = 14 * 24 * 60 * 60 * 1000;
/// Services that show notifications on Linux may read markup in them.
const READS_MARKUP: bool = cfg!(target_os = "linux");
/// The most limits of one answer that get a notification each; more are told in one.
const SHOWN_SINGLY: usize = 3;
/// A server answers what it likes, so what it can have recorded is bounded: the notices of one
/// tenant on one server, and the characters of a limit's `id`.
const MAX_NOTICES: usize = 1000;
const MAX_ID_CHARS: usize = 200;

/// The notices of this and last month, also in `notified.json` beside `client.toml`.
pub struct Notices {
    path: PathBuf,
    given: Vec<Record>,
}

/// What the user has been told of one tenant on one server, the oldest first. The `id` of a limit
/// of an assignment is of its tenant only.
#[derive(Serialize, Deserialize)]
struct Record {
    server: String,
    tenant: String,
    notices: Vec<Notice>,
}

/// One notice: which limit had reached which state.
#[derive(Serialize, Deserialize)]
struct Notice {
    id: String,
    state: LimitState,
    /// In milliseconds since 1970, by the server's clock.
    month_ends: i64,
}

impl Notices {
    /// Reads the file in `dir`, which blocks. One that cannot be used counts as empty.
    pub fn open(dir: &Path) -> Self {
        let path = dir.join(FILE_NAME);
        Self {
            given: read(&path),
            path,
        }
    }

    /// The `limits`, as `tenant` on `server` has them now, that the user has to be told about.
    /// They are recorded before this returns, so each is due once per state and month, also when
    /// the app ends before it is shown. A limit with an overlong `id` is never due, and the
    /// oldest notices beyond the bounds are forgotten. Blocks while it writes the file.
    pub fn due<'a>(
        &mut self,
        server: &Fingerprint,
        tenant: &str,
        limits: &'a [MonthlyLimit],
    ) -> Vec<&'a MonthlyLimit> {
        let server = server.to_string();
        let known = self
            .given
            .iter()
            .position(|record| record.tenant == tenant && record.server == server);
        let at = known.unwrap_or_else(|| {
            self.given.push(Record {
                server,
                tenant: tenant.to_owned(),
                notices: Vec::new(),
            });
            self.given.len() - 1
        });
        let record = &mut self.given[at];
        let mut due = Vec::new();
        for limit in limits.iter().filter(|limit| {
            limit.state != LimitState::Ok && limit.id.chars().count() <= MAX_ID_CHARS
        }) {
            let is_given = record.notices.iter().any(|notice| {
                notice.id == limit.id
                    && notice.state == limit.state
                    && notice.month_ends.abs_diff(limit.resets_at) < HALF_MONTH_MS.unsigned_abs()
            });
            if !is_given {
                record.notices.push(Notice {
                    id: limit.id.clone(),
                    state: limit.state,
                    month_ends: limit.resets_at,
                });
                due.push(limit);
            }
        }
        if due.is_empty() {
            return due;
        }
        // By the server's clock, because the one of this computer may be wrong. Last month is
        // kept: in another timezone, a limit of another connection may still be in it.
        let earliest = limits.iter().map(|limit| limit.resets_at).min();
        let oldest = earliest.map_or(i64::MIN, |end| end.saturating_sub(3 * HALF_MONTH_MS));
        record.notices.retain(|notice| notice.month_ends > oldest);
        let excess = record.notices.len().saturating_sub(MAX_NOTICES);
        record.notices.drain(..excess);
        self.write();
        due
    }

    fn write(&self) {
        let written = serde_json::to_vec(&self.given)
            .map_err(Into::into)
            .and_then(|json| private_file::replace(&self.path, &json));
        if let Err(error) = written {
            // The notices are still given: a repeated one after a restart is better than none.
            tracing::warn!(%error, path = %self.path.display(), "notices could not be recorded");
        }
    }
}

#[expect(
    clippy::disallowed_methods,
    reason = "a small file, read once before the app starts"
)]
fn read(path: &Path) -> Vec<Record> {
    let read = std::fs::read(path).and_then(|json| Ok(serde_json::from_slice(&json)?));
    read.unwrap_or_else(|error| {
        if error.kind() != ErrorKind::NotFound {
            tracing::warn!(%error, path = %path.display(), "the earlier notices are lost");
        }
        Vec::new()
    })
}

/// The titles and texts of the notifications for the limits of `tenant` that are
/// [due](Notices::due).
pub fn notifications(due: &[&MonthlyLimit], tenant: &str) -> Vec<(&'static str, String)> {
    if due.len() <= SHOWN_SINGLY {
        return due.iter().map(|limit| words(limit)).collect();
    }
    let count = due.len();
    let text = format!(
        "{count} monthly limits of {tenant} have reached their warning level or are used up. Open \
         the dashboard to see them."
    );
    vec![("Monthly limits", text)]
}

/// The title and the text of the notification for one limit.
fn words(limit: &MonthlyLimit) -> (&'static str, String) {
    let kind = match limit.kind {
        LimitKind::Budget => "budget",
        LimitKind::TokensIn => "input token limit",
        LimitKind::TokensOut => "output token limit",
    };
    let name = shown_name(&limit.name, READS_MARKUP);
    if limit.state == LimitState::UsedUp {
        let text = format!(
            "The monthly {kind} of {name} is used up. Requests that count toward it are refused \
             until the month ends."
        );
        return ("Monthly limit used up", text);
    }
    let percent = limit.warn_percent;
    let text = format!("{percent} % of the monthly {kind} of {name} is used.");
    ("Monthly limit warning", text)
}

/// `name`, which an admin of the server chose, for a line of a notification.
fn shown_name(name: &str, reads_markup: bool) -> String {
    let mut shown = String::with_capacity(name.len());
    let safe = name.chars().filter(|c| !display::is_unsafe(*c));
    for c in safe.take(NAME_CHARS) {
        match c {
            '&' if reads_markup => shown.push_str("&amp;"),
            '<' if reads_markup => shown.push_str("&lt;"),
            '>' if reads_markup => shown.push_str("&gt;"),
            c => shown.push(c),
        }
    }
    shown
}

#[cfg(test)]
#[expect(clippy::disallowed_methods, reason = "tests without a runtime")]
mod tests {
    use std::fs;

    use gk_proto::limits::Source;

    use super::*;

    const DAY: i64 = 24 * 60 * 60 * 1000;
    /// The ends of three months.
    const JANUARY: i64 = 1_801_440_000_000;
    const FEBRUARY: i64 = JANUARY + 28 * DAY;
    const MARCH: i64 = FEBRUARY + 31 * DAY;

    fn limit(id: &str, state: LimitState, resets_at: i64) -> MonthlyLimit {
        MonthlyLimit {
            id: id.to_owned(),
            source: Source::Policy,
            name: "Team".to_owned(),
            kind: LimitKind::Budget,
            shared: false,
            limit: 100,
            used: 85,
            month: String::new(),
            resets_at,
            warn_percent: 80,
            state,
        }
    }

    fn server(n: u8) -> Fingerprint {
        Fingerprint::Sha512([n; 64])
    }

    #[test]
    fn each_limit_state_and_month_is_due_once_also_after_a_restart() {
        use LimitState::{Ok, UsedUp, Warning};
        let [first, restarted] = [(); 2].map(|()| tempfile::tempdir().expect("temp dir"));
        let mut running = Notices::open(first.path());
        for (step, host, tenant, id, state, month_ends, is_due) in [
            ("below the level", 1, "acme", "a", Ok, JANUARY, false),
            ("at the level", 1, "acme", "a", Warning, JANUARY, true),
            ("the same again", 1, "acme", "a", Warning, JANUARY, false),
            ("another limit", 1, "acme", "b", Warning, JANUARY, true),
            ("another tenant", 1, "globex", "a", Warning, JANUARY, true),
            ("another server", 2, "acme", "a", Warning, JANUARY, true),
            ("raised", 1, "acme", "a", Ok, JANUARY, false),
            ("at it again", 1, "acme", "a", Warning, JANUARY, false),
            ("used up", 1, "acme", "a", UsedUp, JANUARY, true),
            ("still", 1, "acme", "a", UsedUp, JANUARY, false),
            ("new timezone", 1, "acme", "a", UsedUp, JANUARY + DAY, false),
            ("used up next month", 1, "acme", "a", UsedUp, FEBRUARY, true),
            ("raised next month", 1, "acme", "a", Warning, FEBRUARY, true),
            ("still next month", 1, "acme", "a", Warning, FEBRUARY, false),
            ("the other server", 2, "acme", "a", Warning, JANUARY, false),
        ] {
            let limits = [limit(id, state, month_ends)];
            let mut reopened = Notices::open(restarted.path());
            for (notices, app) in [(&mut running, "running"), (&mut reopened, "restarted")] {
                let due = notices.due(&server(host), tenant, &limits);
                assert_eq!(due.len(), usize::from(is_due), "{step}, {app}");
            }
        }
    }

    #[test]
    fn months_before_the_last_are_dropped_from_the_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut notices = Notices::open(dir.path());
        for (step, server_id, id, month_ends, expected) in [
            ("January", 1, "west", JANUARY, &["west"][..]),
            ("another server", 2, "other", JANUARY, &["west", "other"]),
            // Of another connection, whose policy is in a timezone where February has begun.
            ("early", 1, "east", FEBRUARY, &["west", "east", "other"]),
            ("still", 1, "west", JANUARY, &["west", "east", "other"]),
            ("March", 1, "west", MARCH, &["east", "west", "other"]),
        ] {
            let limits = [limit(id, LimitState::Warning, month_ends)];
            notices.due(&server(server_id), "acme", &limits);
            let records = read(&dir.path().join(FILE_NAME)).into_iter();
            let recorded = records.flat_map(|record| record.notices);
            let recorded: Vec<_> = recorded.map(|notice| notice.id).collect();
            assert_eq!(recorded, expected, "{step}");
        }
    }

    #[test]
    fn an_id_of_more_than_200_characters_is_ignored() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut notices = Notices::open(dir.path());
        for (characters, expected) in [(200, 1), (201, 0)] {
            let limits = [limit(&"é".repeat(characters), LimitState::Warning, JANUARY)];
            let due = notices.due(&server(1), "acme", &limits);
            assert_eq!(due.len(), expected, "{characters}");
        }
    }

    #[test]
    fn the_oldest_of_more_than_1000_notices_of_a_tenant_is_forgotten() {
        let dir = tempfile::tempdir().expect("temp dir");
        let mut notices = Notices::open(dir.path());
        // One end of a month for all, so that only their number can drop them.
        let limits: Vec<_> = (0..1001)
            .map(|n| limit(&n.to_string(), LimitState::Warning, JANUARY))
            .collect();
        for (step, tenant, limits, expected) in [
            ("another tenant", "globex", &limits[..1], 1),
            ("as many as are kept", "acme", &limits[..1000], 1000),
            ("all kept", "acme", &limits[..1], 0),
            ("one more", "acme", &limits[1000..], 1),
            ("the second is kept", "acme", &limits[1..2], 0),
            ("the oldest is not", "acme", &limits[..1], 1),
            ("the other tenant's is", "globex", &limits[..1], 0),
        ] {
            let due = notices.due(&server(1), tenant, limits);
            assert_eq!(due.len(), expected, "{step}");
        }
    }

    #[test]
    fn each_of_more_than_20_tenants_is_told_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let limits = [limit("a", LimitState::Warning, JANUARY)];
        for (round, expected) in [("first", 21), ("after a restart", 0)] {
            let mut notices = Notices::open(dir.path());
            let due: usize = (0..21)
                .map(|n| notices.due(&server(1), &n.to_string(), &limits).len())
                .sum();
            assert_eq!(due, expected, "{round}");
        }
    }

    #[test]
    fn more_than_3_limits_at_once_are_told_in_one_notification() {
        let limits = ["a", "b", "c", "d"].map(|name| {
            let mut limit = limit(name, LimitState::Warning, JANUARY);
            limit.name = name.to_owned();
            limit
        });
        let due: Vec<_> = limits.iter().collect();
        let singly = notifications(&due[..3], "acme").into_iter();
        assert_eq!(
            singly.map(|(_, text)| text).collect::<Vec<_>>(),
            ["a", "b", "c"].map(|name| format!("80 % of the monthly budget of {name} is used."))
        );
        let text = "4 monthly limits of acme have reached their warning level or are used up. Open \
                    the dashboard to see them.";
        assert_eq!(
            notifications(&due, "acme"),
            [("Monthly limits", text.to_owned())]
        );
    }

    #[test]
    fn a_file_that_cannot_be_used_counts_as_empty() {
        let dir = tempfile::tempdir().expect("temp dir");
        let limits = [limit("a", LimitState::Warning, JANUARY)];
        let path = dir.path().join(FILE_NAME);
        for damaged in ["", "{", r#"[{"server":1}]"#] {
            fs::write(&path, damaged).expect("writable");
            let mut notices = Notices::open(dir.path());
            let due = notices.due(&server(1), "acme", &limits);
            assert_eq!(due.len(), 1, "{damaged:?}");
            let mut notices = Notices::open(dir.path());
            let due = notices.due(&server(1), "acme", &limits);
            assert!(due.is_empty(), "{damaged:?}: recorded over it");
        }

        // Neither read nor replaced: the user is told all the same, once while the app runs.
        fs::remove_file(&path).expect("removed");
        fs::create_dir(&path).expect("created");
        let mut notices = Notices::open(dir.path());
        for expected in [1, 0] {
            let due = notices.due(&server(1), "acme", &limits);
            assert_eq!(due.len(), expected);
        }
    }

    #[test]
    fn a_notice_names_the_limit_and_its_state() {
        for (kind, state, expected) in [
            (
                LimitKind::Budget,
                LimitState::Warning,
                "80 % of the monthly budget of Team is used.",
            ),
            (
                LimitKind::TokensIn,
                LimitState::Warning,
                "80 % of the monthly input token limit of Team is used.",
            ),
            (
                LimitKind::TokensOut,
                LimitState::UsedUp,
                "The monthly output token limit of Team is used up. Requests that count toward it \
                 are refused until the month ends.",
            ),
        ] {
            let mut limit = limit("a", state, JANUARY);
            limit.kind = kind;
            assert_eq!(words(&limit).1, expected);
        }
    }

    #[test]
    fn a_name_is_cut_and_cannot_be_read_as_markup() {
        let long = "<".repeat(101);
        for (name, reads_markup, expected) in [
            ("R&D <b>", true, "R&amp;D &lt;b&gt;"),
            ("R&D <b>", false, "R&D <b>"),
            ("&lt;", true, "&amp;lt;"),
            ("a\nb\u{202e}c", false, "abc"),
            (&long, true, &"&lt;".repeat(100)),
            (&long, false, &long[1..]),
        ] {
            assert_eq!(shown_name(name, reads_markup), expected, "{name:?}");
        }
    }
}
