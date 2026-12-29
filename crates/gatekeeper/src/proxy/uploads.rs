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
/// Bytes per permit of a budget.
const UNIT: u64 = 1 << 10;

/// The users who have a body here or wait for the memory for one.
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
        let mut users = self.0.lock();
        let budget = users.entry(user).or_insert_with(|| Budget {
            free: Arc::new(Semaphore::new(units(PER_USER.max(max)) as usize)),
            uploads: 0,
        });
        budget.uploads += 1;
        let free = Arc::clone(&budget.free);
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
        self.0.lock().is_empty()
    }
}

/// Reads a body of at most `max` bytes into one buffer. Kept as they come, its frames would need far
/// more memory than their bytes: a client can send every byte in a chunk of its own.
async fn collect(mut body: Body, max: usize) -> Result<Bytes, ApiError> {
    let announced = body.size_hint().exact().map_or(0, |_| max);
    let mut bytes = Vec::with_capacity(announced);
    while let Some(frame) = body.frame().await {
        let frame =
            frame.map_err(|_| ApiError::InvalidRequest("The request body could not be read."))?;
        let Ok(data) = frame.into_data() else {
            continue; // trailers
        };
        if data.len() > max - bytes.len() {
            return Err(ApiError::TooLarge);
        }
        bytes.extend_from_slice(&data);
    }
    // The budget keeps only what the text needs.
    bytes.shrink_to_fit();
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
            if budget.uploads == 0 {
                users.remove(&self.user);
            }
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
}
