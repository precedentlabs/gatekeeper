//! The queue of usage records, and its writer. The writer has at most one batch at the database, so a
//! flood of requests waits for places in the queue while the change of an admin waits for one batch.

use std::{sync::Arc, time::Duration};

use parking_lot::Mutex;
use tokio::sync::mpsc;
use tokio_util::sync::CancellationToken;

use crate::{
    error::ApiError,
    state::AppState,
    store::usage::{self, Completion},
};

/// Running requests and records in the queue together, for all users: a request keeps its place from
/// its admission on. As many as 16 keys can have channels open.
pub(super) const MAX_RECORDS: usize = 1 << 16;
/// Records per transaction. They take a few milliseconds, and more at once are not stored faster.
const MAX_BATCH: usize = 1000;
/// How long to wait for more records after the first arrives, so bursts share one transaction.
const COALESCE_WINDOW: Duration = Duration::from_millis(5);

pub struct Records {
    places: mpsc::Sender<Completion>,
    /// Until [`run`] takes it.
    queue: Mutex<Option<mpsc::Receiver<Completion>>>,
}

/// The right to add one record without waiting.
pub(super) type Place = mpsc::OwnedPermit<Completion>;

impl Default for Records {
    fn default() -> Self {
        let (places, queue) = mpsc::channel(MAX_RECORDS);
        Self {
            places,
            queue: Mutex::new(Some(queue)),
        }
    }
}

impl Records {
    /// Waits while the queue is full. Fails when the server stops.
    pub(super) async fn reserve(&self) -> Result<Place, ApiError> {
        let place = self.places.clone().reserve_owned().await;
        place.map_err(|_| ApiError::NoEndpoint)
    }

    /// Returns when the server stops, or the tenant is deleted.
    pub(super) async fn closed(&self) {
        self.places.closed().await;
    }
}

/// Stores records until `stop`, and then those of the requests that still have a place.
pub async fn run(state: Arc<AppState>, stop: CancellationToken) {
    let Some(mut queue) = state.proxy.records.queue.lock().take() else {
        return; // it runs already
    };
    let mut batch = Vec::new();
    loop {
        tokio::select! {
            count = queue.recv_many(&mut batch, MAX_BATCH) => if count == 0 {
                return; // closed, and the last place is given back
            },
            () = stop.cancelled(), if !queue.is_closed() => {
                queue.close();
                continue;
            }
        }
        if batch.len() < MAX_BATCH && !queue.is_closed() {
            let deadline = tokio::time::sleep(COALESCE_WINDOW);
            tokio::pin!(deadline);
            while batch.len() < MAX_BATCH {
                let room = MAX_BATCH - batch.len();
                tokio::select! {
                    count = queue.recv_many(&mut batch, room) => {
                        if count == 0 {
                            break;
                        }
                    }
                    () = &mut deadline => break,
                    () = stop.cancelled() => {
                        queue.close();
                        break;
                    }
                }
            }
        }
        let records = batch.len();
        let written = state
            .db
            .write_normal(move |t| {
                usage::insert(t, &batch)?;
                Ok::<_, rusqlite::Error>(batch)
            })
            .await;
        batch = match written {
            Ok(mut reused) => {
                // Drop completions on this task, not on the single database writer thread.
                reused.clear();
                reused
            }
            Err(error) => {
                tracing::error!(records, %error, "usage records are lost");
                Vec::new()
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use std::pin::pin;

    use futures_util::FutureExt as _;
    use tokio::time::timeout;

    use super::*;
    use crate::{
        db::Db,
        server::testing::{state, until},
        store::usage::testing::completion,
    };

    /// Stored records, seen by a write.
    async fn count(db: &Db) -> rusqlite::Result<i64> {
        db.write(|t| t.query_row("SELECT count(*) FROM usage", [], |row| row.get(0)))
            .await
    }

    #[tokio::test]
    async fn a_change_waits_for_one_batch_and_no_record_is_lost_at_the_end() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let records = &state.proxy.records;
        for _ in 0..=2 * MAX_BATCH {
            records.reserve().await.expect("room").send(completion());
        }
        let running = records.reserve().await.expect("room");
        // The database is busy until the writer has asked it for something.
        let release = state.db.hold_writes();
        let stop = CancellationToken::new();
        let writer = tokio::spawn(run(Arc::clone(&state), stop.clone()));
        let full = MAX_RECORDS - 2 * MAX_BATCH - 2;
        until(|| records.places.capacity() > full).await;
        let mut change = pin!(count(&state.db));
        assert!(change.as_mut().now_or_never().is_none());
        drop(release);
        let batch = i64::try_from(MAX_BATCH).expect("small");
        assert_eq!(change.await, Ok(batch));

        stop.cancel();
        until(|| records.places.is_closed()).await;
        assert!(records.reserve().await.is_err(), "the server stops");
        running.send(completion());
        let end = timeout(Duration::from_secs(20), writer).await;
        end.expect("it ends").expect("no panic");
        assert_eq!(count(&state.db).await, Ok(2 * batch + 2));
    }

    /// Synchronizes FIFO with `db-writer` without letting a paused Tokio clock auto-advance.
    async fn count_now(db: &Db) -> rusqlite::Result<i64> {
        let mut query = pin!(count(db));
        let limit = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if let Some(result) = query.as_mut().now_or_never() {
                return result;
            }
            assert!(
                std::time::Instant::now() < limit,
                "database query timed out"
            );
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn small_arrivals_coalesce_and_stop_flushes_immediately() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let records = &state.proxy.records;
        let stop = CancellationToken::new();
        let writer = tokio::spawn(run(Arc::clone(&state), stop.clone()));

        let tick = Duration::from_millis(1);
        records.reserve().await.expect("room").send(completion());
        until(|| records.places.capacity() == MAX_RECORDS).await;
        tokio::time::advance(2 * tick).await;
        records.reserve().await.expect("room").send(completion());
        records.reserve().await.expect("room").send(completion());
        until(|| records.places.capacity() == MAX_RECORDS).await;

        tokio::time::advance(COALESCE_WINDOW.saturating_sub(3 * tick)).await;
        tokio::task::yield_now().await;
        assert_eq!(
            count_now(&state.db).await,
            Ok(0),
            "waits for the coalescing window"
        );
        assert_eq!(state.db.writes(), 0);

        tokio::time::advance(tick).await;
        tokio::task::yield_now().await;
        assert_eq!(count_now(&state.db).await, Ok(3));
        assert_eq!(state.db.writes(), 1);

        let running = records.reserve().await.expect("room");
        let last = records.reserve().await.expect("room");
        records.reserve().await.expect("room").send(completion());
        until(|| records.places.capacity() == MAX_RECORDS - 2).await;

        let stopped_at = tokio::time::Instant::now();
        stop.cancel();
        let mut polls = 0;
        while !records.places.is_closed() && polls < 16 {
            polls += 1;
            tokio::task::yield_now().await;
        }
        assert!(
            records.places.is_closed(),
            "stop closes the queue without waiting for the window"
        );
        assert_eq!(count_now(&state.db).await, Ok(4));
        assert_eq!(state.db.writes(), 2);
        assert!(records.reserve().await.is_err(), "the server stops");

        running.send(completion());
        until(|| records.places.capacity() == MAX_RECORDS - 1).await;
        assert_eq!(
            count_now(&state.db).await,
            Ok(5),
            "post-stop place flushes without waiting for the window"
        );

        last.send(completion());
        writer.await.expect("no panic");
        assert_eq!(
            tokio::time::Instant::now(),
            stopped_at,
            "post-stop places flush without waiting for the window"
        );
        assert_eq!(state.db.writes(), 4);
        assert_eq!(count_now(&state.db).await, Ok(6));
    }
}
