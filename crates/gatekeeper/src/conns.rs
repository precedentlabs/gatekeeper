//! Live tunnel connections, so that a disabled user or a deleted key is cut off at once, and a user
//! whose end date passes soon after.

use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

use foldhash::{HashMap, HashSet};
use jiff::Timestamp;
use parking_lot::Mutex;
use tokio::sync::Semaphore;
use tokio_util::sync::CancellationToken;

use crate::end_date;

/// Connections of one key at once. Not per user: a stolen key must not lock its owner out of the
/// others.
pub const MAX_PER_KEY: usize = 16;

/// Open zstd channels of one key at once, across all its connections.
pub const MAX_ZSTD_CHANNELS: usize = 512;

/// How many connection ids each second between two server starts provides.
const IDS_PER_SECOND: u64 = 100_000;

/// The live connections of one realm.
pub struct Conns {
    last_id: Arc<AtomicU64>,
    open: Mutex<HashMap<u64, Conn>>,
}

struct Conn {
    holder: Holder,
    close: CancellationToken,
    /// Shared by all connections of the key.
    zstd_channels: Arc<Semaphore>,
    /// Of a service admin: the tenants whose admin pages were opened through it.
    visited: HashSet<i64>,
}

/// Whose connection it is.
#[derive(Clone, Copy)]
pub struct Holder {
    pub user_id: i64,
    pub key_id: i64,
    /// The user's end date.
    pub ends_at: Option<Timestamp>,
}

/// Which limit a connection is beyond.
#[derive(Debug, PartialEq, Eq)]
pub enum Full {
    /// The key has [`MAX_PER_KEY`] connections already.
    Key,
    /// The tenant has as many as its quota.
    Tenant,
}

/// A registered connection; dropping it removes the entry.
pub struct ConnGuard {
    pub conn_id: u64,
    /// Cancelled when the connection has to end.
    pub close: CancellationToken,
    /// Shared by all connections of the key.
    pub zstd_channels: Arc<Semaphore>,
    conns: Arc<Conns>,
}

/// The last connection id that was given out, for all realms of a server.
///
/// Audit entries outlive the process, so ids go on from the time the server `started` instead of repeating those of an earlier
/// run. They stay below 2^53, exact in JavaScript.
pub fn ids(started: Timestamp) -> Arc<AtomicU64> {
    let seconds = u64::try_from(started.as_second()).unwrap_or(0);
    Arc::new(AtomicU64::new(seconds * IDS_PER_SECOND))
}

impl Conns {
    /// Connections that are numbered with the same [`ids`] have different ids in all realms.
    pub fn new(ids: Arc<AtomicU64>) -> Self {
        Self {
            last_id: ids,
            open: Mutex::default(),
        }
    }

    /// Fails when the key or, with `max`, all together have too many connections. Otherwise read
    /// the key's row and the tenant's standing again after this: a change made before it did not see
    /// the entry.
    pub fn register(self: &Arc<Self>, holder: Holder, max: Option<u32>) -> Result<ConnGuard, Full> {
        let mut open = self.open.lock();
        let of_key = |conn: &&Conn| conn.holder.key_id == holder.key_id;
        if open.values().filter(of_key).count() >= MAX_PER_KEY {
            return Err(Full::Key);
        }
        if max.is_some_and(|max| open.len() >= max as usize) {
            return Err(Full::Tenant);
        }
        let zstd_channels = open.values().find(of_key).map_or_else(
            || Arc::new(Semaphore::new(MAX_ZSTD_CHANNELS)),
            |conn| Arc::clone(&conn.zstd_channels),
        );
        let conn_id = self.last_id.fetch_add(1, Ordering::Relaxed) + 1;
        let close = CancellationToken::new();
        let conn = Conn {
            holder,
            close: close.clone(),
            zstd_channels: Arc::clone(&zstd_channels),
            visited: HashSet::default(),
        };
        open.insert(conn_id, conn);
        drop(open);
        Ok(ConnGuard {
            conn_id,
            close,
            zstd_channels,
            conns: Arc::clone(self),
        })
    }

    /// Call after the change is committed. The connection `spared` stays open.
    pub fn close_user(&self, user_id: i64, spared: Option<u64>) {
        self.close(|id, conn| conn.holder.user_id == user_id && Some(id) != spared);
    }

    /// Call after the change is committed. The connection `spared` stays open.
    pub fn close_key(&self, key_id: i64, spared: Option<u64>) {
        self.close(|id, conn| conn.holder.key_id == key_id && Some(id) != spared);
    }

    /// Call after the tenant's standing has changed.
    pub fn close_all(&self) {
        self.close(|_, _| true);
    }

    /// Closes the connections of the users whose end date has come at `now`.
    pub fn close_ended(&self, now: Timestamp) {
        self.close(|_, conn| {
            end_date::is_over(conn.holder.ends_at.map(Timestamp::as_millisecond), now)
        });
    }

    /// Call on the writer thread with the stored end date: the last call must have the last one.
    pub fn set_end(&self, user_id: i64, ends_at: Option<Timestamp>) {
        for conn in self.open.lock().values_mut() {
            if conn.holder.user_id == user_id {
                conn.holder.ends_at = ends_at;
            }
        }
    }

    pub fn close_conn(&self, conn_id: u64) {
        self.close(|id, _| id == conn_id);
    }

    /// How many connections are open.
    pub fn count(&self) -> usize {
        self.open.lock().len()
    }

    /// Whether this is the first time that a service admin's connection opens the tenant.
    pub fn first_visit(&self, conn_id: u64, tenant: i64) -> bool {
        let mut open = self.open.lock();
        // One that is just closed counts as new: rather a second entry in the log than none.
        open.get_mut(&conn_id)
            .is_none_or(|conn| conn.visited.insert(tenant))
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

    const fn holder(user_id: i64, key_id: i64, ends_at: Option<Timestamp>) -> Holder {
        Holder {
            user_id,
            key_id,
            ends_at,
        }
    }

    fn register(conns: &Arc<Conns>, user_id: i64, key_id: i64) -> ConnGuard {
        let conn = conns.register(holder(user_id, key_id, None), None);
        conn.expect("below the limit")
    }

    #[test]
    fn closes_only_the_connections_it_is_asked_for() {
        let conns = Arc::new(Conns::new(ids(STARTED)));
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
        conns.close_all();
        assert!(other.close.is_cancelled());
    }

    #[test]
    fn ids_do_not_repeat_after_a_restart() {
        let first_ids = |second| {
            let conns = Arc::new(Conns::new(ids(Timestamp::constant(second, 0))));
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
        let conns = Arc::new(Conns::new(ids(STARTED)));
        let mut open: Vec<_> = (0..16).map(|_| register(&conns, 1, 10)).collect();
        let refused = conns.register(holder(1, 10, None), Some(16)).err();
        assert_eq!(refused, Some(Full::Key), "one too many");
        let other = register(&conns, 1, 11);
        open.pop();
        open.push(register(&conns, 1, 10));
        drop(open);
        assert_eq!(
            conns.open.lock().keys().copied().collect::<Vec<_>>(),
            [other.conn_id]
        );
    }

    #[test]
    fn all_keys_together_have_at_most_the_quota() {
        let conns = Arc::new(Conns::new(ids(STARTED)));
        let register = |key_id| conns.register(holder(1, key_id, None), Some(2));
        let first = register(1).expect("below the quota");
        let _second = register(2).expect("below the quota");
        assert_eq!(register(3).err(), Some(Full::Tenant));
        drop(first);
        register(3).expect("there is a place again");
    }

    #[test]
    fn a_connection_closes_at_the_end_date_that_its_user_has_then() {
        use jiff::SignedDuration;

        let conns = Arc::new(Conns::new(ids(STARTED)));
        let end = STARTED;
        let users = [(1, Some(end)), (2, None), (3, Some(end))].map(|(user_id, ends_at)| {
            let conn = conns.register(holder(user_id, user_id, ends_at), None);
            conn.expect("below the limit")
        });
        let closed = || users.each_ref().map(|conn| conn.close.is_cancelled());
        conns.set_end(2, Some(end));
        conns.set_end(3, None);

        conns.close_ended(end - SignedDuration::from_millis(1));
        assert_eq!(closed(), [false, false, false]);
        conns.close_ended(end);
        assert_eq!(closed(), [true, true, false]);
    }

    #[test]
    fn two_realms_never_have_the_same_id() {
        let ids = ids(STARTED);
        let [a, b] = [(); 2].map(|()| Arc::new(Conns::new(Arc::clone(&ids))));
        assert_ne!(register(&a, 1, 1).conn_id, register(&b, 1, 1).conn_id);
    }

    #[test]
    fn a_keys_zstd_semaphore_lives_with_its_connections() {
        let conns = Arc::new(Conns::new(ids(STARTED)));
        let first = register(&conns, 1, 10);
        let second = register(&conns, 1, 10);

        // Dropping one connection keeps the shared semaphore on the surviving one.
        drop(first);
        let third = register(&conns, 1, 10);
        assert!(Arc::ptr_eq(&second.zstd_channels, &third.zstd_channels));

        // After the key's last connection ends, the next one gets a fresh semaphore.
        let old = Arc::downgrade(&second.zstd_channels);
        drop((second, third));
        assert!(old.upgrade().is_none());
        let fresh = register(&conns, 1, 10);
        assert_eq!(fresh.zstd_channels.available_permits(), MAX_ZSTD_CHANNELS);
    }
}
