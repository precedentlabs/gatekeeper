//! Reads request bodies. All that a user has here at once share a budget of memory.

use std::sync::Arc;

use axum::body::Body;
use bytes::Bytes;
use foldhash::HashMap;
use http_body_util::BodyExt as _;
use hyper::body::Body as _;
use parking_lot::Mutex;
use tokio::sync::Semaphore;

use crate::error::ApiError;

/// Bytes, or the largest permitted body if that is more.
const PER_USER: u64 = 256 << 20;
/// Bytes per permit of a budget (also the slack threshold for shrinking collected bodies).
const UNIT_BYTES: usize = 1 << 10;
const UNIT: u64 = UNIT_BYTES as u64;
/// Idle per-user budgets are retained until the map reaches this size.
const MAX_CACHED_USERS: usize = 1024;

/// The users who have a body here or wait for the memory for one, plus retained idle budgets.
#[derive(Default)]
pub struct Uploads(Mutex<HashMap<i64, Budget>>);

struct Budget {
    /// Serves in the order of arrival, so that a large body is not passed by small ones for ever.
    free: Arc<Semaphore>,
    uploads: usize,
}

/// A body. Dropping it gives its memory back.
pub(super) struct Upload<'a> {
    pub(super) bytes: Bytes,
    _share: Share<'a>,
}

/// A part of the user's budget; nothing while it waits.
struct Share<'a> {
    all: &'a Uploads,
    user: i64,
    free: Arc<Semaphore>,
    units: u32,
}

impl Uploads {
    /// Reads a body of at most `max` bytes, once the user's budget has room for all of it: in parts,
    /// several bodies could wait for each other.
    pub(super) async fn read(
        &self,
        user: i64,
        body: Body,
        max: u64,
    ) -> Result<Upload<'_>, ApiError> {
        // The `Content-Length`, if there is one.
        let length = body.size_hint().upper().unwrap_or(max);
        if length > max {
            return Err(ApiError::TooLarge);
        }
        let mut share = self.share(user, max);
        share.take(length).await?;
        let bytes = collect(body, usize::try_from(length).unwrap_or(usize::MAX)).await?;
        share.shrink(bytes.len() as u64);
        Ok(Upload {
            bytes,
            _share: share,
        })
    }

    fn share(&self, user: i64, max: u64) -> Share<'_> {
        let needed = units(PER_USER.max(max)) as usize;
        let mut users = self.0.lock();
        let free = if let Some(budget) = users.get_mut(&user) {
            // `Share::drop` returns permits before locking `users` and decrementing `uploads`,
            // so `available_permits()` equals the semaphore's full capacity while idle.
            if budget.uploads == 0 && budget.free.available_permits() < needed {
                budget.free = Arc::new(Semaphore::new(needed));
            }
            budget.uploads += 1;
            Arc::clone(&budget.free)
        } else {
            if users.len() >= MAX_CACHED_USERS {
                users.retain(|_, budget| budget.uploads > 0);
            }
            let free = Arc::new(Semaphore::new(needed));
            users.insert(
                user,
                Budget {
                    free: Arc::clone(&free),
                    uploads: 1,
                },
            );
            free
        };
        drop(users);
        Share {
            all: self,
            user,
            free,
            units: 0,
        }
    }

    #[cfg(test)]
    pub(super) fn is_unused(&self) -> bool {
        self.0.lock().values().all(|budget| budget.uploads == 0)
    }
}

/// Reads a body of at most `max` bytes into one buffer. Kept as they come, its frames would need far
/// more memory than their bytes: a client can send every byte in a chunk of its own.
async fn collect(mut body: Body, max: usize) -> Result<Bytes, ApiError> {
    let announced = body.size_hint().exact().map_or(0, |_| max);
    let mut bytes = Vec::with_capacity(announced);
    let mut first: Option<Bytes> = None;
    while let Some(frame) = body.frame().await {
        let frame =
            frame.map_err(|_| ApiError::InvalidRequest("The request body could not be read."))?;
        let Ok(data) = frame.into_data() else {
            continue; // trailers
        };
        if data.is_empty() {
            continue;
        }
        let used = bytes.len() + first.as_ref().map_or(0, Bytes::len);
        if data.len() > max - used {
            return Err(ApiError::TooLarge);
        }
        if announced == 0 && bytes.is_empty() {
            match first.take() {
                None => {
                    first = Some(data);
                    continue;
                }
                Some(head) => {
                    bytes = Vec::with_capacity(head.len() + data.len());
                    bytes.extend_from_slice(&head);
                }
            }
        }
        bytes.extend_from_slice(&data);
    }
    if let Some(head) = first {
        // Copy out of hyper's read slab so a retained request body does not pin it.
        return Ok(Bytes::copy_from_slice(&head));
    }
    // The budget keeps only what the text needs, ignoring slack within one permit quantum.
    if bytes.capacity() - bytes.len() > UNIT_BYTES {
        bytes.shrink_to_fit();
    }
    Ok(bytes.into())
}

impl Share<'_> {
    async fn take(&mut self, bytes: u64) -> Result<(), ApiError> {
        let units = units(bytes);
        let permit = self.free.acquire_many(units).await;
        permit.map_err(anyhow::Error::from)?.forget();
        self.units = units;
        Ok(())
    }

    /// Keeps only what `bytes` need: a body of unknown length has taken the maximum.
    fn shrink(&mut self, bytes: u64) {
        let unused = self.units.saturating_sub(units(bytes));
        self.units -= unused;
        self.free.add_permits(unused as usize);
    }
}

impl Drop for Share<'_> {
    fn drop(&mut self) {
        self.free.add_permits(self.units as usize);
        let mut users = self.all.0.lock();
        if let Some(budget) = users.get_mut(&self.user) {
            budget.uploads -= 1;
        }
    }
}

fn units(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(UNIT)).unwrap_or(u32::MAX)
}

#[cfg(test)]
mod tests {
    use std::{
        convert::Infallible,
        pin::{Pin, pin},
        task::{Context, Poll},
    };

    use futures_util::{FutureExt as _, stream};
    use http::HeaderMap;
    use http_body_util::StreamBody;
    use hyper::body::{Frame, SizeHint};
    use tokio::sync::oneshot;

    use super::*;

    const MIB: u64 = 1 << 20;

    /// A body of unknown length that is complete once something is sent.
    fn slow(text: &'static str) -> (oneshot::Sender<()>, Body) {
        let (sender, sent) = oneshot::channel();
        let piece = stream::once(async move {
            let _ = sent.await;
            Ok::<_, Infallible>(text)
        });
        (sender, Body::from_stream(piece))
    }

    fn uploads(all: &Uploads, user: i64) -> usize {
        all.0.lock().get(&user).map_or(0, |budget| budget.uploads)
    }

    #[tokio::test]
    async fn bodies_of_a_user_wait_for_memory_in_their_order() {
        let all = Uploads::default();
        // Each may take 100 of the 256 MiB, because nobody knows better.
        let read = |body| Box::pin(all.read(1, body, 100 * MIB));
        let (finish_first, first) = slow("first");
        let (_leaves, second) = slow("second");
        let (finish_third, third) = slow("third");
        let (mut first, mut second, mut third) = (read(first), read(second), read(third));
        assert!(first.as_mut().now_or_never().is_none());
        assert!(second.as_mut().now_or_never().is_none());
        finish_third.send(()).expect("the body is there");
        assert!(third.as_mut().now_or_never().is_none(), "300 MiB");
        // There is room for this one, but it is not its turn.
        let mut small = read(Body::from("small"));
        assert!(small.as_mut().now_or_never().is_none());
        let mut other = pin!(all.read(2, Body::from("other"), 100 * MIB));
        let other = other.as_mut().now_or_never().expect("a budget of its own");
        assert_eq!(uploads(&all, 2), 1);
        drop(other);
        assert_eq!(uploads(&all, 2), 0);

        // Its real size is known now, and it is still here.
        finish_first.send(()).expect("the body is there");
        let first = first.await.expect("a body");
        assert_eq!(first.bytes, "first");
        let third = third.as_mut().now_or_never().expect("its turn");
        assert_eq!(third.expect("a body").bytes, "third");
        let small = small.as_mut().now_or_never().expect("its turn");
        assert_eq!(small.expect("a body").bytes, "small");

        // One that leaves while it is read, and one while it waits.
        let (_never, large) = slow("");
        let mut large = Box::pin(all.read(1, large, 156 * MIB));
        assert!(large.as_mut().now_or_never().is_none());
        assert_eq!(uploads(&all, 1), 3);
        drop(large);
        drop(second);
        let budget = Arc::clone(&all.0.lock()[&1].free);
        assert_eq!(budget.available_permits() as u64, 256 * 1024 - 1);
        drop(first);
        assert!(all.is_unused());
    }

    /// Says how long it is and must not be read.
    struct Announced(u64);

    impl hyper::body::Body for Announced {
        type Data = Bytes;
        type Error = Infallible;

        fn poll_frame(
            self: Pin<&mut Self>,
            _: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Bytes>, Infallible>>> {
            panic!("it was read")
        }

        fn size_hint(&self) -> SizeHint {
            SizeHint::with_exact(self.0)
        }
    }

    #[tokio::test]
    async fn a_body_has_at_most_the_permitted_size() {
        let all = Uploads::default();
        let pieces = || Body::from_stream(stream::iter(["123", "45"].map(Ok::<_, Infallible>)));
        for (case, body) in [
            ("announced", Body::new(Announced(5))),
            (
                "first frame too long",
                Body::from_stream(stream::iter([Ok::<_, Infallible>("12345")])),
            ),
            ("too long", pieces()),
        ] {
            let result = all.read(1, body, 4).await;
            assert!(matches!(result, Err(ApiError::TooLarge)), "{case}");
        }
        // The budget has room for the largest permitted body, whatever that is.
        for max in [5, 300 * MIB] {
            let body = all.read(1, pieces(), max).now_or_never();
            let body = body.unwrap_or_else(|| panic!("no room for {max}"));
            assert_eq!(body.expect("a body").bytes, "12345");
        }
        assert!(all.is_unused());
    }

    #[tokio::test]
    async fn chunked_collect_copies_single_frames_and_guards_shrink_by_unit() {
        // Empty chunked stream (empty data frame and trailer frame) allocates nothing.
        let empty = Body::new(StreamBody::new(stream::iter([
            Ok::<_, Infallible>(Frame::data(Bytes::new())),
            Ok(Frame::trailers(HeaderMap::new())),
        ])));
        let out = collect(empty, 1024).await.expect("empty body");
        assert!(out.is_empty());
        assert_eq!(Vec::from(out).capacity(), 0);

        // Single non-empty chunked frame copies off the source slab.
        let slab = Bytes::from(vec![b'x'; 2048]);
        let frame = slab.slice(0..512);
        let single = Body::from_stream(stream::iter([Ok::<_, Infallible>(frame)]));
        let out = collect(single, 4096).await.expect("single frame");
        assert_eq!(out.as_ref(), &[b'x'; 512]);
        assert_ne!(out.as_ptr(), slab.as_ptr(), "must not pin source slab");
        assert_eq!(Vec::from(out).capacity(), 512);

        // Leading empty frame is skipped so the two-frame body fits without slack.
        let two = Body::from_stream(stream::iter(
            [
                Bytes::new(),
                Bytes::from(vec![b'a'; 700]),
                Bytes::from(vec![b'b'; 300]),
            ]
            .into_iter()
            .map(Ok::<_, Infallible>),
        ));
        let out = collect(two, 4096).await.expect("two frames");
        assert_eq!(out.len(), 1000);
        assert_eq!(Vec::from(out).capacity(), 1000);

        // Three equal frames: slack == UNIT (1024) stays unshrunk; slack == UNIT + 1 (1025) shrinks.
        for (chunk_len, expected_shrunk) in [(1024usize, false), (1025usize, true)] {
            let body = Body::from_stream(stream::iter(
                (0..3).map(move |_| Ok::<_, Infallible>(Bytes::from(vec![b'z'; chunk_len]))),
            ));
            let out = collect(body, 8192).await.expect("three frames");
            let len = chunk_len * 3;
            assert_eq!(out.len(), len, "chunk_len={chunk_len}");
            let cap = Vec::from(out).capacity();
            let is_expected = (expected_shrunk && cap == len)
                || (!expected_shrunk && cap > len && cap - len <= UNIT_BYTES);
            assert!(is_expected, "chunk_len={chunk_len}, cap={cap}, len={len}");
        }
    }

    #[tokio::test]
    async fn idle_budgets_are_reused_upgraded_and_pruned() {
        let all = Uploads::default();
        let sem = |user| Arc::clone(&all.0.lock()[&user].free);

        // 0 <-> 1 cycle reuses the same Arc<Semaphore>.
        let first = all.read(1, Body::from("a"), 100).await.expect("first");
        let sem1 = sem(1);
        drop(first);
        assert_eq!(uploads(&all, 1), 0);
        assert!(all.is_unused());

        let second = all.read(1, Body::from("b"), 100).await.expect("second");
        assert!(Arc::ptr_eq(&sem1, &sem(1)), "idle budget reused");
        drop(second);

        // Idle budget is replaced when a larger max arrives (available permits < needed).
        let bigger = all
            .read(1, Body::from("c"), 300 * MIB)
            .await
            .expect("bigger");
        let sem3 = sem(1);
        assert!(!Arc::ptr_eq(&sem1, &sem3), "idle budget replaced");
        drop(bigger);
        assert_eq!(sem3.available_permits(), units(300 * MIB) as usize);

        // Idle budget is kept when a smaller max arrives (available permits >= needed).
        let smaller = all.read(1, Body::from("d"), 100).await.expect("smaller");
        assert!(Arc::ptr_eq(&sem3, &sem(1)), "larger idle budget reused");
        drop(smaller);

        // Active budget is not replaced even when a larger max arrives.
        let active = all.share(2, 100);
        let active_sem = sem(2);
        let concurrent = all.share(2, 300 * MIB);
        assert!(Arc::ptr_eq(&active_sem, &sem(2)));
        drop(concurrent);
        drop(active);
        assert_eq!(active_sem.available_permits(), units(PER_USER) as usize);

        // At MAX_CACHED_USERS, inserting a new user prunes idle entries but keeps active ones.
        let limit = i64::try_from(MAX_CACHED_USERS).expect("fits");
        let pruned = Uploads::default();
        let active_user = pruned.share(0, 100);
        for user in 1..limit {
            drop(pruned.share(user, 100));
        }
        assert_eq!(pruned.0.lock().len(), MAX_CACHED_USERS);
        let newcomer = pruned.share(limit, 100);
        {
            let users = pruned.0.lock();
            assert_eq!(users.len(), 2);
            assert_eq!(users.get(&0).map(|b| b.uploads), Some(1));
            assert_eq!(users.get(&limit).map(|b| b.uploads), Some(1));
        }
        drop(newcomer);
        drop(active_user);
        assert!(pruned.is_unused());

        // When every cached user is active, pruning evicts none of them.
        let all_active = Uploads::default();
        let held: Vec<_> = (0..limit).map(|user| all_active.share(user, 100)).collect();
        let extra = all_active.share(limit, 100);
        assert_eq!(all_active.0.lock().len(), MAX_CACHED_USERS + 1);
        drop(extra);
        drop(held);
        assert!(all_active.is_unused());
    }
}
