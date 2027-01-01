//! Reads request bodies. Memory is bounded per user, per realm and across the server; decoded bytes
//! per user are limited by a token bucket; stalled bodies time out.

use std::{
    io, mem,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll, ready},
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
    sync::{OwnedSemaphorePermit, Semaphore},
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
/// Every this long while reading a body must bring [`PROGRESS_BYTES`] or the end.
const PROGRESS_WINDOW: Duration = Duration::from_secs(30);
const PROGRESS_BYTES: usize = 256 << 10;
const BODY_UNREADABLE: &str = "The request body could not be read.";
/// Bodies are sent in copies of at most so many bytes. Smaller ones make large uploads slower.
/// Has to stay well below the 408 KiB that hyper buffers: with more it no longer asks for the next.
const PIECE: usize = 256 << 10;
/// A body of so many bytes goes out whole.
const SMALL: usize = 64 << 10;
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

/// Permits of the user, the realm and the server. To hold them is all that one can do with them.
type Memory = Arc<dyn Send + Sync>;

/// A form of a body, with the memory of the request.
struct Held {
    bytes: Bytes,
    _memory: Memory,
}

/// A body on its way to an endpoint. hyper closes a connection only after it has written all it has,
/// unless the body returns an error. For that it has to ask for more: it gets one piece at a time,
/// and the last byte alone, because after that it does not ask again. A small body goes out whole:
/// the system nearly always takes it at once. The pieces are copies, so that none keeps the whole
/// buffer.
pub(super) struct Sending {
    /// Empty before its time once the body was taken back.
    rest: Arc<Mutex<Bytes>>,
    /// How much of the body hyper has not got yet.
    left: usize,
    /// The size of the last piece.
    last: usize,
    /// Has one permit, which the present piece holds. Closed when the [`Try`] ends.
    turn: PollSemaphore,
    is_sent: Arc<AtomicBool>,
}

/// A part of a body until it is written.
struct Piece {
    bytes: Bytes,
    _turn: OwnedSemaphorePermit,
}

/// One try to send a body. Its end frees what hyper has not got yet and closes the connection.
pub(super) struct Try {
    rest: Arc<Mutex<Bytes>>,
    turn: Arc<Semaphore>,
    is_sent: Arc<AtomicBool>,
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
    /// that order and checking the user's decoded-byte bucket.
    pub(super) async fn read(&self, user: i64, body: Body) -> Result<Upload, ApiError> {
        let announced = body.size_hint().upper();
        let length = announced.unwrap_or(self.max);
        if length > self.max {
            return Err(ApiError::TooLarge);
        }
        let taken = units(length);
        let free = self.budget(user);
        let own = free
            .acquire_many_owned(taken)
            .await
            .map_err(anyhow::Error::from)?;
        self.check_bucket(user, announced.unwrap_or(0))?;
        let [realm, server] = timeout(SHARED_WAIT, both_permits(&self.realm, &self.server, taken))
            .await
            .map_err(|_| ApiError::ServerBusy)?
            .map_err(anyhow::Error::from)?;

        // Dropped before the permits, so that whoever gets those finds the user charged.
        let mut sent = Sent {
            all: self,
            user,
            bytes: 0,
        };
        let length = usize::try_from(length).unwrap_or(usize::MAX);
        let bytes = collect(body, length, &mut sent.bytes).await?;
        drop(sent);
        let unused = taken.saturating_sub(units(bytes.len() as u64)) as usize;
        let permits = [own, realm, server].map(|mut permit| {
            drop(permit.split(unused));
            permit
        });
        Ok(Upload::new(bytes, permits))
    }

    fn budget(&self, user: i64) -> Arc<Semaphore> {
        let now = Instant::now();
        let mut users = self.users.lock();
        if users.len() >= MAX_CACHED_USERS && !users.contains_key(&user) {
            users.retain(|_, budget| budget.is_in_use() || budget.sent_until > now);
        }
        let budget = users.entry(user).or_insert_with(|| Budget {
            free: memory(PER_USER.max(self.max)),
            sent_until: now,
        });
        let free = Arc::clone(&budget.free);
        drop(users);
        free
    }

    fn check_bucket(&self, user: i64, announced: u64) -> Result<(), ApiError> {
        let now = Instant::now();
        let sent_until = self
            .users
            .lock()
            .get(&user)
            .map_or(now, |budget| budget.sent_until);
        let needed = sent_until.max(now) + time_for(announced);
        let wait = needed.saturating_duration_since(now + self.burst);
        if !wait.is_zero() {
            return Err(ApiError::TooMuchSent { retry_in: wait });
        }
        Ok(())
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
            bytes: Held::share(bytes, &memory),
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
        Ok(Held::share(bytes, &self.memory))
    }
}

impl Held {
    fn share(bytes: Bytes, memory: &Memory) -> Bytes {
        Bytes::from_owner(Self {
            bytes,
            _memory: Arc::clone(memory),
        })
    }
}

impl AsRef<[u8]> for Held {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

impl Sending {
    /// `is_sent` is set when there is a connection that asks for the bytes.
    pub(super) fn new(bytes: Bytes, is_sent: Arc<AtomicBool>) -> (Self, Try) {
        let left = bytes.len();
        let this_try = Try {
            rest: Arc::new(Mutex::new(bytes)),
            turn: Arc::new(Semaphore::new(1)),
            is_sent,
            request: Mutex::default(),
        };
        let sending = Self {
            rest: Arc::clone(&this_try.rest),
            left,
            last: if left <= SMALL { left } else { 1 },
            turn: PollSemaphore::new(Arc::clone(&this_try.turn)),
            is_sent: Arc::clone(&this_try.is_sent),
        };
        (sending, this_try)
    }
}

impl hyper::body::Body for Sending {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        mut self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<io::Result<Frame<Bytes>>>> {
        if self.left == 0 {
            return Poll::Ready(None);
        }
        self.is_sent.store(true, Ordering::Release);
        loop {
            // Taken back, it waits for more turns than there are, and so for the end of the try.
            let turns = 1 + u32::from(self.rest.lock().is_empty());
            let Some(turn) = ready!(self.turn.poll_acquire_many(cx, turns)) else {
                return Poll::Ready(Some(Err(io::Error::other("the try is over"))));
            };
            let piece = {
                let mut rest = self.rest.lock();
                let length = match self.left - self.last {
                    0 => self.last,
                    before => before.min(PIECE),
                };
                let length = length.min(rest.len());
                rest.split_to(length)
            };
            if piece.is_empty() {
                continue; // taken back just now
            }
            self.left -= piece.len();
            let piece = Piece {
                bytes: Bytes::copy_from_slice(&piece),
                _turn: turn,
            };
            return Poll::Ready(Some(Ok(Frame::data(Bytes::from_owner(piece)))));
        }
    }

    fn is_end_stream(&self) -> bool {
        self.left == 0
    }

    fn size_hint(&self) -> SizeHint {
        SizeHint::with_exact(self.left as u64)
    }
}

impl AsRef<[u8]> for Piece {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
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
        mem::take(&mut *self.rest.lock())
    }
}

impl Drop for Try {
    fn drop(&mut self) {
        drop(self.take_back());
        self.turn.close();
        // hyper does not ask for the body of a request that is dropped, so this one first has to end
        // with the error. One that waits for a connection or only for the answer needs no error.
        let has_body = Arc::strong_count(&self.rest) > 1;
        if let Some(request) = self.request.get_mut().take()
            && has_body
            && self.is_sent.load(Ordering::Acquire)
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
/// more memory than their bytes: a client can send every byte in a chunk of its own. Every 30 s
/// must bring at least 256 KiB or the end of the body. `read` counts what the user pays for.
async fn collect(mut body: Body, max: usize, read: &mut u64) -> Result<Bytes, ApiError> {
    let announced = body.size_hint().exact().map_or(0, |_| max);
    let mut bytes = Vec::with_capacity(announced);
    let mut first: Option<Bytes> = None;
    let mut deadline = Instant::now() + PROGRESS_WINDOW;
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
        progress = progress.saturating_add(data.len());
        if progress >= PROGRESS_BYTES {
            progress = 0;
            deadline = Instant::now() + PROGRESS_WINDOW;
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
        sync::oneshot,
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

    /// A body of unknown length that is complete once something is sent.
    fn slow(text: &'static str) -> (oneshot::Sender<()>, Body) {
        let (sender, sent) = oneshot::channel();
        let piece = stream::once(async move {
            let _ = sent.await;
            Ok::<_, Infallible>(text)
        });
        (sender, Body::from_stream(piece))
    }

    #[tokio::test]
    async fn bodies_of_a_user_wait_for_memory_in_their_order() {
        // Each chunked body reserves 100 of the user's 256 MiB.
        let all = uploads(100, 1024, 2048);
        let full = free(&all, 1);
        let (finish_first, first) = slow("first");
        let (_leaves, second) = slow("second");
        let (finish_third, third) = slow("third");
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

    #[test]
    fn each_piece_of_a_body_waits_for_the_one_before_or_the_end_of_the_try() {
        let new = || Sending::new(vec![b'a'; 2 * PIECE].into(), Arc::default());
        let next = |body: &mut Sending| body.frame().now_or_never();
        let (mut body, _try) = new();
        for length in [PIECE, PIECE - 1, 1] {
            let frame = next(&mut body).expect("its turn").expect("more");
            let frame = frame.expect("a piece");
            assert_eq!(frame.data_ref().map(Bytes::len), Some(length));
            assert!(length == 1 || next(&mut body).is_none(), "the next one");
        }
        assert!(body.is_end_stream());

        // Nothing waits for a last byte of its own in a small one.
        let (mut small, _try) = Sending::new(vec![b'a'; SMALL].into(), Arc::default());
        let frame = next(&mut small).expect("its turn").expect("all of it");
        assert_eq!(
            frame.expect("a piece").data_ref().map(Bytes::len),
            Some(SMALL)
        );
        assert!(small.is_end_stream());

        for is_taken_back in [false, true] {
            let (mut body, this_try) = new();
            drop(next(&mut body));
            if is_taken_back {
                drop(this_try.take_back());
                assert!(next(&mut body).is_none(), "the answer is still wanted");
            }
            drop(this_try);
            let end = next(&mut body).expect("the end").expect("no whole body");
            assert!(end.is_err(), "{is_taken_back}");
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
            let rest = Arc::downgrade(&this_try.rest);
            let left = || rest.upgrade().map_or(0, |rest| rest.lock().len());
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
            ("read", PIECE),
            ("read", PIECE + 1),
            ("read", 2 * PIECE),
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
        collect(body, max, &mut 0).await.expect("a body")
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
            ("silent", &[(90, 1)][..], 400, 30),
            ("too little", &[(15, 1024), (29, 1024), (90, 1)], 400, 30),
            ("then silent", &[(25, PROGRESS_BYTES), (90, 1)], 400, 55),
            ("in time", &[(25, PROGRESS_BYTES), (50, 100)], 200, 50),
        ] {
            let start = Instant::now();
            let result = all.read(1, timed(pieces)).await;
            assert_eq!(status(&result), expected, "{case}");
            assert_eq!(start.elapsed().as_secs(), at, "{case}");
            drop(result);
            assert_eq!(free(&all, 1), full, "{case}");
        }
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
    }
}
