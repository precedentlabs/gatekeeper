//! Removes audit entries and request records once their retention period is over, once a day.

use std::{sync::Arc, time::Duration};

use jiff::{SignedDuration, Timestamp};
use tokio::time::sleep;

use crate::{
    state::AppState,
    store::{
        audit::Stream,
        settings::{self, DAY},
    },
};

/// The pause after a purge that failed.
const RETRY: Duration = Duration::from_hours(1);

/// Never returns. It may be dropped at any time: each batch is one transaction.
pub async fn run(state: Arc<AppState>) {
    loop {
        let wait = match purge_when_due(&state, Timestamp::now()).await {
            Ok(wait) => wait.unsigned_abs(),
            Err(error) => {
                tracing::error!(%error, "removing expired entries failed");
                RETRY
            }
        };
        sleep(wait).await;
    }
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
    let is_exporting = state.config.audit_file.is_some();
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
    let done = state
        .db
        .write(move |transaction| settings::set_last_purge(transaction, now));
    done.await?;
    Ok(DAY)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        audit::verify,
        server,
        store::{
            settings::SettingsUpdate,
            testing::{ADMIN, NOW, add_entries, add_requests, audit, ids, write},
        },
    };

    /// Entries and requests that are 400, 40 and 20 days old.
    async fn state(dir: &tempfile::TempDir, is_exporting: bool) -> Arc<AppState> {
        let mut state = server::testing::state(dir);
        if !is_exporting {
            Arc::get_mut(&mut state)
                .expect("not shared")
                .config
                .audit_file = None;
        }
        let times = [400, 40, 20].map(|days| (NOW - DAY * days).as_millisecond());
        add_entries(&state.db, times).await;
        add_requests(&state.db, times).await;
        state
    }

    #[tokio::test]
    async fn a_shorter_period_takes_effect_at_the_next_daily_purge() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir, false).await;

        assert_eq!(purge_when_due(&state, NOW).await, Ok(DAY));
        assert_eq!(ids(&state.db, "audit_event").await, [2, 3, 4]);
        assert_eq!(ids(&state.db, "usage").await, [2, 3]);

        write(&state.db, |t| {
            let shorter = SettingsUpdate {
                audit_retention_days: Some(30),
                ..SettingsUpdate::default()
            };
            settings::update(t, NOW, ADMIN, &shorter)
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
