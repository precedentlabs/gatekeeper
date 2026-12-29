//! Live tunnel connections, so that a disabled user or a deleted key is cut off at once.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use foldhash::HashMap;
use jiff::Timestamp;
use parking_lot::Mutex;
use tokio_util::sync::CancellationToken;

/// Connections of one key at once. Not per user: a stolen key must not lock its owner out of the
/// others.
pub const MAX_PER_KEY: usize = 16;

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

    /// `None` when the key has [`MAX_PER_KEY`] connections already. Otherwise read the key's row
    /// again after this: a change committed before it did not see the entry.
    pub fn register(self: &Arc<Self>, user_id: i64, key_id: i64) -> Option<ConnGuard> {
        let mut open = self.open.lock();
        if open.values().filter(|conn| conn.key_id == key_id).count() >= MAX_PER_KEY {
            return None;
        }
        let conn_id = self.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let close = CancellationToken::new();
        open.insert(
            conn_id,
            Conn {
                user_id,
                key_id,
                close: close.clone(),
            },
        );
        drop(open);
        Some(ConnGuard {
            conn_id,
            close,
            conns: Arc::clone(self),
        })
    }

    /// Call after the change is committed. The connection `spared` stays open.
    pub fn close_user(&self, user_id: i64, spared: Option<u64>) {
        self.close(|id, conn| conn.user_id == user_id && Some(id) != spared);
    }

    /// Call after the change is committed. The connection `spared` stays open.
    pub fn close_key(&self, key_id: i64, spared: Option<u64>) {
        self.close(|id, conn| conn.key_id == key_id && Some(id) != spared);
    }

    pub fn close_conn(&self, conn_id: u64) {
        self.close(|id, _| id == conn_id);
    }

    fn close(&self, matches: impl Fn(u64, &Conn) -> bool) {
        for (&id, conn) in &*self.open.lock() {
            if matches(id, conn) {
                conn.close.cancel();
            }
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

    fn register(conns: &Arc<Conns>, user_id: i64, key_id: i64) -> ConnGuard {
        let conn = conns.register(user_id, key_id);
        conn.expect("below the limit")
    }

    #[test]
    fn closes_only_the_connections_it_is_asked_for() {
        let conns = Arc::new(Conns::new(STARTED));
        let laptop = register(&conns, 1, 10);
        let desktop = register(&conns, 1, 11);
        let second = register(&conns, 1, 11);
        let other = register(&conns, 2, 20);
        let all = [&laptop, &desktop, &second, &other];
        let closed = || all.map(|conn| conn.close.is_cancelled());

        conns.close_key(11, Some(desktop.conn_id));
        assert_eq!(closed(), [false, false, true, false]);
        conns.close_user(1, Some(laptop.conn_id));
        assert_eq!(closed(), [false, true, true, false]);
        conns.close_conn(laptop.conn_id);
        assert_eq!(closed(), [true, true, true, false]);

        let [key, user] = [register(&conns, 3, 30), register(&conns, 4, 40)];
        conns.close_key(30, None);
        conns.close_user(4, None);
        assert!(key.close.is_cancelled() && user.close.is_cancelled());
        assert!(!other.close.is_cancelled());
    }

    #[test]
    fn ids_do_not_repeat_after_a_restart() {
        let first_ids = |second| {
            let conns = Arc::new(Conns::new(Timestamp::constant(second, 0)));
            [(); 2].map(|()| register(&conns, 1, 10).conn_id)
        };
        let [first, second] = first_ids(1_800_000_000);
        assert_eq!(second, first + 1);
        let [restarted, _] = first_ids(1_800_000_001);
        assert_eq!(restarted - first, 100_000);
        assert!(restarted < 1 << 53, "{restarted}");
    }

    #[test]
    fn a_key_has_at_most_16_connections_until_one_is_dropped() {
        let conns = Arc::new(Conns::new(STARTED));
        let mut open: Vec<_> = (0..16).map(|_| register(&conns, 1, 10)).collect();
        assert!(conns.register(1, 10).is_none(), "one too many");
        let other = register(&conns, 1, 11);
        open.pop();
        open.push(register(&conns, 1, 10));
        drop(open);
        assert_eq!(
            conns.open.lock().keys().copied().collect::<Vec<_>>(),
            [other.conn_id]
        );
    }
}
