//! Live tunnel connections, so that a disabled user or a deleted key is cut off at once.

use std::{
    collections::HashMap,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
    },
};

use jiff::Timestamp;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

/// How many connection ids each second between two server starts provides.
const IDS_PER_SECOND: u64 = 100_000;

pub struct Conns {
    last_id: AtomicU64,
    open: Mutex<HashMap<u64, Conn>>,
}

struct Conn {
    user_id: i64,
    key_id: i64,
    close: CancellationToken,
}

/// A registered connection; dropping it removes the entry.
pub struct ConnGuard {
    pub conn_id: u64,
    /// Cancelled when the connection has to end.
    pub close: CancellationToken,
    conns: Arc<Conns>,
}

impl Conns {
    /// Audit entries outlive the process, so ids go on from the time the server `started` instead
    /// of repeating those of an earlier run. They stay below 2^53, exact in JavaScript.
    pub fn new(started: Timestamp) -> Self {
        let seconds = u64::try_from(started.as_second()).unwrap_or(0);
        Self {
            last_id: AtomicU64::new(seconds * IDS_PER_SECOND),
            open: Mutex::default(),
        }
    }

    /// Read the key's row again after this: a change committed before it did not see the entry.
    pub fn register(self: &Arc<Self>, user_id: i64, key_id: i64) -> ConnGuard {
        let conn_id = self.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let close = CancellationToken::new();
        self.open.lock().insert(
            conn_id,
            Conn {
                user_id,
                key_id,
                close: close.clone(),
            },
        );
        ConnGuard {
            conn_id,
            close,
            conns: Arc::clone(self),
        }
    }

    /// Call after the change is committed.
    pub fn close_user(&self, user_id: i64) {
        self.close(|conn| conn.user_id == user_id);
    }

    /// Call after the change is committed.
    pub fn close_key(&self, key_id: i64) {
        self.close(|conn| conn.key_id == key_id);
    }

    fn close(&self, matches: impl Fn(&Conn) -> bool) {
        for conn in self.open.lock().values().filter(|conn| matches(conn)) {
            conn.close.cancel();
        }
    }
}

impl Drop for ConnGuard {
    fn drop(&mut self) {
        self.conns.open.lock().remove(&self.conn_id);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const STARTED: Timestamp = Timestamp::constant(1_800_000_000, 0);

    #[test]
    fn closes_only_the_connections_of_the_user_or_key() {
        let conns = Arc::new(Conns::new(STARTED));
        let laptop = conns.register(1, 10);
        let desktop = conns.register(1, 11);
        let other = conns.register(2, 20);
        let closed = || [&laptop, &desktop, &other].map(|conn| conn.close.is_cancelled());

        conns.close_key(11);
        assert_eq!(closed(), [false, true, false]);
        conns.close_user(1);
        assert_eq!(closed(), [true, true, false]);
    }

    #[test]
    fn ids_do_not_repeat_after_a_restart() {
        let first_ids = |second| {
            let conns = Arc::new(Conns::new(Timestamp::constant(second, 0)));
            [(); 2].map(|()| conns.register(1, 10).conn_id)
        };
        let [first, second] = first_ids(1_800_000_000);
        assert_eq!(second, first + 1);
        let [restarted, _] = first_ids(1_800_000_001);
        assert_eq!(restarted - first, 100_000);
        assert!(restarted < 1 << 53, "{restarted}");
    }

    #[test]
    fn a_dropped_connection_leaves_the_registry() {
        let conns = Arc::new(Conns::new(STARTED));
        let first = conns.register(1, 10);
        let second = conns.register(1, 10);
        drop(first);
        assert_eq!(
            conns.open.lock().keys().copied().collect::<Vec<_>>(),
            [second.conn_id]
        );
    }
}
