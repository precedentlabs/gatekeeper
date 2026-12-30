//! Removes audit entries and request records once their retention period is over, and monthly counts
//! once they are two months old, once a day in each realm.

use std::{sync::Arc, time::Duration};

use jiff::{SignedDuration, Timestamp};
use tokio::time::{sleep, timeout};
use tracing::Instrument as _;

use crate::{
    state::AppState,
    store::{
        audit::Stream,
        monthly_use,
        settings::{self, DAY},
    },
    tenants::Tenants,
};

/// The longest pause: after a purge that failed, and because a tenant may have been added.
const PAUSE: Duration = Duration::from_hours(1);
/// How long the turn of one realm may last, so that the others get theirs. What it has removed until
/// then stays removed, and it goes on after the pause.
const REALM_WITHIN: Duration = Duration::from_mins(5);

/// Never returns. It may be dropped at any time: each batch is one transaction.
pub async fn run(tenants: Arc<Tenants>) {
    loop {
        let mut pause = PAUSE;
        for state in tenants.realms() {
            pause = pause.min(purge_in_time(&state).instrument(state.span()).await);
        }
        sleep(pause).await;
    }
}

/// Returns how long to wait for the next turn.
async fn purge_in_time(state: &Arc<AppState>) -> Duration {
    match timeout(REALM_WITHIN, purge_when_due(state, Timestamp::now())).await {
        Ok(Ok(wait)) => return wait.unsigned_abs(),
        Ok(Err(error)) => tracing::error!(%error, "removing expired entries failed"),
        Err(_) => tracing::warn!("removing expired entries takes long, it goes on later"),
    }
    PAUSE
}

/// Purges when a day has passed since the last purge. Returns how long to wait for the next one.
async fn purge_when_due(state: &Arc<AppState>, now: Timestamp) -> rusqlite::Result<SignedDuration> {
    let next = state
        .db
        .read(move |conn| settings::next_purge(conn, now))
        .await?;
    if next > now {
        return Ok(next.duration_since(now));
    }
    let is_exporting = state.shared.config.audit_file.is_some();
    for stream in Stream::ALL {
        let mut has_more = true;
        while has_more {
            let batch = state.db.write(move |transaction| {
                // Read for each batch: a longer period set meanwhile saves what is left.
                let periods = settings::periods(transaction)?;
                stream.purge(transaction, now, periods.before(stream, now), is_exporting)
            });
            has_more = batch.await?;
        }
    }
    let done = state.db.write(move |transaction| {
        monthly_use::purge(transaction, now)?;
        settings::set_last_purge(transaction, now)
    });
    done.await?;
    Ok(DAY)
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use futures_util::FutureExt as _;
    use tokio::time::Instant;

    use super::*;
    use crate::{
        audit::verify,
        realm::Realm,
        server,
        store::{
            settings::SettingsUpdate,
            testing::{ADMIN, NOW, add_entries, add_requests, audit, ids, write},
        },
    };

    /// Entries and requests that are 400, 40 and 20 days old.
    async fn state(dir: &tempfile::TempDir, is_exporting: bool) -> Arc<AppState> {
        let mut config = server::testing::config(dir);
        if !is_exporting {
            config.audit_file = None;
        }
        let (_, state) = server::testing::states_with(config);
        let times = [400, 40, 20].map(|days| (NOW - DAY * days).as_millisecond());
        add_entries(&state.db, times).await;
        add_requests(&state.db, times).await;
        state
    }

    #[tokio::test]
    async fn a_shorter_period_takes_effect_at_the_next_daily_purge() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir, false).await;
        write(&state.db, |t| {
            let block = "00000000-0000-0000-0000-000000000001";
            let months = "INSERT INTO monthly_use VALUES (?1, 'user', 1, '2026-11', 0, 0, 0), \
                          (?1, 'user', 1, '2026-12', 0, 0, 0)";
            Ok(t.execute(months, [block])?)
        })
        .await
        .expect("two months");

        assert_eq!(purge_when_due(&state, NOW).await, Ok(DAY));
        assert_eq!(ids(&state.db, "audit_event").await, [2, 3, 4]);
        assert_eq!(ids(&state.db, "usage").await, [2, 3]);
        let months = state.db.read(monthly_use::all).await.expect("read");
        assert_eq!(months.len(), 1, "that of November is gone");

        write(&state.db, |t| {
            let shorter = SettingsUpdate {
                audit_retention_days: Some(30),
                ..SettingsUpdate::default()
            };
            settings::update(t, NOW, ADMIN, Realm::Tenant(1), &shorter)
        })
        .await
        .expect("valid");
        // A restart an hour later must not purge early.
        let hour = SignedDuration::from_hours(1);
        assert_eq!(purge_when_due(&state, NOW + hour).await, Ok(DAY - hour));
        assert_eq!(ids(&state.db, "audit_event").await, [2, 3, 4, 5]);

        assert_eq!(purge_when_due(&state, NOW + DAY).await, Ok(DAY));
        assert_eq!(ids(&state.db, "audit_event").await, [3, 4, 5, 6]);
        assert_eq!(ids(&state.db, "usage").await, [2, 3]);
        assert_eq!(state.db.read(verify).await, Ok(Ok(4)));
        let entries = audit(&state.db).await;
        assert!(entries[1].starts_with("info audit.purged"), "{entries:?}");
        assert!(
            entries[2].starts_with("warning admin.changed"),
            "{entries:?}"
        );
        assert!(entries[3].starts_with("info audit.purged"), "{entries:?}");
    }

    #[tokio::test]
    async fn a_realm_whose_database_is_busy_holds_up_no_other_one() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = server::testing::tenants(&dir);
        let acme = &tenants.get("acme").expect("a tenant").state;
        add_entries(&acme.db, [0, Timestamp::now().as_millisecond()]).await;
        write(&acme.db, |t| Ok(Stream::Audit.set_exported(t, 1)?))
            .await
            .expect("stored");
        let _held = tenants.service.state.db.hold_reads();
        let mut run = pin!(run(Arc::clone(&tenants)));
        assert!(run.as_mut().now_or_never().is_none());
        server::testing::pass(REALM_WITHIN).await;
        let deadline = Instant::now() + Duration::from_secs(10);
        while ids(&acme.db, "audit_event").await[0] == 1 {
            assert!(Instant::now() < deadline, "nothing is removed");
            let _ = timeout(Duration::from_millis(5), run.as_mut()).await;
        }
    }

    #[tokio::test]
    async fn nothing_is_purged_before_it_is_exported() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir, true).await;
        assert_eq!(purge_when_due(&state, NOW).await, Ok(DAY));
        assert_eq!(ids(&state.db, "audit_event").await, [1, 2, 3]);
        assert_eq!(ids(&state.db, "usage").await, [1, 2, 3]);
    }

    #[tokio::test]
    async fn a_broken_log_does_not_keep_requests() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir, false).await;
        write(&state.db, |t| {
            Ok(t.execute("UPDATE audit_event SET username = 'eve' WHERE id = 1", [])?)
        })
        .await
        .expect("an entry");
        assert_eq!(purge_when_due(&state, NOW).await, Ok(DAY));
        assert_eq!(ids(&state.db, "audit_event").await, [1, 2, 3]);
        assert_eq!(ids(&state.db, "usage").await, [2, 3]);
    }

    #[tokio::test]
    async fn a_stored_period_out_of_range_purges_nothing() {
        for (key, days) in [
            ("audit_retention_days", 0),
            ("audit_retention_days", i64::MAX),
            ("usage_retention_days", 29),
        ] {
            let dir = tempfile::tempdir().expect("temp dir");
            let state = state(&dir, false).await;
            let insert = format!("INSERT INTO setting VALUES ('{key}', '{days}')");
            write(&state.db, move |t| Ok(t.execute(&insert, [])?))
                .await
                .expect("stored");
            let error = purge_when_due(&state, NOW).await.expect_err("not valid");
            assert!(error.to_string().contains(key), "{key} {days}: {error}");
            assert_eq!(ids(&state.db, "audit_event").await, [1, 2, 3]);
            assert_eq!(ids(&state.db, "usage").await, [1, 2, 3]);
        }
    }
}
