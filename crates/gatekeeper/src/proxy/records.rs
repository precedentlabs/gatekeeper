//! The queue of usage records, and its writer. The writer has at most one batch at the database, so a
//! flood of requests waits for places in the queue while the change of an admin waits for one batch.

use std::sync::Arc;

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
}

/// Stores records until `stop`, and then those of the requests that still have a place.
pub async fn run(state: Arc<AppState>, stop: CancellationToken) {
    let Some(mut queue) = state.proxy.records.queue.lock().take() else {
        return; // it runs already
    };
    loop {
        let mut batch = Vec::new();
        tokio::select! {
            count = queue.recv_many(&mut batch, MAX_BATCH) => if count == 0 {
                return; // closed, and the last place is given back
            },
            () = stop.cancelled(), if !queue.is_closed() => {
                queue.close();
                continue;
            }
        }
        let records = batch.len();
        if let Err(error) = state.db.write(move |t| usage::insert(t, &batch)).await {
            tracing::error!(records, %error, "usage records are lost");
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{pin::pin, sync::mpsc::channel, time::Duration};

    use futures_util::FutureExt as _;
    use tokio::{task::yield_now, time::timeout};

    use super::*;
    use crate::{db::Db, server::testing::state, store::usage::testing::completion};

    async fn until(is_true: impl Fn() -> bool) {
        let wait = async {
            while !is_true() {
                yield_now().await;
            }
        };
        let end = timeout(Duration::from_secs(20), wait).await;
        end.expect("too late");
    }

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
        let (release, is_released) = channel::<()>();
        state.db.write_detached("test", move |_| {
            let _ = is_released.recv();
            Ok(())
        });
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
}
