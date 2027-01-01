//! Reads request bodies. Memory is bounded per user, per realm and across the server; decoded bytes
//! per user are limited by a token bucket; stalled bodies time out.

use std::{
    io, mem,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, Waker, ready},
    time::Duration,
};

use axum::body::Body;
use bytes::Bytes;
use foldhash::HashMap;
use futures_util::{FutureExt as _, future::BoxFuture};
use http_body_util::BodyExt as _;
use hyper::body::{Body as _, Frame, SizeHint};
use parking_lot::Mutex;
use reqwest::{RequestBuilder, Response};
use tokio::{
    sync::{AcquireError, OwnedSemaphorePermit, Semaphore},
    time::{Instant, timeout, timeout_at},
};
use tokio_util::sync::PollSemaphore;

use super::{body, off_runtime};
use crate::{error::ApiError, state::both_permits};

/// Bytes per user, or the largest permitted body if that is more.
const PER_USER: u64 = 256 << 20;
/// Bytes per permit of a budget (also the slack threshold for shrinking collected bodies).
const UNIT_BYTES: usize = 1 << 10;
const UNIT: u64 = UNIT_BYTES as u64;
/// Budgets of users without a body or a debt are retained until the map reaches this size.
const MAX_CACHED_USERS: usize = 1024;
/// Maximum combined wait for the realm and server budgets.
const SHARED_WAIT: Duration = Duration::from_secs(10);
/// Sustained rate of decoded request bytes per user: 64 MiB/s in 1 KiB units.
const RATE_UNITS_PER_SEC: u32 = 64 << 10;
/// Burst of decoded request bytes per user, or twice `max` if that is more.
const BURST_BYTES: u64 = 512 << 20;
/// What a frame costs beside its bytes: a client can send every byte in a chunk of its own, and the
/// time for one (1.7 us) is that of about 115 bytes at the sustained rate.
const FRAME_BYTES: u64 = 128;
/// How long reading a body waits for the first non-empty frame before giving up.
const FIRST_BYTE_WAIT: Duration = Duration::from_secs(5);
/// Every this long while reading a body must bring [`PROGRESS_BYTES`] or the end.
const PROGRESS_WINDOW: Duration = Duration::from_secs(30);
const PROGRESS_BYTES: usize = 256 << 10;
/// Initial reservation for a body of unknown length, grown in doubling steps up to `max`.
const INITIAL_UNKNOWN_RESERVE: u64 = 1 << 20;
const BODY_UNREADABLE: &str = "The request body could not be read.";
/// A body of so many bytes goes out whole, zero-copy.
const SMALL: usize = 256 << 10;
/// Larger bodies are sent in copies of at most `PIECE` with up to `IN_FLIGHT_PIECES` in flight.
/// Their product (`384 KiB`) must stay below hyper's `408 KiB` HTTP/1 `DEFAULT_MAX_BUFFER_SIZE`,
/// or hyper stops calling `poll_frame` when the socket stalls and `Try::drop` cannot abort it.
const PIECE: usize = 192 << 10;
const IN_FLIGHT_PIECES: u32 = 2;
/// How long a request may take to end once its body was cut. The error is there at once, unless the
/// request waits for something else, such as the window of HTTP/2.
const CUT_TIME: Duration = Duration::from_secs(1);

/// A memory semaphore sized in [`UNIT`] permits for `bytes`.
pub fn memory(bytes: u64) -> Arc<Semaphore> {
    Arc::new(Semaphore::new(units(bytes) as usize))
}

/// Request-body budgets of one realm, sharing `server` with all other realms.
pub struct Uploads {
    /// The largest permitted body, in bytes.
    max: u64,
    /// Burst allowance of the per-user decoded-byte bucket, in refill time.
    burst: Duration,
    users: Mutex<HashMap<i64, Budget>>,
    /// Of all users of the realm.
    realm: Arc<Semaphore>,
    /// Of all realms.
    server: Arc<Semaphore>,
}

struct Budget {
    /// Serves in the order of arrival, so that a large body is not passed by small ones for ever.
    free: Arc<Semaphore>,
    /// When the bytes this user has sent are paid off at 64 MiB/s.
    sent_until: Instant,
}

/// A body. Its memory counts as taken until this and every copy of the bytes are dropped.
pub(super) struct Upload {
    pub(super) bytes: Bytes,
    memory: Memory,
}

/// Permits of the user, the realm and the server. Type-erased so holding an [`Upload`] does not
/// trigger `significant_drop_tightening` across every caller that keeps the body alive.
type Memory = Arc<dyn Send + Sync>;

/// Bytes kept alive with a guard: the request's memory permits, or an in-flight piece's permit.
struct Held<B, G> {
    bytes: B,
    _guard: G,
}

/// Memory reserved for one in-flight read across user, realm and server in that order.
struct Reserve<'a> {
    user: &'a Arc<Semaphore>,
    realm: &'a Arc<Semaphore>,
    server: &'a Arc<Semaphore>,
    permits: [OwnedSemaphorePermit; 3],
    /// Reserved capacity in [`UNIT`] permits.
    reserved: u32,
    /// Upper bound in [`UNIT`] permits.
    max_units: u32,
}

/// A body on its way to an endpoint. hyper closes a connection only after it has written all it has,
/// unless the body returns an error. For that it has to ask for more: a larger body goes out in
/// copies of at most [`PIECE`] with up to [`IN_FLIGHT_PIECES`] in flight, and the last byte alone
/// after they drain. A body up to [`SMALL`] goes out whole, zero-copy.
pub(super) struct Sending {
    shared: Arc<Shared>,
    /// How much of the body hyper has not got yet.
    left: usize,
    /// `None` for `<= SMALL`. For larger bodies, holds [`IN_FLIGHT_PIECES`] permits; closed when
    /// the [`Try`] ends.
    turn: Option<PollSemaphore>,
}

struct Shared {
    rest: Mutex<Rest>,
    /// Set by [`Try::take_back`] so [`Sending::poll_frame`] avoids locking `rest` twice.
    taken: AtomicBool,
    is_sent: Arc<AtomicBool>,
}

struct Rest {
    /// Empty before its time once the body was taken back.
    bytes: Bytes,
    /// Set when the whole body has been handed to hyper, so [`Try::drop`] skips `CUT_TIME`.
    done: bool,
    /// Set when the [`Try`] drops.
    closed: bool,
    /// Woken when the [`Try`] drops after a small body was taken back before hyper polled it.
    waker: Option<Waker>,
}

/// One try to send a body. Its end frees what hyper has not got yet and closes the connection.
pub(super) struct Try {
    shared: Arc<Shared>,
    turn: Option<Arc<Semaphore>>,
    /// Until it is answered. Locked only because a [`Try`] has to be `Sync`.
    request: Mutex<Option<BoxFuture<'static, reqwest::Result<Response>>>>,
}

/// What a request has sent. The user is charged for it on drop, however the reading ends.
struct Sent<'a> {
    all: &'a Uploads,
    user: i64,
    bytes: u64,
}

impl Uploads {
    pub fn new(max: u64, of_realm: u64, server: Arc<Semaphore>) -> Self {
        Self {
            max,
            burst: time_for(BURST_BYTES.max(max.saturating_mul(2))),
            users: Mutex::new(HashMap::default()),
            realm: memory(of_realm.max(max)),
            server,
        }
    }

    /// Reads a body of at most `self.max` bytes after reserving user, realm and server memory in
    /// that order and checking the user's decoded-byte bucket. Unknown-length bodies start at
    /// [`INITIAL_UNKNOWN_RESERVE`] and grow as bytes arrive.
    pub(super) async fn read(&self, user: i64, body: Body) -> Result<Upload, ApiError> {
        let announced = body.size_hint().upper();
        let max_bytes = announced.unwrap_or(self.max);
        if max_bytes > self.max {
            return Err(ApiError::TooLarge);
        }
        let initial_bytes = announced.unwrap_or_else(|| INITIAL_UNKNOWN_RESERVE.min(self.max));
        let initial_units = units(initial_bytes);
        let announced_bytes = announced.unwrap_or(0);
        let free = self.budget_and_check(user, announced_bytes)?;
        let (own, waited) = acquire_detect_wait(&free, initial_units)
            .await
            .map_err(anyhow::Error::from)?;
        if waited {
            self.check_bucket(user, announced_bytes)?;
        }
        let [realm, server] = timeout(
            SHARED_WAIT,
            both_permits(&self.realm, &self.server, initial_units),
        )
        .await
        .map_err(|_| ApiError::ServerBusy)?
        .map_err(anyhow::Error::from)?;
        let mut reserve = Reserve {
            user: &free,
            realm: &self.realm,
            server: &self.server,
            permits: [own, realm, server],
            reserved: initial_units,
            max_units: units(max_bytes),
        };

        let max_len = usize::try_from(max_bytes).unwrap_or(usize::MAX);
        // `sent` drops before `reserve`, so whoever gets those permits finds the user charged.
        let bytes = {
            let mut sent = Sent {
                all: self,
                user,
                bytes: 0,
            };
            collect(body, max_len, &mut sent.bytes, &mut reserve).await?
        };
        let used = bytes.len() as u64;
        Ok(Upload::new(bytes, reserve.trim(used)))
    }

    fn budget_and_check(&self, user: i64, announced: u64) -> Result<Arc<Semaphore>, ApiError> {
        let now = Instant::now();
        let mut users = self.users.lock();
        let sent_until = users.get(&user).map_or(now, |budget| budget.sent_until);
        self.check_wait(sent_until, now, announced)?;
        let free = self.insert_budget(&mut users, user, now);
        drop(users);
        Ok(free)
    }

    fn check_bucket(&self, user: i64, announced: u64) -> Result<(), ApiError> {
        let now = Instant::now();
        let sent_until = self
            .users
            .lock()
            .get(&user)
            .map_or(now, |budget| budget.sent_until);
        self.check_wait(sent_until, now, announced)
    }

    fn check_wait(
        &self,
        sent_until: Instant,
        now: Instant,
        announced: u64,
    ) -> Result<(), ApiError> {
        let needed = sent_until.max(now) + time_for(announced);
        let wait = needed.saturating_duration_since(now + self.burst);
        if !wait.is_zero() {
            return Err(ApiError::TooMuchSent { retry_in: wait });
        }
        Ok(())
    }

    fn insert_budget(
        &self,
        users: &mut HashMap<i64, Budget>,
        user: i64,
        now: Instant,
    ) -> Arc<Semaphore> {
        if users.len() >= MAX_CACHED_USERS && !users.contains_key(&user) {
            users.retain(|_, budget| budget.is_in_use() || budget.sent_until > now);
        }
        let budget = users.entry(user).or_insert_with(|| Budget {
            free: memory(PER_USER.max(self.max)),
            sent_until: now,
        });
        Arc::clone(&budget.free)
    }

    #[cfg(test)]
    fn budget(&self, user: i64) -> Arc<Semaphore> {
        let mut users = self.users.lock();
        self.insert_budget(&mut users, user, Instant::now())
    }

    #[cfg(test)]
    pub(super) fn is_unused(&self) -> bool {
        !self.users.lock().values().any(Budget::is_in_use)
    }
}

impl Budget {
    /// Every permit and everybody who waits for one holds the semaphore too.
    fn is_in_use(&self) -> bool {
        Arc::strong_count(&self.free) > 1
    }
}

impl Upload {
    fn new(bytes: Bytes, permits: [OwnedSemaphorePermit; 3]) -> Self {
        let memory: Memory = Arc::new(permits);
        Self {
            bytes: Held::share(bytes, Arc::clone(&memory)),
            memory,
        }
    }

    /// The bytes to send for `body`, which was parsed from this. Whoever has them holds the memory
    /// of the request.
    pub(super) fn render(
        &self,
        body: &body::Body<'_>,
        upstream_name: &str,
    ) -> Result<Bytes, ApiError> {
        if body.is_unchanged(upstream_name) {
            return body.render(upstream_name);
        }
        let bytes = off_runtime(self.bytes.len(), || body.render(upstream_name))?;
        Ok(Held::share(bytes, Arc::clone(&self.memory)))
    }
}

impl<B, G> Held<B, G> {
    fn share(bytes: B, guard: G) -> Bytes
    where
        B: AsRef<[u8]> + Send + 'static,
        G: Send + 'static,
    {
        Bytes::from_owner(Self {
            bytes,
            _guard: guard,
        })
    }
}

impl<B: AsRef<[u8]>, G> AsRef<[u8]> for Held<B, G> {
    fn as_ref(&self) -> &[u8] {
        self.bytes.as_ref()
    }
}

impl Reserve<'_> {
    /// Grows the reservation in user -> realm -> server order with `SHARED_WAIT` so stalled
    /// unknown-length streams cannot deadlock on the user, realm or server pool.
    async fn grow(&mut self, needed: u32) -> Result<(), ApiError> {
        if needed <= self.reserved {
            return Ok(());
        }
        let target = self
            .reserved
            .saturating_mul(2)
            .max(needed)
            .min(self.max_units);
        let extra = target - self.reserved;
        let more = timeout(SHARED_WAIT, async {
            let own = Arc::clone(self.user)
                .acquire_many_owned(extra)
                .await
                .map_err(anyhow::Error::from)?;
            let [realm, server] = both_permits(self.realm, self.server, extra)
                .await
                .map_err(anyhow::Error::from)?;
            Ok::<_, anyhow::Error>([own, realm, server])
        })
        .await
        .map_err(|_| ApiError::ServerBusy)??;
        for (permit, added) in self.permits.iter_mut().zip(more) {
            permit.merge(added);
        }
        self.reserved = target;
        Ok(())
    }

    fn trim(self, used_bytes: u64) -> [OwnedSemaphorePermit; 3] {
        let unused = self.reserved.saturating_sub(units(used_bytes)) as usize;
        self.permits.map(|mut permit| {
            drop(permit.split(unused));
            permit
        })
    }
}

impl Sending {
    /// `is_sent` is set when there is a connection that asks for the bytes.
    pub(super) fn new(bytes: Bytes, is_sent: Arc<AtomicBool>) -> (Self, Try) {
        let left = bytes.len();
        let is_small = left <= SMALL;
        let shared = Arc::new(Shared {
            rest: Mutex::new(Rest {
                bytes,
                done: left == 0,
                closed: false,
                waker: None,
            }),
            taken: AtomicBool::new(false),
            is_sent,
        });
        let turn = (!is_small).then(|| Arc::new(Semaphore::new(IN_FLIGHT_PIECES as usize)));
        let sending = Self {
            shared: Arc::clone(&shared),
            left,
            turn: turn.as_ref().map(|t| PollSemaphore::new(Arc::clone(t))),
        };
        let this_try = Try {
            shared,
            turn,
            request: Mutex::default(),
        };
        (sending, this_try)
    }
}

impl hyper::body::Body for Sending {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        let Self { shared, left, turn } = self.get_mut();
        if *left == 0 {
            return Poll::Ready(None);
        }
        shared.is_sent.store(true, Ordering::Release);
        let Some(turn) = turn.as_mut() else {
            let mut rest = shared.rest.lock();
            if rest.closed {
                return Poll::Ready(Some(Err(io::Error::other("the try is over"))));
            }
            if rest.bytes.is_empty() {
                rest.waker = Some(cx.waker().clone());
                return Poll::Pending;
            }
            let piece = mem::take(&mut rest.bytes);
            rest.done = true;
            drop(rest);
            *left = 0;
            return Poll::Ready(Some(Ok(Frame::data(piece))));
        };
        loop {
            // Taken back: wait for more permits than exist, so for the end of the try.
            // The final byte acquires all permits so prior pieces have been written first.
            let turns = if shared.taken.load(Ordering::Acquire) {
                IN_FLIGHT_PIECES + 1
            } else if *left == 1 {
                IN_FLIGHT_PIECES
            } else {
                1
            };
            let Some(permit) = ready!(turn.poll_acquire_many(cx, turns)) else {
                return Poll::Ready(Some(Err(io::Error::other("the try is over"))));
            };
            let Some(piece) = shared.rest.lock().take_piece(left) else {
                continue; // taken back just now
            };
            let piece = Held::share(piece.to_vec(), permit);
            return Poll::Ready(Some(Ok(Frame::data(piece))));
        }
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left as u64)
    }
}

impl Rest {
    fn take_piece(&mut self, left: &mut usize) -> Option<Bytes> {
        let length = match *left - 1 {
            0 => 1,
            before => before.min(PIECE),
        };
        let length = length.min(self.bytes.len());
        if length == 0 {
            return None;
        }
        let piece = if length == self.bytes.len() {
            mem::take(&mut self.bytes)
        } else {
            self.bytes.split_to(length)
        };
        *left -= piece.len();
        if *left == 0 {
            self.done = true;
        }
        Some(piece)
    }
}

impl Try {
    /// Sends the request with the body of this try.
    pub(super) async fn send(&mut self, request: RequestBuilder) -> reqwest::Result<Response> {
        let pending = self.request.get_mut();
        let answer = pending.insert(request.send().boxed()).await;
        *pending = None;
        answer
    }

    /// Frees what hyper has not got yet. The connection stays, for the rest of the answer.
    pub(super) fn take_back(&self) -> Bytes {
        let mut rest = self.shared.rest.lock();
        self.shared.taken.store(true, Ordering::Release);
        mem::take(&mut rest.bytes)
    }
}

impl Drop for Try {
    fn drop(&mut self) {
        let (bytes, done, waker) = {
            let mut rest = self.shared.rest.lock();
            rest.closed = true;
            (mem::take(&mut rest.bytes), rest.done, rest.waker.take())
        };
        drop(bytes);
        if let Some(waker) = waker {
            waker.wake();
        }
        if let Some(turn) = &self.turn {
            turn.close();
        }
        // hyper does not ask for the body of a request that is dropped, so this one first has to end
        // with the error. One that already got its whole body, waits for a connection, or only
        // waits for the answer needs no error.
        let has_body = Arc::strong_count(&self.shared) > 1;
        if let Some(request) = self.request.get_mut().take()
            && has_body
            && !done
            && self.shared.is_sent.load(Ordering::Acquire)
        {
            // Detached: it holds nothing but the connection, and ends after this time at the latest.
            tokio::spawn(timeout(CUT_TIME, request));
        }
    }
}

impl Drop for Sent<'_> {
    fn drop(&mut self) {
        let now = Instant::now();
        if let Some(budget) = self.all.users.lock().get_mut(&self.user) {
            budget.sent_until = budget.sent_until.max(now) + time_for(self.bytes);
        }
    }
}

/// Reads a body of at most `max` bytes into one buffer. Kept as they come, its frames would need far
/// more memory than their bytes: a client can send every byte in a chunk of its own. The first
/// non-empty frame must arrive within [`FIRST_BYTE_WAIT`], and after that every 30 s must bring at
/// least 256 KiB or the end of the body. `read` counts what the user pays for.
async fn collect(
    mut body: Body,
    max: usize,
    read: &mut u64,
    reserve: &mut Reserve<'_>,
) -> Result<Bytes, ApiError> {
    let announced = body.size_hint().exact().map_or(0, |_| max);
    let mut bytes = Vec::with_capacity(announced);
    let mut first: Option<Bytes> = None;
    let start = Instant::now();
    let mut deadline = start + FIRST_BYTE_WAIT;
    let mut started = false;
    let mut progress = 0usize;
    while let Some(frame) = timeout_at(deadline, body.frame())
        .await
        .map_err(|_| ApiError::InvalidRequest(BODY_UNREADABLE))?
    {
        let frame = frame.map_err(|_| ApiError::InvalidRequest(BODY_UNREADABLE))?;
        let Ok(data) = frame.into_data() else {
            continue; // trailers
        };
        *read = read.saturating_add(data.len() as u64 + FRAME_BYTES);
        if data.is_empty() {
            continue;
        }
        let used = bytes.len() + first.as_ref().map_or(0, Bytes::len);
        if data.len() > max - used {
            return Err(ApiError::TooLarge);
        }
        reserve.grow(units((used + data.len()) as u64)).await?;
        if !started {
            started = true;
            deadline = start + PROGRESS_WINDOW;
        }
        progress = progress.saturating_add(data.len());
        if progress >= PROGRESS_BYTES {
            progress = 0;
            deadline = Instant::now() + PROGRESS_WINDOW;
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

/// Acquires `n` permits in FIFO order and reports whether the call had to wait.
async fn acquire_detect_wait(
    sem: &Arc<Semaphore>,
    n: u32,
) -> Result<(OwnedSemaphorePermit, bool), AcquireError> {
    let mut fut = std::pin::pin!(Arc::clone(sem).acquire_many_owned(n));
    let mut waited = false;
    std::future::poll_fn(|cx| match fut.as_mut().poll(cx) {
        Poll::Ready(res) => Poll::Ready(res.map(|permit| (permit, waited))),
        Poll::Pending => {
            waited = true;
            Poll::Pending
        }
    })
    .await
}

fn units(bytes: u64) -> u32 {
    u32::try_from(bytes.div_ceil(UNIT)).unwrap_or(u32::MAX)
}

/// 1 KiB permits; 64 MiB/s are 65,536 of them.
fn time_for(bytes: u64) -> Duration {
    Duration::from_secs(u64::from(units(bytes))) / RATE_UNITS_PER_SEC
}

#[cfg(test)]
mod tests {
    use std::{
        convert::Infallible,
        io,
        pin::Pin,
        task::{Context, Poll},
    };

    use futures_util::{StreamExt as _, stream};
    use http::{HeaderMap, Response, header::CONTENT_LENGTH};
    use http_body_util::{Full, StreamBody};
    use hyper::{
        body::Incoming,
        server::conn::{http1, http2},
        service::service_fn,
    };
    use hyper_util::rt::{TokioExecutor, TokioIo};
    use tokio::{
        net::{TcpListener, TcpStream},
        runtime::Handle,
        sync::{mpsc, oneshot},
        time::{advance, pause, sleep, sleep_until},
    };

    use super::*;
    use crate::{
        catalog::Api,
        proxy::ProxyState,
        server::testing::{self, until},
    };

    const MIB: u64 = 1 << 20;

    /// All in MiB.
    fn uploads(max: u64, of_realm: u64, of_server: u64) -> Uploads {
        Uploads::new(max * MIB, of_realm * MIB, memory(of_server * MIB))
    }

    /// KiB that are free for the user, the realm and the server.
    fn free(all: &Uploads, user: i64) -> [usize; 3] {
        let budget = all.budget(user);
        [&budget, &all.realm, &all.server].map(|budget| budget.available_permits())
    }

    fn mib() -> Bytes {
        vec![b'a'; 1 << 20].into()
    }

    /// Reads 1 MiB without a wait.
    fn read_now(all: &Uploads, user: i64) -> Upload {
        let upload = all.read(user, mib().into()).now_or_never();
        upload.expect("there is room").expect("a body")
    }

    /// Announces `upper` bytes without `exact`, so `Uploads::read` reserves `upper` while
    /// `collect` allocates only what arrives.
    struct UpperAnnounced<B> {
        inner: B,
        upper: u64,
    }

    impl<B: hyper::body::Body + Unpin> hyper::body::Body for UpperAnnounced<B> {
        type Data = B::Data;
        type Error = B::Error;

        fn poll_frame(
            mut self: Pin<&mut Self>,
            cx: &mut Context<'_>,
        ) -> Poll<Option<Result<Frame<Self::Data>, Self::Error>>> {
            Pin::new(&mut self.inner).poll_frame(cx)
        }

        fn size_hint(&self) -> SizeHint {
            let mut hint = SizeHint::new();
            hint.set_upper(self.upper);
            hint
        }
    }

    /// A body announcing `size` bytes that completes once something is sent.
    fn slow(size: u64, text: &'static str) -> (oneshot::Sender<()>, Body) {
        let (sender, sent) = oneshot::channel();
        let piece = stream::once(async move {
            let _ = sent.await;
            Ok::<_, Infallible>(text)
        });
        let inner = Body::from_stream(piece);
        (sender, Body::new(UpperAnnounced { inner, upper: size }))
    }

    #[tokio::test]
    async fn bodies_of_a_user_wait_for_memory_in_their_order() {
        // Each body announces 100 of the user's 256 MiB.
        let all = uploads(100, 1024, 2048);
        let full = free(&all, 1);
        let (finish_first, first) = slow(100 * MIB, "first");
        let (_leaves, second) = slow(100 * MIB, "second");
        let (finish_third, third) = slow(100 * MIB, "third");
        let read = |body| Box::pin(all.read(1, body));
        let (mut first, mut second, mut third) = (read(first), read(second), read(third));
        assert!(first.as_mut().now_or_never().is_none());
        assert!(second.as_mut().now_or_never().is_none());
        finish_third.send(()).expect("the body is there");
        assert!(third.as_mut().now_or_never().is_none(), "300 MiB");
        // There is room for these, but it is not their turn.
        let mut small = read(Body::from("small"));
        assert!(small.as_mut().now_or_never().is_none());
        let mut leaves = read(Body::from("leaves"));
        assert!(leaves.as_mut().now_or_never().is_none());
        drop(leaves);
        read_now(&all, 2); // has a budget of its own

        // Its real size is known now, and it is still here.
        finish_first.send(()).expect("the body is there");
        let first = first.await.expect("a body");
        assert_eq!(first.bytes, "first");
        let third = third.as_mut().now_or_never().expect("its turn");
        assert_eq!(third.expect("a body").bytes, "third");
        let small = small.as_mut().now_or_never().expect("its turn");
        assert_eq!(small.expect("a body").bytes, "small");

        drop(second); // while it is read
        assert_eq!(free(&all, 1), full.map(|free| free - 1));
        drop(first);
        assert_eq!(free(&all, 1), full);
        assert!(all.is_unused());
    }

    #[tokio::test]
    async fn memory_stays_taken_while_anybody_has_the_bytes() {
        let all = uploads(1, 2, 4);
        let full = free(&all, 1);
        for (upstream_name, is_shared) in [("m", true), ("other", false)] {
            let upload = all.read(1, Body::from(r#"{"model":"m"}"#)).await;
            let upload = upload.expect("a body");
            let body = body::Body::parse(&upload.bytes, Api::Chat).expect("valid");
            // For two endpoints, the first of which has not read all when it fails.
            let [first, second] =
                [(); 2].map(|()| upload.render(&body, upstream_name).expect("renders"));
            let is_same = first.as_ptr() == upload.bytes.as_ptr();
            assert_eq!(is_same, is_shared, "{upstream_name}");
            drop(upload);
            drop(first);
            let taken = full.map(|free| free - 1);
            assert_eq!(free(&all, 1), taken, "{upstream_name}");
            assert!(!all.is_unused(), "{upstream_name}");
            drop(second);
            assert_eq!(free(&all, 1), full, "{upstream_name}");
            assert!(all.is_unused(), "{upstream_name}");
        }
    }

    struct FlagWaker(AtomicBool);

    impl std::task::Wake for FlagWaker {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Release);
        }
    }

    #[test]
    fn each_piece_of_a_body_waits_for_the_one_before_or_the_end_of_the_try() {
        let new = |len| Sending::new(vec![b'a'; len].into(), Arc::default());
        let next = |body: &mut Sending| body.frame().now_or_never();

        // Larger bodies pipeline up to IN_FLIGHT_PIECES; the final byte waits until all drain.
        let (mut body, _try) = new((IN_FLIGHT_PIECES as usize + 1) * PIECE);
        let mut held = Vec::new();
        for _ in 0..IN_FLIGHT_PIECES {
            let frame = next(&mut body).expect("pipelined").expect("more");
            let frame = frame.expect("a piece");
            assert_eq!(frame.data_ref().map(Bytes::len), Some(PIECE));
            held.push(frame);
        }
        assert!(next(&mut body).is_none(), "in-flight cap reached");
        drop(held.remove(0));
        let fifth = next(&mut body).expect("slot freed").expect("more");
        let fifth = fifth.expect("a piece");
        assert_eq!(fifth.data_ref().map(Bytes::len), Some(PIECE - 1));
        held.push(fifth);
        assert!(next(&mut body).is_none(), "last byte waits for all");
        drop(held.drain(..held.len() - 1));
        assert!(next(&mut body).is_none(), "last byte waits for last piece");
        held.clear();
        let last = next(&mut body).expect("all drained").expect("last");
        assert_eq!(last.expect("a piece").data_ref().map(Bytes::len), Some(1));
        assert!(body.is_end_stream());

        // A body up to SMALL goes out whole, zero-copy, without waiting for a final byte.
        let input = Bytes::from(vec![b'a'; SMALL]);
        let ptr = input.as_ptr();
        let (mut small, _try) = Sending::new(input, Arc::default());
        let frame = next(&mut small).expect("its turn").expect("all of it");
        let data = frame.expect("a piece").into_data().expect("data");
        assert_eq!(data.len(), SMALL);
        assert_eq!(data.as_ptr(), ptr, "zero-copy");
        assert!(small.is_end_stream());

        // Small body taken back before hyper polls it stays pending until the try ends, wakes its
        // waker on drop, then errors.
        let (mut small, this_try) = new(SMALL);
        assert_eq!(this_try.take_back().len(), SMALL);
        let woken = Arc::new(FlagWaker(AtomicBool::new(false)));
        let waker = Waker::from(Arc::clone(&woken));
        let mut cx = Context::from_waker(&waker);
        assert!(Pin::new(&mut small).poll_frame(&mut cx).is_pending());
        assert!(!woken.0.load(Ordering::Acquire), "still pending");
        drop(this_try);
        assert!(woken.0.load(Ordering::Acquire), "woken on drop");
        let end = next(&mut small).expect("the end").expect("no whole body");
        assert!(end.is_err(), "small taken back");

        for is_taken_back in [false, true] {
            let (mut body, this_try) = new(5 * PIECE);
            let first = next(&mut body).expect("first").expect("more").expect("ok");
            if is_taken_back {
                drop(this_try.take_back());
                drop(first);
                assert!(next(&mut body).is_none(), "the answer is still wanted");
            } else {
                drop(first);
            }
            drop(this_try);
            let end = next(&mut body).expect("the end").expect("no whole body");
            assert!(end.is_err(), "{is_taken_back}");
        }
    }

    fn pending_request() -> (
        BoxFuture<'static, reqwest::Result<reqwest::Response>>,
        Arc<AtomicBool>,
        oneshot::Receiver<()>,
    ) {
        struct Flag(Arc<AtomicBool>, Option<oneshot::Sender<()>>);
        impl Drop for Flag {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
                drop(self.1.take());
            }
        }
        let dropped = Arc::new(AtomicBool::new(false));
        let (tx, rx) = oneshot::channel();
        let guard = Flag(Arc::clone(&dropped), Some(tx));
        let future = async move {
            let _guard = guard;
            std::future::pending::<reqwest::Result<reqwest::Response>>().await
        };
        (future.boxed(), dropped, rx)
    }

    #[tokio::test]
    async fn try_drop_skips_cut_time_only_after_whole_body_is_sent() {
        pause();
        for (case, length, take_back, poll_count, immediate_drop) in [
            ("small sent", SMALL, false, 1, true),
            ("small taken back before poll", SMALL, true, 1, false),
            ("large partial", SMALL + 1, false, 1, false),
            (
                "large sent",
                SMALL + 1,
                false,
                SMALL.div_ceil(PIECE) + 1,
                true,
            ),
        ] {
            let (mut body, mut this_try) = Sending::new(vec![b'a'; length].into(), Arc::default());
            drop(take_back.then(|| this_try.take_back()));
            (0..poll_count).for_each(|_| drop(body.frame().now_or_never()));
            let (pending, dropped, done) = pending_request();
            *this_try.request.get_mut() = Some(pending);
            drop(this_try);
            assert_eq!(dropped.load(Ordering::Acquire), immediate_drop, "{case}");
            tokio::task::yield_now().await;
            advance(CUT_TIME).await;
            let ended = timeout(Duration::from_millis(10), done).await;
            assert!(ended.expect("dropped by CUT_TIME").is_err(), "{case}");
        }
    }

    /// A connection that nobody reads, once the system takes no more of what is `left`.
    async fn accept(listener: &TcpListener, left: impl Fn() -> usize) -> TcpStream {
        let (socket, _) = listener.accept().await.expect("accepts");
        socket.readable().await.expect("a part of it");
        let mut before = 0;
        while before != left() {
            before = left();
            sleep(Duration::from_millis(50)).await;
        }
        socket
    }

    /// On one thread, so that hyper sees the cut and the end of the request together.
    #[tokio::test]
    async fn a_request_without_an_answer_ends_its_connection() {
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
        let address = listener.local_addr().expect("bound");
        let client = reqwest::Client::builder().no_proxy().build();
        let client = client.expect("a client");
        for length in [1000, SMALL, 32 << 20] {
            let (body, mut this_try) = Sending::new(vec![b'a'; length].into(), Arc::default());
            let request = client.post(format!("http://{address}/"));
            let request = request.body(reqwest::Body::wrap(body));
            let shared = Arc::downgrade(&this_try.shared);
            let left = || shared.upgrade().map_or(0, |s| s.rest.lock().bytes.len());
            let _silent = tokio::select! {
                _ = this_try.send(request) => panic!("it is silent"),
                socket = accept(&listener, left) => socket,
            };
            drop(this_try);
            until(|| Handle::current().metrics().num_alive_tasks() == 0).await;
        }
    }

    /// Answers with the announced and the real length of a body, or at `/early` before it reads it,
    /// which it never does.
    async fn endpoint(request: http::Request<Incoming>) -> http::Result<Response<Full<Bytes>>> {
        let (head, body) = request.into_parts();
        let mut answer = Bytes::new();
        if head.uri.path() == "/early" {
            tokio::spawn(async move {
                let _unread = body;
                std::future::pending::<()>().await;
            });
        } else {
            let announced = head.headers.get(CONTENT_LENGTH).expect("not chunked");
            let announced = announced.to_str().expect("a number");
            let bytes = body.collect().await.expect("a whole body").to_bytes();
            answer = format!("{announced} {}", bytes.len()).into();
        }
        Response::builder().body(Full::new(answer))
    }

    async fn serve(listener: TcpListener, is_http2: bool) {
        loop {
            let (socket, _) = listener.accept().await.expect("accepts");
            let (socket, service) = (TokioIo::new(socket), service_fn(endpoint));
            let served = if is_http2 {
                let http = http2::Builder::new(TokioExecutor::new());
                http.serve_connection(socket, service).map(drop).boxed()
            } else {
                let http = http1::Builder::new();
                http.serve_connection(socket, service).map(drop).boxed()
            };
            tokio::spawn(served);
        }
    }

    #[tokio::test]
    async fn a_body_is_sent_whole_or_taken_back_over_both_versions_of_http() {
        let client = || reqwest::Client::builder().no_proxy();
        send_all(client(), false).await;
        send_all(client().http2_prior_knowledge(), true).await;
    }

    async fn send_all(client: reqwest::ClientBuilder, is_http2: bool) {
        let all = uploads(8, 16, 16);
        let listener = TcpListener::bind("127.0.0.1:0").await.expect("a free port");
        let address = listener.local_addr().expect("bound");
        let server = tokio::spawn(serve(listener, is_http2));
        let client = client.build().expect("a client");
        for (path, length) in [
            ("read", 1),
            ("read", SMALL),
            ("read", SMALL + 1),
            ("read", 5 * PIECE),
            ("read", 8 << 20),
            ("early", 8 << 20),
        ] {
            let case = format!("{path} {length}, HTTP/2: {is_http2}");
            let upload = all.read(1, vec![b'a'; length].into()).await;
            let bytes = upload.expect("a body").bytes;
            let (body, this_try) = Sending::new(bytes, Arc::default());
            let request = client.post(format!("http://{address}/{path}"));
            let request = request.body(reqwest::Body::wrap(body));
            let answer = request.send().await.expect("an answer");
            let is_early = path == "early";
            assert_eq!(all.is_unused(), !is_early, "{case}");
            let text = answer.text().await.expect("lengths");
            assert!(
                is_early || text == format!("{length} {length}"),
                "{case}: {text}"
            );
            drop(this_try);
            until(|| all.is_unused()).await;
        }
        server.abort();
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
        let all = Uploads::new(4, MIB, memory(MIB));
        let full = free(&all, 1);
        let pieces = || Body::from_stream(stream::iter(["123", "45"].map(Ok::<_, Infallible>)));
        for (case, body) in [
            ("announced", Body::new(Announced(5))),
            (
                "first frame too long",
                Body::from_stream(stream::iter([Ok::<_, Infallible>("12345")])),
            ),
            ("too long", pieces()),
        ] {
            let result = all.read(1, body).await;
            assert!(matches!(result, Err(ApiError::TooLarge)), "{case}");
            assert_eq!(free(&all, 1), full, "{case}");
        }
        // The budget has room for the largest permitted body, whatever that is.
        for max in [5, 300 * MIB] {
            let all = Uploads::new(max, 0, memory(max));
            let body = all.read(1, pieces()).now_or_never();
            let body = body.unwrap_or_else(|| panic!("no room for {max}"));
            assert_eq!(body.expect("a body").bytes, "12345");
        }
    }

    async fn collected(body: Body, max: usize) -> Bytes {
        let all = Uploads::new(max as u64, max as u64, memory(max as u64));
        let user = all.budget(1);
        let max_units = units(max as u64);
        let own = Arc::clone(&user)
            .acquire_many_owned(max_units)
            .await
            .expect("room");
        let [realm, server] = both_permits(&all.realm, &all.server, max_units)
            .await
            .expect("room");
        let mut reserve = Reserve {
            user: &user,
            realm: &all.realm,
            server: &all.server,
            permits: [own, realm, server],
            reserved: max_units,
            max_units,
        };
        collect(body, max, &mut 0, &mut reserve)
            .await
            .expect("a body")
    }

    #[tokio::test]
    async fn chunked_collect_copies_single_frames_and_guards_shrink_by_unit() {
        // Empty chunked stream (empty data frame and trailer frame) allocates nothing.
        let empty = Body::new(StreamBody::new(stream::iter([
            Ok::<_, Infallible>(Frame::data(Bytes::new())),
            Ok(Frame::trailers(HeaderMap::new())),
        ])));
        let out = collected(empty, 1024).await;
        assert!(out.is_empty());
        assert_eq!(Vec::from(out).capacity(), 0);

        // Single non-empty chunked frame copies off the source slab.
        let slab = Bytes::from(vec![b'x'; 2048]);
        let frame = slab.slice(0..512);
        let single = Body::from_stream(stream::iter([Ok::<_, Infallible>(frame)]));
        let out = collected(single, 4096).await;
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
        let out = collected(two, 4096).await;
        assert_eq!(out.len(), 1000);
        assert_eq!(Vec::from(out).capacity(), 1000);

        // Three equal frames: slack == UNIT (1024) stays unshrunk; slack == UNIT + 1 (1025) shrinks.
        for (chunk_len, expected_shrunk) in [(1024usize, false), (1025usize, true)] {
            let body = Body::from_stream(stream::iter(
                (0..3).map(move |_| Ok::<_, Infallible>(Bytes::from(vec![b'z'; chunk_len]))),
            ));
            let out = collected(body, 8192).await;
            let len = chunk_len * 3;
            assert_eq!(out.len(), len, "chunk_len={chunk_len}");
            let cap = Vec::from(out).capacity();
            let is_expected = (expected_shrunk && cap == len)
                || (!expected_shrunk && cap > len && cap - len <= UNIT_BYTES);
            assert!(is_expected, "chunk_len={chunk_len}, cap={cap}, len={len}");
        }
    }

    #[tokio::test]
    async fn budgets_are_forgotten_when_they_are_paid_off_and_nobody_has_the_bytes() {
        pause();
        let all = uploads(64, 1024, 2048);
        let limit = i64::try_from(MAX_CACHED_USERS).expect("fits");
        let known = || {
            let mut users: Vec<_> = all.users.lock().keys().copied().collect();
            users.sort_unstable();
            users
        };
        // Its request is over, but the bytes are still being sent.
        let being_sent = read_now(&all, 0).bytes;
        let owes_a_second = all.read(1, Body::from(vec![b'a'; 64 << 20])).await;
        drop(owes_a_second.expect("a body"));
        for user in 2..limit {
            all.budget(user);
        }
        assert_eq!(known().len(), MAX_CACHED_USERS);
        all.budget(2);
        assert_eq!(known().len(), MAX_CACHED_USERS, "nobody is new");
        all.budget(limit);
        assert_eq!(known(), [0, 1, limit]);

        advance(Duration::from_secs(2)).await;
        let in_use: Vec<_> = (2..=limit).map(|user| all.budget(user)).collect();
        assert!(!known().contains(&1), "it is paid off");
        all.budget(limit + 1);
        assert_eq!(known().len(), MAX_CACHED_USERS + 1, "all are in use");
        drop((in_use, being_sent));
        assert!(all.is_unused());
    }

    /// Three tenants of a server that has room for two of the largest bodies.
    fn tenants(dir: &tempfile::TempDir) -> [Uploads; 3] {
        let mut config = testing::config(dir);
        config.max_body_mib = 1.try_into().expect("above 0");
        config.upload_memory_mib = Some(2.try_into().expect("above 0"));
        let (service, _) = testing::states_with(config);
        [(); 3].map(|()| ProxyState::new(&service.shared).uploads)
    }

    #[tokio::test]
    async fn a_full_tenant_does_not_stop_another_tenant() {
        let dir = tempfile::tempdir().expect("temp dir");
        let [full, other, _] = tenants(&dir);
        let before = free(&full, 2);
        let held = read_now(&full, 1);
        let mut waits = Box::pin(full.read(2, mib().into()));
        assert!(waits.as_mut().now_or_never().is_none());
        read_now(&other, 1);
        drop(waits);
        drop(held);
        assert_eq!(free(&full, 2), before);
    }

    #[tokio::test]
    async fn the_waits_for_the_tenant_and_the_server_end_after_ten_seconds_together() {
        pause();
        let dir = tempfile::tempdir().expect("temp dir");
        let [a, b, c] = tenants(&dir);
        let full = free(&a, 2);
        for (end, seconds, expected) in [("time", 2, 503), ("left", 0, 0), ("room", 0, 200)] {
            let [of_a, of_b] = [&a, &b].map(|tenant| read_now(tenant, 1));
            let mut waits = Box::pin(a.read(2, mib().into()));
            assert!(waits.as_mut().now_or_never().is_none(), "{end}");
            advance(Duration::from_secs(6)).await;
            // From now on the tenant has room and the server has not.
            drop(of_a);
            let of_c = read_now(&c, 1);
            assert!(waits.as_mut().now_or_never().is_none(), "{end}");
            assert_eq!(free(&a, 2), [full[0] - 1024, 0, 0], "{end}");
            advance(Duration::from_secs(3)).await;
            assert!(waits.as_mut().now_or_never().is_none(), "{end}");
            let of_c = (end != "room").then_some(of_c);
            advance(Duration::from_secs(seconds)).await;
            let result = (end != "left").then(|| waits.as_mut().now_or_never().expect("the end"));
            assert_eq!(result.as_ref().map_or(0, status), expected, "{end}");
            drop((waits, result));
            assert_eq!(free(&a, 2)[..2], full[..2], "{end}");
            drop((of_b, of_c));
        }
        assert_eq!(free(&a, 2), full);
    }

    /// A body of pieces that come at a second and have so many bytes.
    fn timed(pieces: &'static [(u64, usize)]) -> Body {
        let start = Instant::now();
        let pieces = stream::iter(pieces).then(move |&(second, bytes)| async move {
            sleep_until(start + Duration::from_secs(second)).await;
            Ok::<_, Infallible>(vec![b'a'; bytes])
        });
        Body::from_stream(pieces)
    }

    #[tokio::test]
    async fn every_thirty_seconds_bring_256_kib_or_the_end_of_the_body() {
        pause();
        let all = uploads(2, 4, 8);
        let full = free(&all, 1);
        // What comes at which second, and how and at which second the reading ends.
        for (case, pieces, expected, at) in [
            ("silent", &[(90, 1)][..], 400, 5),
            ("empty frames only", &[(1, 0), (4, 0), (90, 1)][..], 400, 5),
            (
                "too little",
                &[(1, 1), (15, 1024), (29, 1024), (90, 1)][..],
                400,
                30,
            ),
            (
                "then silent",
                &[(4, 1), (25, PROGRESS_BYTES), (90, 1)][..],
                400,
                55,
            ),
            (
                "in time",
                &[(4, 1), (25, PROGRESS_BYTES), (50, 100)][..],
                200,
                50,
            ),
        ] {
            let start = Instant::now();
            let result = all.read(1, timed(pieces)).await;
            assert_eq!(status(&result), expected, "{case}");
            assert_eq!(start.elapsed().as_secs(), at, "{case}");
            drop(result);
            assert_eq!(free(&all, 1), full, "{case}");
        }
    }

    fn channel_body() -> (mpsc::Sender<io::Result<Bytes>>, Body) {
        let (tx, rx) = mpsc::channel(8);
        let stream = stream::unfold(rx, |mut rx| async { Some((rx.recv().await?, rx)) });
        (tx, Body::from_stream(stream))
    }

    fn owed(all: &Uploads, user: i64) -> Duration {
        all.users
            .lock()
            .get(&user)
            .expect("charged")
            .sent_until
            .saturating_duration_since(Instant::now())
    }

    #[tokio::test]
    async fn unknown_length_uploads_reserve_incrementally() {
        pause();
        // Initial reserve is INITIAL_UNKNOWN_RESERVE (1 MiB), not max (64 MiB).
        let all = uploads(64, 8, 8);
        let full = free(&all, 1);
        let mut readers = Vec::new();
        for _ in 0..4 {
            let (_tx, body) = channel_body();
            let mut read = Box::pin(all.read(1, body));
            assert!(read.as_mut().now_or_never().is_none());
            readers.push(read);
        }
        let unit_mib = units(MIB) as usize;
        assert_eq!(free(&all, 1), full.map(|n| n - 4 * unit_mib));
        drop(readers);
        assert_eq!(free(&all, 1), full);

        // When max is below INITIAL_UNKNOWN_RESERVE, reserve only max.
        let tiny = Uploads::new(4096, 8 * MIB, memory(8 * MIB));
        let tiny_full = free(&tiny, 1);
        let (_tx, body) = channel_body();
        let mut read = Box::pin(tiny.read(1, body));
        assert!(read.as_mut().now_or_never().is_none());
        assert_eq!(free(&tiny, 1), tiny_full.map(|n| n - 4));
        drop(read);
        assert_eq!(free(&tiny, 1), tiny_full);

        // Grows in doubling steps (1 -> 2 -> 4 -> 8 MiB) and trims to actual size (5 MiB).
        let all = uploads(8, 16, 16);
        let full = free(&all, 1);
        let (tx, body) = channel_body();
        let mut read = Box::pin(all.read(1, body));
        for expected_reserved_mib in [1usize, 2, 4, 4, 8] {
            tx.try_send(Ok(mib())).expect("open");
            assert!(read.as_mut().now_or_never().is_none());
            assert_eq!(
                free(&all, 1),
                full.map(|n| n - expected_reserved_mib * unit_mib),
                "after chunk for {expected_reserved_mib} MiB reserve"
            );
        }
        drop(tx);
        let upload = read.await.expect("succeeds");
        assert_eq!(upload.bytes.len(), 5 << 20);
        assert_eq!(free(&all, 1), full.map(|n| n - 5 * unit_mib));
        drop(upload);
        assert_eq!(free(&all, 1), full);

        // Single chunk larger than 2 * INITIAL_UNKNOWN_RESERVE jumps straight to needed (3 MiB).
        let (tx, body) = channel_body();
        let mut read = Box::pin(all.read(3, body));
        tx.try_send(Ok(Bytes::from(vec![b'x'; 3 << 20])))
            .expect("open");
        assert!(read.as_mut().now_or_never().is_none());
        assert_eq!(free(&all, 3), full.map(|n| n - 3 * unit_mib));
        drop(tx);
        let upload = read.await.expect("3 MiB chunk succeeds");
        assert_eq!(upload.bytes.len(), 3 << 20);
        drop(upload);
        assert_eq!(free(&all, 3), full);

        // Error mid-stream after growth drops all permits and charges received bytes.
        let (tx, body) = channel_body();
        let read = Box::pin(all.read(2, body));
        tx.try_send(Ok(mib())).expect("open");
        tx.try_send(Ok(mib())).expect("open");
        tx.try_send(Err(io::Error::other("reset"))).expect("open");
        assert_eq!(status(&read.await), 400);
        assert_eq!(free(&all, 2), full);
        assert_eq!(owed(&all, 2), time_for(2 * (MIB + FRAME_BYTES)));
        drop(tx);
    }

    #[tokio::test]
    async fn unknown_length_growth_starvation_times_out_with_503() {
        pause();
        let unit_mib = units(MIB) as usize;
        let partial_charge = time_for(MIB + 1 + 2 * FRAME_BYTES);

        // Starvation on realm/server growth times out with 503 after SHARED_WAIT and frees permits.
        let all = uploads(2, 2, 2);
        let full = free(&all, 1);
        let (tx_a, body_a) = channel_body();
        let (tx_b, body_b) = channel_body();
        let mut read_a = Box::pin(all.read(1, body_a));
        let mut read_b = Box::pin(all.read(2, body_b));
        tx_a.try_send(Ok(mib())).expect("open");
        tx_b.try_send(Ok(mib())).expect("open");
        assert!(read_a.as_mut().now_or_never().is_none());
        assert!(read_b.as_mut().now_or_never().is_none());
        tx_a.try_send(Ok(Bytes::from_static(b"x"))).expect("open");
        tx_b.try_send(Ok(Bytes::from_static(b"x"))).expect("open");
        assert!(read_a.as_mut().now_or_never().is_none());
        assert!(read_b.as_mut().now_or_never().is_none());
        advance(SHARED_WAIT).await;
        assert_eq!(status(&read_a.await), 503);
        // Releasing read_a's permit lets read_b grow and finish once EOF arrives.
        drop(tx_b);
        let b = read_b.await.expect("read_b unblocks");
        assert_eq!(b.bytes.len(), (1 << 20) + 1);
        drop(b);
        assert_eq!(free(&all, 1), full);
        assert_eq!(owed(&all, 1), partial_charge);
        assert_eq!(owed(&all, 2), partial_charge);

        // Self-deadlock on the user's own semaphore (realm/server have spare room) also times out.
        let all = uploads(256, 512, 512);
        let full = free(&all, 1);
        let (finish_held, held_body) = slow(255 * MIB, "held");
        let mut held = Box::pin(all.read(1, held_body));
        assert!(held.as_mut().now_or_never().is_none());
        let (tx, body) = channel_body();
        let mut growing = Box::pin(all.read(1, body));
        tx.try_send(Ok(mib())).expect("open");
        assert!(growing.as_mut().now_or_never().is_none());
        tx.try_send(Ok(Bytes::from_static(b"x"))).expect("open");
        assert!(growing.as_mut().now_or_never().is_none());
        advance(SHARED_WAIT).await;
        assert_eq!(status(&growing.await), 503);
        assert_eq!(free(&all, 1), full.map(|n| n - 255 * unit_mib));
        assert_eq!(owed(&all, 1), partial_charge);
        finish_held.send(()).expect("open");
        drop(held.await.expect("held finishes"));
        assert_eq!(free(&all, 1), full);
    }

    fn status(result: &Result<Upload, ApiError>) -> u16 {
        let error = result.as_ref().err();
        error.map_or(200, |error| error.status_and_code().0.as_u16())
    }

    /// As if the user had sent `mib` MiB just now.
    fn charge(all: &Uploads, user: i64, mib: u64) {
        all.budget(user);
        drop(Sent {
            all,
            user,
            bytes: mib * MIB,
        });
    }

    fn slow_mib(upper: u64, count: usize) -> (oneshot::Sender<()>, Body) {
        let (tx, rx) = oneshot::channel();
        let piece = stream::once(async move {
            let _ = rx.await;
            Ok::<_, Infallible>(Bytes::from(vec![b'x'; count << 20]))
        });
        (
            tx,
            Body::new(UpperAnnounced {
                inner: Body::from_stream(piece),
                upper,
            }),
        )
    }

    #[tokio::test]
    async fn every_body_is_charged_and_refused_beyond_the_burst() {
        pause();
        let all = uploads(2, 1024, 2048);
        let chunks = |chunks: Vec<io::Result<Bytes>>| Body::from_stream(stream::iter(chunks));
        let stops = stream::iter([Ok::<_, Infallible>(mib())]).chain(stream::pending());
        let cut_off = vec![Ok(mib()), Err(io::Error::other("reset"))];
        let small = (0..1000).map(|_| Ok(Bytes::from_static(b"a"))).collect();
        // The status (0: the client left), and what is charged for the body.
        for (user, (case, body, expected, charged)) in (1..).zip([
            ("with a length", mib().into(), 200, MIB + 128),
            ("one chunk", chunks(vec![Ok(mib())]), 200, MIB + 128),
            ("small chunks", chunks(small), 200, 1000 * 129),
            (
                "too large",
                chunks(vec![Ok(mib()), Ok(mib()), Ok(mib())]),
                413,
                3 * (MIB + 128),
            ),
            ("announced", Body::new(Announced(3 * MIB)), 413, 0),
            ("cut off", chunks(cut_off), 400, MIB + 128),
            ("left", Body::from_stream(stops), 0, MIB + 128),
        ]) {
            charge(&all, user, 511);
            let result = all.read(user, body).now_or_never();
            assert_eq!(result.as_ref().map_or(0, status), expected, "{case}");
            // Of 512 MiB, 1 MiB is left for the two, without what the body before has cost. That
            // may still be here.
            let next = all.read(user, Body::new(Announced(2 * MIB))).await;
            let retry_in = match next {
                Err(ApiError::TooMuchSent { retry_in }) => retry_in,
                other => panic!("{case}: {}", status(&other)),
            };
            assert_eq!(retry_in, time_for(MIB) + time_for(charged), "{case}");
            advance(retry_in).await;
            let next = all.read(user, Body::from(vec![b'a'; 2 << 20])).await;
            assert_eq!(status(&next), 200, "{case}");
        }
        assert!(all.is_unused());

        // The burst is twice the largest body if that is more.
        let all = uploads(300, 600, 600);
        charge(&all, 1, 599);
        read_now(&all, 1);
        let next = all.read(1, mib().into()).await;
        assert_eq!(status(&next), 429);

        // Queued known-length and chunked requests re-check the bucket after waiting for `free`.
        let all = uploads(256, 512, 512);
        // Known-length: passes initial check (256 + 256 <= 512), queues behind 256 MiB head, then
        // fails 429 once head charges 1 MiB (257 + 256 > 512).
        charge(&all, 1, 256);
        let (finish_known, head_body) = slow_mib(256 * MIB, 1);
        let mut head = Box::pin(all.read(1, head_body));
        assert!(head.as_mut().now_or_never().is_none());
        let mut queued_known = Box::pin(all.read(1, Body::new(Announced(256 * MIB))));
        assert!(queued_known.as_mut().now_or_never().is_none());
        finish_known.send(()).expect("open");
        drop(head.await.expect("known head succeeds"));
        assert_eq!(status(&queued_known.await), 429, "queued known-length");

        // Chunked: head holds all 256 MiB, prior debt reaches 511 MiB, queued chunked passes
        // initial check (511 + 0 <= 512), then fails 429 once head charges 2 MiB (513 > 512).
        let (finish_chunked, head_body) = slow_mib(256 * MIB, 2);
        let mut head = Box::pin(all.read(2, head_body));
        assert!(head.as_mut().now_or_never().is_none());
        charge(&all, 2, 511);
        let pending_chunked = Body::from_stream(stream::pending::<io::Result<Bytes>>());
        let mut queued_chunked = Box::pin(all.read(2, pending_chunked));
        assert!(queued_chunked.as_mut().now_or_never().is_none());
        finish_chunked.send(()).expect("open");
        drop(head.await.expect("chunked head succeeds"));
        assert_eq!(status(&queued_chunked.await), 429, "queued chunked");
        assert!(all.is_unused());
    }
}
