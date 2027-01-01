//! Follows an admitted request to its end and records it: the only place that does.

use std::{
    collections::VecDeque,
    io, mem,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    task::{Context, Poll},
    time::Duration,
};

use axum::response::Response;
use bytes::Bytes;
use foldhash::HashMap;
use gk_policy::{Permit, Qos};
use gk_proto::sse::{Edit, Framer};
use http::{
    Extensions, HeaderValue, StatusCode,
    header::{CONTENT_LENGTH, CONTENT_TYPE},
};
use http_body_util::BodyExt as _;
use hyper::body::{Body, Frame};
use jiff::Timestamp;
use parking_lot::Mutex;
use tokio::time::{Instant, Sleep, timeout};
use tracing::Instrument as _;

use super::{
    Operation,
    balance::Lease,
    headers,
    records::Place,
    responses::{self, EndpointKey},
    upstream, upstream_error,
    usage::UsageReader,
};
use crate::{
    catalog::{Api, Model},
    error::ApiError,
    prices::Usage,
    realm::Realm,
    ssh::Identity,
    state::AppState,
    store::{monthly_use::Charged, usage::Completion},
};

/// How much of a JSON answer is kept to read its usage.
const MAX_KEPT: usize = 1 << 20;
/// How much of each of its top-level values.
const MAX_VALUE: usize = MAX_KEPT / 4;
const EVENT_STREAM: &[u8] = b"text/event-stream";
/// What a client that left would have got. Known from nginx.
const CLIENT_CLOSED: u16 = 499;
/// How long, and for how many bytes, [`read_on`] waits for the usage.
const READ_ON_TIME: Duration = Duration::from_secs(5);
const READ_ON_BYTES: usize = 1 << 20;
/// Answers read on at once for one user.
const MAX_READ_ONS: usize = 16;
/// The same for all users of all realms.
const MAX_ALL_READ_ONS: usize = 1024;

/// A request that the policy let through.
pub(super) struct Admitted {
    pub(super) identity: Identity,
    /// With the prices at this time, whatever changes later.
    pub(super) model: Arc<Model>,
    pub(super) operation: &'static Operation,
    /// `None` if the operation is not limited.
    pub(super) permit: Option<Permit>,
    pub(super) now: Timestamp,
    pub(super) arrived: Instant,
    pub(super) request_bytes: u64,
    /// Tokens, for when the endpoint reports none.
    pub(super) estimated_input: u64,
    pub(super) user_agent: Option<HeaderValue>,
}

/// Holds what the request occupies. Dropping it, wherever the request is by then, frees that,
/// adds the use of a global model to the ledger and queues the usage record.
pub(super) struct Meter {
    state: Arc<AppState>,
    /// Until the record takes it.
    place: Option<Place>,
    request: Admitted,
    lease: Option<Lease>,
    /// Index of the route that was asked last.
    route: Option<usize>,
    queued: Duration,
    waiting_since: Option<Instant>,
    /// The endpoint that was asked last is connected and has got the request, or a part of it.
    sent: bool,
    /// Shared with the active try's body while it is in flight.
    sending: Option<Arc<AtomicBool>>,
    /// Of the answer to the client, once there is one.
    status: Option<StatusCode>,
    error_code: Option<&'static str>,
    ttfb: Option<Duration>,
    bytes_out: u64,
    /// Nothing more will come from the upstream.
    is_ended: bool,
    usage: UsageReader,
    /// The id of the response is still to come.
    is_unnamed: bool,
    /// Held until usage completes, so an estimated cutoff updates the stored token count.
    response_id: Option<Box<str>>,
    /// Those of the answer. They keep the request counted on its upstream client and its body being
    /// sent until the body of the answer is dropped.
    extensions: Extensions,
}

impl Meter {
    pub(super) fn new(state: Arc<AppState>, place: Place, request: Admitted) -> Self {
        let api = request.operation.api;
        Self {
            state,
            place: Some(place),
            request,
            lease: None,
            route: None,
            queued: Duration::ZERO,
            waiting_since: None,
            sent: false,
            sending: None,
            status: None,
            error_code: None,
            ttfb: None,
            bytes_out: 0,
            is_ended: false,
            usage: UsageReader::new(api),
            is_unnamed: api == Api::Responses,
            response_id: None,
            extensions: Extensions::new(),
        }
    }

    pub(super) const fn identity(&self) -> &Identity {
        &self.request.identity
    }

    /// The class to wait in; `None` if the request takes no slot.
    pub(super) fn qos(&self) -> Option<Qos> {
        self.request.permit.as_ref().map(Permit::qos)
    }

    /// Counts the time until `slot` is there as waiting.
    pub(super) async fn wait_for<T>(&mut self, slot: impl Future<Output = T>) -> T {
        self.waiting_since = Some(Instant::now());
        let slot = slot.await;
        self.stop_waiting();
        slot
    }

    fn stop_waiting(&mut self) {
        let since = self.waiting_since.take();
        self.queued += since.map_or(Duration::ZERO, |since| since.elapsed());
    }

    /// The request goes to this route now.
    pub(super) fn start(&mut self, route: usize, lease: Lease) {
        self.route = Some(route);
        self.lease = Some(lease);
    }

    /// Gives the slot at the endpoint back.
    pub(super) fn release(&mut self) {
        self.lease = None;
    }

    /// An earlier route gave the answer after all.
    pub(super) fn answered_by(&mut self, route: usize) {
        self.release();
        self.route = Some(route);
    }

    /// The body of an earlier try cannot change it any more.
    pub(super) fn set_sent(&mut self, is_sent: bool) {
        self.sent = is_sent;
        self.sending = None;
    }

    /// A new try begins. Its body sets the flag as soon as there is a connection to write it to.
    pub(super) fn sending(&mut self) -> Arc<AtomicBool> {
        let flag = Arc::new(AtomicBool::new(false));
        self.sent = false;
        self.sending = Some(Arc::clone(&flag));
        flag
    }

    pub(super) fn is_sent(&self) -> bool {
        self.sent
            || self
                .sending
                .as_ref()
                .is_some_and(|flag| flag.load(Ordering::Acquire))
    }

    /// The client gets `error` instead of an answer.
    pub(super) const fn fail(&mut self, error: &ApiError) {
        let (status, code) = error.status_and_code();
        self.status = Some(status);
        self.error_code = Some(code);
    }

    /// The answer for the client. With `hides_usage`, a stream loses the usage event that only
    /// `GateKeeper` asked for. The errors in a stream or a JSON answer of a global model lose their
    /// text.
    pub(super) fn relay(mut self, answer: reqwest::Response, hides_usage: bool) -> Response {
        let (head, upstream) = http::Response::<reqwest::Body>::from(answer).into_parts();
        self.extensions = head.extensions;
        let is_global = self.request.model.global.is_some();
        let mut headers = headers::to_client(&head.headers, is_global);
        let kind = headers.get(CONTENT_TYPE).map(HeaderValue::as_bytes);
        let is_stream = kind
            .and_then(|kind| kind.get(..EVENT_STREAM.len()))
            .is_some_and(|kind| kind.eq_ignore_ascii_case(EVENT_STREAM));
        let held_capacity = usize::try_from(upstream.size_hint().lower())
            .ok()
            .filter(|&length| length <= MAX_KEPT);
        let format = if !head.status.is_success() {
            Format::Unread
        } else if !is_stream
            && is_global
            && let Some(capacity) = held_capacity
        {
            headers.remove(CONTENT_LENGTH);
            Format::Held(Vec::with_capacity(capacity))
        } else if !self.request.operation.is_limited {
            Format::Unread
        } else if !is_stream {
            Format::Json(JsonAnswer::default())
        } else if hides_usage || is_global {
            headers.remove(CONTENT_LENGTH);
            Format::Edited {
                framer: Framer::default(),
                hides_usage,
            }
        } else {
            Format::Events(Framer::default())
        };
        self.status = Some(head.status);
        self.is_ended = upstream.is_end_stream();
        let body = MeteredBody {
            upstream,
            format,
            ready: VecDeque::new(),
            idle: IdleTimer::new(upstream::READ_TIMEOUT),
            meter: self,
        };
        let mut response = Response::new(axum::body::Body::new(Forwarded(Some(body))));
        *response.status_mut() = head.status;
        *response.headers_mut() = headers;
        response
    }

    /// Reads an event or a whole answer. Returns whether it only carries usage.
    fn read(&mut self, data: &[u8]) -> bool {
        let was_complete = self.usage.is_complete();
        let is_extra = self.usage.read(data);
        let has_usage = self.request.operation.api == Api::Responses
            && !was_complete
            && self.usage.is_complete();
        if (self.is_unnamed || has_usage)
            && let Some(id) = responses::id(data)
            && let Some(endpoint) = self.endpoint()
        {
            // Before the client sees the id, so that it can go on at once.
            let user = self.request.identity.user_id;
            let (usage, _) = self.usage.finish(self.request.estimated_input);
            let spent = usage.spent(0);
            let tokens = spent.tokens_in.saturating_add(spent.tokens_out);
            let responses = &self.state.proxy.responses;
            let inserted = responses.insert(&id, user, endpoint, tokens);
            self.response_id =
                (inserted && !self.usage.is_complete()).then(|| id.into_owned().into_boxed_str());
            self.is_unnamed = false;
        }
        is_extra
    }

    /// Reads an event or a whole answer that may not be passed on as it is.
    fn edit(&mut self, data: &[u8], hides_usage: bool) -> Edit {
        if self.read(data) && hides_usage {
            return Edit::Hide;
        }
        if self.request.model.global.is_some()
            && let Some((names, data)) = upstream_error::retell(data)
        {
            names.log(self.endpoint().map(|key| key.id), self.status);
            return Edit::Replace(data);
        }
        Edit::Keep
    }

    /// The one that was asked last.
    pub(super) fn endpoint(&self) -> Option<EndpointKey> {
        let model = &self.request.model;
        let route = model.routes.get(self.route?)?;
        Some(EndpointKey::new(model, route))
    }

    fn completion(&mut self) -> Completion {
        self.stop_waiting();
        let request = &self.request;
        // An error costs nothing. A request that was cut off has probably used what it was sent.
        let is_used = self.is_sent()
            && request.operation.is_limited
            && self.status.is_none_or(|status| status.is_success());
        let (usage, estimated) = if is_used {
            self.usage.finish(request.estimated_input)
        } else {
            (Usage::default(), false)
        };
        if estimated
            && usage.output > 0
            && let Some(id) = self.response_id.as_deref()
            && let Some(endpoint) = self.endpoint()
        {
            let spent = usage.spent(0);
            let tokens = spent.tokens_in.saturating_add(spent.tokens_out);
            self.state
                .proxy
                .responses
                .insert(id, request.identity.user_id, endpoint, tokens);
        }
        let endpoint = self
            .route
            .and_then(|index| request.model.routes.get(index))
            .map(|route| Arc::clone(&route.endpoint));
        // Many clients leave as soon as they have the last event, before the end of the stream.
        let has_left = !self.is_ended && (self.status.is_none() || estimated);
        let (status, error_code) = match self.status {
            Some(status) if !has_left => {
                let is_error = status.is_client_error() || status.is_server_error();
                let code = self
                    .error_code
                    .or_else(|| is_error.then_some("upstream_error"));
                (status.as_u16(), code)
            }
            _ => (CLIENT_CLOSED, Some("client_closed")),
        };
        let cost_nusd = request.model.prices.cost_nusd(&usage);
        // Commit monthly spend and free the running slot atomically.
        let permit = self.request.permit.take();
        let charged = permit.map_or_else(Charged::default, |permit| {
            let spent = usage.spent(cost_nusd);
            let warn_percent = self.state.live.load().warn_percent;
            let of = permit.charges();
            let crossed = permit.finish(spent, warn_percent);
            if !crossed.is_empty() {
                self.state.limits_changed.send_replace(());
            }
            Charged { spent, of, crossed }
        });
        let request = &self.request;
        Completion {
            ts: request.now,
            identity: request.identity.clone(),
            model: Arc::clone(&request.model),
            endpoint,
            api: request.operation.name,
            status,
            error_code,
            queued: self.queued,
            duration: request.arrived.elapsed(),
            ttfb: self.ttfb,
            usage,
            cost_nusd,
            estimated,
            user_agent: request.user_agent.clone(),
            bytes_in: request.request_bytes,
            bytes_out: self.bytes_out,
            charged,
        }
    }
}

impl Drop for Meter {
    fn drop(&mut self) {
        let completion = self.completion();
        self.state.shared.ledger.add(&completion);
        if let Some(place) = self.place.take() {
            place.send(completion);
        }
    }
}

/// Lazily armed idle deadline: allocates no [`Sleep`] until `upstream` returns `Poll::Pending`.
struct IdleTimer {
    deadline: Instant,
    sleep: Option<Pin<Box<Sleep>>>,
}

impl IdleTimer {
    fn new(timeout: Duration) -> Self {
        Self {
            deadline: Instant::now() + timeout,
            sleep: None,
        }
    }

    fn reset(&mut self, timeout: Duration) {
        self.deadline = Instant::now() + timeout;
    }

    fn poll_expired(&mut self, cx: &mut Context<'_>) -> bool {
        loop {
            let sleep = self
                .sleep
                .get_or_insert_with(|| Box::pin(tokio::time::sleep_until(self.deadline)));
            if sleep.as_mut().poll(cx).is_pending() {
                return false;
            }
            if Instant::now() >= self.deadline {
                return true;
            }
            sleep.as_mut().reset(self.deadline);
        }
    }
}

/// Passes the answer on as it arrives, while the meter reads along.
struct MeteredBody {
    upstream: reqwest::Body,
    format: Format,
    /// Pieces to forward next.
    ready: VecDeque<Bytes>,
    idle: IdleTimer,
    /// Declared last: the request to the upstream ends before its slot is free.
    meter: Meter,
}

enum Format {
    Json(JsonAnswer),
    /// An answer that is changed if it tells of an error. One over [`MAX_KEPT`] passes as it is.
    Held(Vec<u8>),
    Events(Framer),
    /// Events of which some may be hidden or changed.
    Edited {
        framer: Framer,
        hides_usage: bool,
    },
    Unread,
}

impl MeteredBody {
    /// Whether the answer is there but for its usage.
    const fn is_awaited(&self) -> bool {
        !self.meter.is_ended && self.meter.usage.is_awaited()
    }

    fn read(&mut self, chunk: Bytes) {
        let meter = &mut self.meter;
        match &mut self.format {
            Format::Json(answer) => answer.read(&chunk),
            Format::Held(held) if held.is_empty() && chunk.trim_ascii().is_empty() => {}
            Format::Held(held) if held.len() + chunk.len() <= MAX_KEPT => {
                held.extend_from_slice(&chunk);
                return;
            }
            Format::Held(held) => {
                let next = if meter.request.operation.is_limited {
                    Format::Json(JsonAnswer::filtered(held, &chunk))
                } else {
                    Format::Unread
                };
                if !held.is_empty() {
                    self.ready.push_back(mem::take(held).into());
                }
                self.format = next;
            }
            Format::Events(framer) => framer.read(&chunk, |data| _ = meter.read(data)),
            Format::Edited {
                framer,
                hides_usage,
            } => {
                let ready = &mut self.ready;
                framer.filter(
                    &chunk,
                    |data| meter.edit(data, *hides_usage),
                    |piece| ready.push_back(piece),
                );
                return;
            }
            Format::Unread => {}
        }
        self.ready.push_back(chunk);
    }

    /// Takes what came from the upstream; `None` is its end. An error ends the connection to the
    /// client, so that it does not take what it has for the whole answer.
    fn receive(&mut self, next: Option<reqwest::Result<Frame<Bytes>>>) -> io::Result<()> {
        let frame = match next.transpose() {
            Ok(frame) => frame,
            Err(error) => return Err(self.abort(&upstream::cause(error))),
        };
        let is_last = frame.is_none();
        if let Some(Ok(chunk)) = frame.map(Frame::into_data) {
            if !chunk.is_empty() {
                self.idle.reset(upstream::READ_TIMEOUT);
            }
            self.read(chunk);
        }
        // hyper does not ask again after the last byte of a known length.
        if is_last || self.upstream.is_end_stream() {
            self.end();
        }
        Ok(())
    }

    fn abort(&mut self, cause: &str) -> io::Error {
        let endpoint = self.meter.endpoint();
        let (endpoint, global) = endpoint.map(|key| (key.id, key.global)).unzip();
        tracing::warn!(endpoint, global, cause, "an answer broke off");
        self.meter.is_ended = true;
        self.meter.error_code = Some("upstream_disconnected");
        io::ErrorKind::ConnectionAborted.into()
    }

    fn end(&mut self) {
        let meter = &mut self.meter;
        meter.is_ended = true;
        match mem::replace(&mut self.format, Format::Unread) {
            Format::Json(answer) => _ = meter.read(answer.as_bytes()),
            Format::Held(held) => {
                let answer = match meter.edit(&held, false) {
                    Edit::Replace(data) => data,
                    Edit::Keep | Edit::Hide => held,
                };
                self.ready.push_back(answer.into());
            }
            Format::Events(mut framer) => {
                framer.finish(|data| {
                    meter.read(data);
                    Edit::Keep
                });
            }
            Format::Edited {
                mut framer,
                hides_usage,
            } => {
                let rest = framer.finish(|data| meter.edit(data, hides_usage));
                self.ready.extend(rest);
            }
            Format::Unread => {}
        }
    }
}

impl Body for MeteredBody {
    type Data = Bytes;
    /// Says nothing about the upstream.
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let this = self.get_mut();
        loop {
            if let Some(piece) = this.ready.pop_front() {
                let meter = &mut this.meter;
                let arrived = meter.request.arrived;
                meter.ttfb.get_or_insert_with(|| arrived.elapsed());
                meter.bytes_out += piece.len() as u64;
                return Poll::Ready(Some(Ok(Frame::data(piece))));
            }
            if this.meter.is_ended {
                return Poll::Ready(None);
            }
            let next = match Pin::new(&mut this.upstream).poll_frame(cx) {
                Poll::Ready(next) => next,
                Poll::Pending if this.idle.poll_expired(cx) => {
                    return Poll::Ready(Some(Err(this.abort("response body timed out"))));
                }
                Poll::Pending => return Poll::Pending,
            };
            if let Err(error) = this.receive(next) {
                return Poll::Ready(Some(Err(error)));
            }
        }
    }

    fn is_end_stream(&self) -> bool {
        self.ready.is_empty() && self.meter.is_ended
    }
}

/// What the client gets. If it leaves while only the usage is still to come, the body goes to
/// [`read_on`]; it is there until then.
struct Forwarded(Option<MeteredBody>);

impl Body for Forwarded {
    type Data = Bytes;
    type Error = io::Error;

    fn poll_frame(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
    ) -> Poll<Option<Result<Frame<Bytes>, io::Error>>> {
        let body = self.get_mut().0.as_mut();
        body.map_or(Poll::Ready(None), |body| Pin::new(body).poll_frame(cx))
    }

    fn is_end_stream(&self) -> bool {
        self.0.as_ref().is_none_or(Body::is_end_stream)
    }
}

impl Drop for Forwarded {
    fn drop(&mut self) {
        let Some(body) = self.0.take().filter(MeteredBody::is_awaited) else {
            return;
        };
        let state = &body.meter.state;
        let user = (state.realm, body.meter.request.identity.user_id);
        let Some(turn) = state.shared.read_ons.start(user) else {
            return;
        };
        let span = state.span();
        // Detached: `records::run` waits for it, because the meter holds a place in its queue.
        tokio::spawn(read_on(turn, body).instrument(span));
    }
}

/// Reads the usage of an answer whose client has left. What the request occupies stays taken until
/// then, or until the time, the bytes or the records come to their end or the text goes on.
async fn read_on(_turn: Arc<()>, mut body: MeteredBody) {
    let state = Arc::clone(&body.meter.state);
    let usage = async {
        let mut left = READ_ON_BYTES;
        while body.is_awaited() {
            let next = body.upstream.frame().await;
            let length = match &next {
                Some(Ok(frame)) => frame.data_ref().map_or(0, Bytes::len),
                _ => 0,
            };
            let Some(rest) = left.checked_sub(length) else {
                return;
            };
            left = rest;
            // An error ends the body, which is all there is to do about it.
            _ = body.receive(next);
            body.ready.clear();
        }
    };
    tokio::select! {
        biased;
        () = state.proxy.records.closed() => {}
        _ = timeout(READ_ON_TIME, usage) => {}
    }
}

/// The answers that are being read on, by user: each holds a clone.
#[derive(Default)]
pub struct ReadOns(Mutex<HashMap<(Realm, i64), Arc<()>>>);

impl ReadOns {
    /// `None` if the user or the server has too many.
    fn start(&self, user: (Realm, i64)) -> Option<Arc<()>> {
        let mut users = self.0.lock();
        users.retain(|_, turns| Arc::strong_count(turns) > 1);
        let all: usize = users.values().map(|it| Arc::strong_count(it) - 1).sum();
        if all >= MAX_ALL_READ_ONS {
            return None;
        }
        let turns = users.entry(user).or_default();
        let turn = (Arc::strong_count(turns) <= MAX_READ_ONS).then(|| Arc::clone(turns));
        drop(users);
        turn
    }
}

/// A JSON answer, of which at most [`MAX_KEPT`] bytes are kept. `null` takes the place of a top-level
/// value over [`MAX_VALUE`], such as a list of embeddings.
///
/// Up to [`MAX_VALUE`] total bytes, no top-level value can exceed [`MAX_VALUE`], so the raw bytes
/// are kept verbatim without running the byte-by-byte scanner.
#[derive(Default)]
enum JsonAnswer {
    #[default]
    Empty,
    Single(Bytes),
    Multi(Vec<u8>),
    Filtered(JsonFilter),
}

impl JsonAnswer {
    fn filtered(first: &[u8], second: &[u8]) -> Self {
        let mut filter = JsonFilter::default();
        filter.read(first);
        filter.read(second);
        Self::Filtered(filter)
    }

    fn read(&mut self, chunk: &Bytes) {
        if chunk.is_empty() {
            return;
        }
        match self {
            Self::Empty => {
                if chunk.len() <= MAX_VALUE {
                    *self = Self::Single(chunk.clone());
                } else {
                    *self = Self::filtered(chunk, &[]);
                }
            }
            Self::Single(first) => {
                if first.len() + chunk.len() <= MAX_VALUE {
                    let mut buf = Vec::with_capacity(first.len() + chunk.len());
                    buf.extend_from_slice(first);
                    buf.extend_from_slice(chunk);
                    *self = Self::Multi(buf);
                } else {
                    *self = Self::filtered(first, chunk);
                }
            }
            Self::Multi(buf) => {
                if buf.len() + chunk.len() <= MAX_VALUE {
                    buf.extend_from_slice(chunk);
                } else {
                    *self = Self::filtered(buf, chunk);
                }
            }
            Self::Filtered(filter) => filter.read(chunk),
        }
    }

    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Empty => &[],
            Self::Single(chunk) => chunk,
            Self::Multi(buf) => buf,
            Self::Filtered(filter) => &filter.kept,
        }
    }
}

#[derive(Default)]
struct JsonFilter {
    kept: Vec<u8>,
    depth: u32,
    in_string: bool,
    is_escaped: bool,
    /// Where the present top-level value starts in `kept`; 0 between two.
    value: usize,
    /// The rest of the present top-level value is not kept.
    is_skipping: bool,
}

impl JsonFilter {
    fn read(&mut self, chunk: &[u8]) {
        if self.kept.len() == MAX_KEPT {
            return; // what is cut off here is not readable
        }
        if !self.is_skipping {
            let needed =
                self.kept.len() + chunk.len().min(MAX_KEPT - self.kept.len()).min(MAX_VALUE);
            if needed > self.kept.capacity() {
                let target = needed.next_power_of_two().min(MAX_KEPT);
                self.kept.reserve_exact(target - self.kept.len());
            }
        }
        for &byte in chunk {
            if self.kept.len() == MAX_KEPT {
                return; // what is cut off here is not readable
            }
            self.step(byte);
        }
    }

    fn step(&mut self, byte: u8) {
        if self.in_string {
            let is_escaped = mem::take(&mut self.is_escaped);
            self.is_escaped = byte == b'\\' && !is_escaped;
            self.in_string = byte != b'"' || is_escaped;
        } else {
            match byte {
                b'"' => self.in_string = true,
                b'[' | b'{' => self.depth += 1,
                b']' | b'}' => self.depth = self.depth.saturating_sub(1),
                _ => {}
            }
            if self.depth == 0 || self.depth == 1 && byte == b',' {
                self.value = 0;
                self.is_skipping = false;
            }
        }
        if self.is_skipping {
            return;
        }
        self.kept.push(byte);
        if self.depth == 1 && byte == b':' && !self.in_string {
            self.value = self.kept.len();
        } else if self.value > 0 && self.kept.len() - self.value > MAX_VALUE {
            self.kept.truncate(self.value);
            self.kept.extend_from_slice(b"null");
            self.is_skipping = true;
        }
    }
}

#[cfg(test)]
pub(super) use self::tests::test_meter;

#[cfg(test)]
mod tests {
    use futures_util::stream;
    use tokio::{sync::mpsc, task::yield_now};
    use tokio_util::sync::CancellationToken;

    use super::*;
    use crate::{proxy::records, server::testing::until};

    /// What is kept of `json`, however it is cut.
    fn kept(json: &str) -> String {
        let [whole, small] = [json.len(), 7].map(|length| {
            let mut answer = JsonAnswer::default();
            for chunk in json.as_bytes().chunks(length) {
                answer.read(&Bytes::copy_from_slice(chunk));
                assert!(answer.as_bytes().len() <= MAX_KEPT);
            }
            String::from_utf8(answer.as_bytes().to_vec()).expect("UTF-8")
        });
        assert!(whole == small, "it depends on the chunks");
        whole
    }

    #[test]
    fn only_large_values_of_a_json_answer_are_left_out() {
        let small = r#"{"id":"r\\\"}","data":[{"a":",:"}],"usage":{"total_tokens":3}}"#;
        assert_eq!(kept(small), small);
        for length in MAX_VALUE - 4..MAX_VALUE + 2 {
            let json = format!(r#"{{"data":"{}","usage":{{"x":3}}}}"#, "x".repeat(length));
            let expected = r#"{"data":null,"usage":{"x":3}}"#;
            // The quotes count too.
            let is_whole = length + 2 <= MAX_VALUE;
            assert!(
                kept(&json) == if is_whole { &json } else { expected },
                "{length}"
            );
        }

        // Brackets, commas, colons and quotes in the text must not end the value.
        let part = r#"{"b":[0.5,-1],"t":"\"]},\\"},"#.repeat(MAX_KEPT / 10);
        for (case, json, expected) in [
            (
                "a large list, usage behind it",
                format!(r#"{{"id":"r","data":[{part}1],"usage":{{"x":3}},"y":2}}"#),
                Some(r#"{"id":"r","data":null,"usage":{"x":3},"y":2}"#),
            ),
            (
                "a large text, usage before it",
                format!(
                    r#"{{"usage":{{"x":3}},"b64":"{}"}}"#,
                    "a:,}".repeat(MAX_KEPT)
                ),
                Some(r#"{"usage":{"x":3},"b64":null}"#),
            ),
            (
                "two large values",
                format!(r#"{{"a":[{part}1],"b":[{part}1]}}"#),
                Some(r#"{"a":null,"b":null}"#),
            ),
            (
                "many small values",
                format!("{{{}\"usage\":1}}", r#""a":1,"#.repeat(MAX_KEPT)),
                None,
            ),
            ("no object", format!("[{part}1]"), None),
            ("not JSON", "x".repeat(2 * MAX_KEPT), None),
        ] {
            let kept = kept(&json);
            let is_json = serde_json::from_str::<serde::de::IgnoredAny>(&kept).is_ok();
            assert_eq!(is_json.then_some(&*kept), expected, "{case}");
        }
    }

    fn filtered(chunks: &[&[u8]]) -> Vec<u8> {
        let mut filter = JsonFilter::default();
        for chunk in chunks {
            filter.read(chunk);
            assert!(filter.kept.capacity() <= MAX_KEPT);
        }
        filter.kept
    }

    fn assert_filtered_cap(answer: &JsonAnswer) {
        let JsonAnswer::Filtered(filter) = answer else {
            panic!("expected Filtered variant");
        };
        assert!(
            filter.kept.capacity() <= MAX_KEPT,
            "capacity {} exceeded MAX_KEPT",
            filter.kept.capacity()
        );
    }

    #[test]
    fn json_answer_fast_paths_and_transitions_match_filter() {
        assert_eq!(size_of::<JsonAnswer>(), 40);
        assert_eq!(size_of::<Format>(), 48);

        let empty = Bytes::new();

        // Empty -> Empty on empty chunk, Empty -> Single (zero-copy) <= MAX_VALUE.
        let mut answer = JsonAnswer::default();
        answer.read(&empty);
        assert!(matches!(answer, JsonAnswer::Empty));
        assert_eq!(answer.as_bytes(), b"");

        let exact = Bytes::from(vec![b'a'; MAX_VALUE]);
        answer.read(&exact);
        answer.read(&empty);
        assert!(matches!(answer, JsonAnswer::Single(_)));
        assert_eq!(answer.as_bytes().as_ptr(), exact.as_ptr());
        assert_eq!(answer.as_bytes(), exact.as_ref());

        // Empty -> Filtered at exact MAX_VALUE + 1 boundary.
        let exact_plus_one = Bytes::from(vec![b'a'; MAX_VALUE + 1]);
        let mut answer = JsonAnswer::default();
        answer.read(&exact_plus_one);
        assert_filtered_cap(&answer);
        assert_eq!(answer.as_bytes(), exact_plus_one.as_ref());

        // Single(MAX_VALUE) + 1 byte -> Filtered at exact MAX_VALUE + 1 boundary.
        let (head, one) = exact_plus_one.split_at(MAX_VALUE);
        let head = Bytes::copy_from_slice(head);
        let one = Bytes::copy_from_slice(one);
        let mut answer = JsonAnswer::default();
        answer.read(&head);
        assert!(matches!(answer, JsonAnswer::Single(_)));
        assert_eq!(answer.as_bytes().as_ptr(), head.as_ptr());
        answer.read(&one);
        assert_filtered_cap(&answer);
        assert_eq!(answer.as_bytes(), exact_plus_one.as_ref());

        // Empty -> Filtered with oversized JSON value > MAX_VALUE.
        let large_value = format!(
            r#"{{"data":"{}","usage":{{"x":3}}}}"#,
            "x".repeat(MAX_VALUE)
        );
        let large_bytes = Bytes::from(large_value.into_bytes());
        assert!(large_bytes.len() > MAX_VALUE);
        let mut answer = JsonAnswer::default();
        answer.read(&large_bytes);
        assert_filtered_cap(&answer);
        assert_eq!(answer.as_bytes(), filtered(&[&large_bytes]).as_slice());

        // Single -> Filtered when second chunk crosses MAX_VALUE.
        let (head, tail) = large_bytes.split_at(MAX_VALUE / 2);
        let head = Bytes::copy_from_slice(head);
        let tail = Bytes::copy_from_slice(tail);
        let mut answer = JsonAnswer::default();
        answer.read(&head);
        assert!(matches!(answer, JsonAnswer::Single(_)));
        assert_eq!(answer.as_bytes().as_ptr(), head.as_ptr());
        answer.read(&tail);
        assert_filtered_cap(&answer);
        assert_eq!(answer.as_bytes(), filtered(&[&head, &tail]).as_slice());

        // Single -> Multi (<= MAX_VALUE, including exact boundary) -> Filtered (> MAX_VALUE).
        let (c1, rest) = large_bytes.split_at(MAX_VALUE / 2);
        let (c2, c3) = rest.split_at(MAX_VALUE - c1.len());
        let [c1, c2, c3] = [c1, c2, c3].map(Bytes::copy_from_slice);
        let mut answer = JsonAnswer::default();
        answer.read(&c1);
        assert!(matches!(answer, JsonAnswer::Single(_)));
        answer.read(&c2);
        answer.read(&empty);
        assert!(matches!(answer, JsonAnswer::Multi(_)));
        assert_eq!(answer.as_bytes().len(), MAX_VALUE);
        assert_eq!(answer.as_bytes(), [c1.as_ref(), c2.as_ref()].concat());
        answer.read(&c3);
        assert_filtered_cap(&answer);
        assert_eq!(answer.as_bytes(), filtered(&[&c1, &c2, &c3]).as_slice());

        // Multi -> Filtered when many small values cross MAX_VALUE without truncation.
        let many_small = format!("{{{}\"usage\":1}}", r#""a":1,"#.repeat(MAX_VALUE / 4));
        let raw = many_small.as_bytes();
        assert!(raw.len() > MAX_VALUE && raw.len() < MAX_KEPT);
        let (p1, rest) = raw.split_at(100);
        let (p2, p3) = rest.split_at(MAX_VALUE - 200);
        let [p1, p2, p3] = [p1, p2, p3].map(Bytes::copy_from_slice);
        let mut answer = JsonAnswer::default();
        answer.read(&p1);
        answer.read(&p2);
        assert!(matches!(answer, JsonAnswer::Multi(_)));
        answer.read(&p3);
        assert_filtered_cap(&answer);
        assert_eq!(answer.as_bytes(), raw);
    }

    fn check_cap_sequence(bytes: &[u8], sizes: &[usize]) {
        let mut answer = JsonAnswer::default();
        let mut offset = 0;
        for &size in sizes {
            answer.read(&Bytes::copy_from_slice(&bytes[offset..offset + size]));
            offset += size;
            if matches!(answer, JsonAnswer::Filtered(_)) {
                assert_filtered_cap(&answer);
            }
        }
        assert_eq!(answer.as_bytes(), &bytes[..MAX_KEPT]);
    }

    #[test]
    fn json_filter_capacity_stays_within_max_kept() {
        let non_skipping = r#""a":1,"#.repeat(MAX_KEPT / 2);
        let bytes = non_skipping.as_bytes();
        check_cap_sequence(bytes, &[MAX_VALUE - 1, 2, MAX_VALUE, MAX_VALUE, MAX_VALUE]);
        check_cap_sequence(
            bytes,
            &[
                100_000,
                MAX_VALUE - 100_001,
                2,
                MAX_VALUE,
                MAX_VALUE,
                MAX_VALUE,
            ],
        );
        for (first, second) in [(200_000, 900_000), (131_073, 950_000)] {
            let answer = JsonAnswer::filtered(&bytes[..first], &bytes[first..first + second]);
            assert_filtered_cap(&answer);
            assert_eq!(answer.as_bytes(), &bytes[..MAX_KEPT]);
        }
    }

    pub(in crate::proxy) async fn test_meter(
        state: Arc<AppState>,
        model: Arc<Model>,
        operation: &'static Operation,
    ) -> Meter {
        let place = state.proxy.records.reserve().await.expect("place");
        let identity = Identity {
            realm: state.realm,
            user_id: 1,
            username: "alice".into(),
            key_id: 1,
            key_fingerprint: "SHA512:x".into(),
            is_admin_key: false,
            conn_id: 1,
            ip: [192, 0, 2, 1].into(),
            ip_str: "192.0.2.1".into(),
        };
        Meter::new(
            state,
            place,
            Admitted {
                identity,
                model,
                operation,
                permit: None,
                now: Timestamp::UNIX_EPOCH,
                arrived: Instant::now(),
                request_bytes: 0,
                estimated_input: 10,
                user_agent: None,
            },
        )
    }

    async fn test_body(
        state: Arc<AppState>,
        upstream: reqwest::Body,
        format: Format,
        operation: &'static Operation,
    ) -> MeteredBody {
        let model = Arc::new(crate::catalog::testing::model(Arc::from([])));
        let meter = test_meter(state, model, operation).await;
        MeteredBody {
            upstream,
            format,
            ready: VecDeque::new(),
            idle: IdleTimer::new(upstream::READ_TIMEOUT),
            meter,
        }
    }

    /// An answer that is what the test sends.
    fn upstream() -> (mpsc::Sender<reqwest::Result<Bytes>>, reqwest::Body) {
        let (sender, receiver) = mpsc::channel(4);
        let chunks = stream::unfold(receiver, |mut receiver| async move {
            receiver.recv().await.map(|item| (item, receiver))
        });
        (sender, reqwest::Body::wrap_stream(chunks))
    }

    #[tokio::test]
    async fn format_held_overflow_forwards_and_filters() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = crate::server::testing::state(&dir);

        // A single chunk over MAX_KEPT must not push an empty leading Bytes frame.
        let mut single = test_body(
            Arc::clone(&state),
            reqwest::Body::from(Vec::new()),
            Format::Held(Vec::new()),
            &super::super::OPERATIONS[2],
        )
        .await;
        let big = Bytes::from(format!(
            r#"{{"usage":{{"x":3}},"b64":"{}"}}"#,
            "a".repeat(MAX_KEPT)
        ));
        single.read(big.clone());
        assert_eq!(single.ready.len(), 1);
        assert_eq!(single.ready.pop_front().as_ref(), Some(&big));
        let Format::Json(answer) = &single.format else {
            panic!("expected Format::Json after single-chunk overflow");
        };
        assert_filtered_cap(answer);
        assert_eq!(answer.as_bytes(), br#"{"usage":{"x":3},"b64":null}"#);

        // Two-chunk overflow forwards the held bytes followed by the overflowing chunk.
        let mut body = test_body(
            Arc::clone(&state),
            reqwest::Body::from(Vec::new()),
            Format::Held(Vec::new()),
            &super::super::OPERATIONS[2],
        )
        .await;
        let held = Bytes::from(format!(
            r#"{{"usage":{{"x":3}},"b64":"{}"#,
            "a".repeat(200_000)
        ));
        let overflow = Bytes::from(format!(r#"{}"}}"#, "a".repeat(900_000)));
        assert!(held.len() <= MAX_KEPT && held.len() + overflow.len() > MAX_KEPT);

        body.read(held.clone());
        assert_eq!(body.ready, VecDeque::new());
        assert!(matches!(body.format, Format::Held(_)));

        body.read(overflow.clone());
        assert_eq!(body.ready.pop_front().as_ref(), Some(&held));
        assert_eq!(body.ready.pop_front().as_ref(), Some(&overflow));
        assert_eq!(body.ready, VecDeque::new());
        let Format::Json(answer) = &body.format else {
            panic!("expected Format::Json after overflow");
        };
        assert_filtered_cap(answer);
        assert_eq!(answer.as_bytes(), br#"{"usage":{"x":3},"b64":null}"#);

        // Unlimited operation (count_tokens) transitions straight to Unread without filtering.
        let mut unlimited = test_body(
            state,
            reqwest::Body::from(Vec::new()),
            Format::Held(Vec::new()),
            &super::super::OPERATIONS[6],
        )
        .await;
        unlimited.read(held.clone());
        assert!(matches!(unlimited.format, Format::Held(_)));
        unlimited.read(overflow.clone());
        assert_eq!(unlimited.ready.pop_front().as_ref(), Some(&held));
        assert_eq!(unlimited.ready.pop_front().as_ref(), Some(&overflow));
        assert!(matches!(unlimited.format, Format::Unread));
    }

    #[tokio::test]
    async fn meter_is_sent_tracks_sending_and_set_sent() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = crate::server::testing::state(&dir);
        let model = Arc::new(crate::catalog::testing::model(Arc::from([])));
        let mut meter = test_meter(state, model, &super::super::OPERATIONS[0]).await;

        assert!(!meter.is_sent());
        let flag = meter.sending();
        assert!(!meter.is_sent());
        assert_eq!(Arc::strong_count(&flag), 2);
        flag.store(true, Ordering::Release);
        assert!(meter.is_sent());

        meter.set_sent(false);
        assert!(!meter.is_sent());
        assert_eq!(Arc::strong_count(&flag), 1);

        let flag2 = meter.sending();
        assert!(!meter.is_sent());
        meter.set_sent(true);
        assert!(meter.is_sent());
        assert!(!flag2.load(Ordering::Acquire));
        assert_eq!(Arc::strong_count(&flag2), 1);

        let _flag3 = meter.sending();
        assert!(!meter.is_sent());
    }

    #[tokio::test]
    async fn response_id_is_kept_only_when_inserted_and_usage_is_incomplete() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = crate::server::testing::state(&dir);
        let endpoint = crate::catalog::testing::endpoint("http://127.0.0.1:1/v1");
        let route = crate::catalog::Route {
            endpoint: Arc::new(endpoint),
            upstream_name: "m".into(),
        };
        let model = Arc::new(crate::catalog::testing::model(Arc::from([route])));
        let foreign = EndpointKey::new(&model, &model.routes[0]);
        state.proxy.responses.insert("taken", 99, foreign, 1);

        let long = "x".repeat(257);
        for (case, event, expected) in [
            ("oversized", format!(r#"{{"id":"{long}"}}"#), None),
            ("foreign", r#"{"id":"taken"}"#.to_owned(), None),
            (
                "complete usage",
                r#"{"id":"done","usage":{"input_tokens":1,"output_tokens":2}}"#.to_owned(),
                None,
            ),
            (
                "own incomplete",
                r#"{"id":"mine"}"#.to_owned(),
                Some("mine"),
            ),
        ] {
            let mut meter = test_meter(
                Arc::clone(&state),
                Arc::clone(&model),
                &super::super::OPERATIONS[2],
            )
            .await;
            meter.route = Some(0);
            meter.read(event.as_bytes());
            assert_eq!(meter.response_id.as_deref(), expected, "{case}");
        }
    }

    struct Owned {
        _guard: Arc<()>,
    }

    impl AsRef<[u8]> for Owned {
        fn as_ref(&self) -> &[u8] {
            br#"{"usage":{"total_tokens":1}}"#
        }
    }

    #[tokio::test]
    async fn format_json_drops_buffer_on_end_before_body_drops() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = crate::server::testing::state(&dir);
        let guard = Arc::new(());
        let mut body = test_body(
            state,
            reqwest::Body::from(Vec::new()),
            Format::Json(JsonAnswer::default()),
            &super::super::OPERATIONS[2],
        )
        .await;
        body.read(Bytes::from_owner(Owned {
            _guard: Arc::clone(&guard),
        }));
        // Release the outbound copy so only Format::Json retains the allocation.
        body.ready.pop_front().expect("forwarded chunk");
        assert_eq!(Arc::strong_count(&guard), 2);

        body.end();
        assert!(matches!(body.format, Format::Unread));
        assert_eq!(Arc::strong_count(&guard), 1);
    }

    struct FlagWaker(AtomicBool);

    impl std::task::Wake for FlagWaker {
        fn wake(self: Arc<Self>) {
            self.0.store(true, Ordering::Release);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn idle_timer_arms_lazily_ignores_empty_frames_and_aborts_after_silence() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = crate::server::testing::state(&dir);
        let (tx, upstream) = upstream();
        let mut body = test_body(
            state,
            upstream,
            Format::Unread,
            &super::super::OPERATIONS[2],
        )
        .await;
        let flag = Arc::new(FlagWaker(AtomicBool::new(false)));
        let waker = std::task::Waker::from(Arc::clone(&flag));
        let mut cx = Context::from_waker(&waker);

        // Chunk at t=0 arrives immediately without boxing a Sleep.
        tx.send(Ok(Bytes::from_static(b"a"))).await.expect("sent");
        let first = Pin::new(&mut body).poll_frame(&mut cx);
        assert!(
            matches!(first, Poll::Ready(Some(Ok(frame))) if frame.data_ref() == Some(&Bytes::from_static(b"a")))
        );
        assert!(body.idle.sleep.is_none());

        // First Pending at t=0 lazily arms Sleep for 15m.
        assert!(Pin::new(&mut body).poll_frame(&mut cx).is_pending());
        assert!(body.idle.sleep.is_some());

        // Non-empty chunk at t=10m extends deadline to 25m without touching the armed Sleep.
        tokio::time::advance(Duration::from_mins(10)).await;
        tx.send(Ok(Bytes::from_static(b"b"))).await.expect("sent");
        let second = Pin::new(&mut body).poll_frame(&mut cx);
        assert!(
            matches!(second, Poll::Ready(Some(Ok(frame))) if frame.data_ref() == Some(&Bytes::from_static(b"b")))
        );

        // Empty frame at t=12m must not extend deadline beyond 25m.
        tokio::time::advance(Duration::from_mins(2)).await;
        tx.send(Ok(Bytes::new())).await.expect("sent");
        let empty = Pin::new(&mut body).poll_frame(&mut cx);
        assert!(
            matches!(empty, Poll::Ready(Some(Ok(frame))) if frame.data_ref().is_some_and(Bytes::is_empty))
        );
        // Re-register waker on rx and Sleep(15m), then clear flag so t=15m proves Sleep fired.
        assert!(Pin::new(&mut body).poll_frame(&mut cx).is_pending());
        flag.0.store(false, Ordering::Release);

        // At t=15m the original Sleep fires, sees deadline=25m, and re-arms without aborting.
        tokio::time::advance(Duration::from_mins(3)).await;
        assert!(flag.0.swap(false, Ordering::AcqRel));
        assert!(Pin::new(&mut body).poll_frame(&mut cx).is_pending());
        assert!(!body.meter.is_ended);
        assert_eq!(body.meter.error_code, None);

        // Just before t=25m the re-armed timer has not woken or aborted.
        tokio::time::advance(Duration::from_secs(9 * 60 + 59)).await;
        assert!(!flag.0.load(Ordering::Acquire));
        assert!(Pin::new(&mut body).poll_frame(&mut cx).is_pending());
        assert!(!body.meter.is_ended);

        // At t=25m the re-armed timer wakes the waker and aborts with upstream_disconnected.
        tokio::time::advance(Duration::from_secs(1)).await;
        assert!(flag.0.load(Ordering::Acquire));
        let Poll::Ready(Some(Err(error))) = Pin::new(&mut body).poll_frame(&mut cx) else {
            panic!("expected idle timeout error at 25m");
        };
        assert_eq!(error.kind(), io::ErrorKind::ConnectionAborted);
        assert!(body.meter.is_ended);
        assert_eq!(body.meter.error_code, Some("upstream_disconnected"));
    }

    const TEXT: &str = "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hi\"}\n\n";
    const DONE: &str = "data: {\"type\":\"response.output_text.done\"}\n\n";
    const USAGE: &str = "data: {\"response\":{\"usage\":{\"input_tokens\":3}}}\n\n";

    /// The client of `user` leaves after it got `events`. The sender is closed once the upstream is
    /// dropped.
    async fn leave(
        state: &Arc<AppState>,
        user: i64,
        events: &[&'static str],
    ) -> mpsc::Sender<reqwest::Result<Bytes>> {
        let (sender, upstream) = upstream();
        let format = Format::Events(Framer::default());
        let mut body = test_body(
            Arc::clone(state),
            upstream,
            format,
            &super::super::OPERATIONS[2],
        )
        .await;
        body.meter.request.identity.user_id = user;
        body.meter.set_sent(true);
        body.meter.status = Some(StatusCode::OK);
        let mut body = Forwarded(Some(body));
        for &event in events {
            sender.send(Ok(event.into())).await.expect("it reads");
            body.frame().await.expect("a frame").expect("no error");
        }
        drop(body);
        yield_now().await; // a task that reads on sets its timer
        sender
    }

    #[tokio::test(start_paused = true)]
    async fn an_answer_is_read_on_for_its_usage_until_a_limit_or_the_end() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = crate::server::testing::state(&dir);
        let stop = CancellationToken::new();
        let writer = tokio::spawn(records::run(Arc::clone(&state), stop.clone()));
        let begun = Instant::now();

        let upstream = leave(&state, 1, &[DONE, TEXT]).await;
        assert!(upstream.is_closed(), "the text goes on");
        for last in [TEXT, USAGE] {
            let upstream = leave(&state, 1, &[TEXT, DONE]).await;
            assert!(!upstream.is_closed(), "the usage is missing");
            upstream.send(Ok(last.into())).await.expect("it reads");
            until(|| upstream.is_closed()).await;
        }
        drop(leave(&state, 1, &[DONE]).await);
        until(|| {
            state
                .shared
                .read_ons
                .0
                .lock()
                .values()
                .all(|turns| Arc::strong_count(turns) == 1)
        })
        .await;
        let upstream = leave(&state, 1, &[DONE]).await;
        let half = Bytes::from(vec![b' '; READ_ON_BYTES / 2 + 1]);
        upstream.send(Ok(half.clone())).await.expect("it reads");
        until(|| upstream.capacity() == upstream.max_capacity()).await;
        assert!(!upstream.is_closed(), "half of the bytes");
        upstream.send(Ok(half)).await.expect("it reads");
        until(|| upstream.is_closed()).await;
        assert!(begun.elapsed() < READ_ON_TIME);

        let upstream = leave(&state, 1, &[DONE]).await;
        tokio::time::advance(READ_ON_TIME.saturating_sub(Duration::from_millis(1))).await;
        yield_now().await;
        assert!(!upstream.is_closed(), "there is time left");
        tokio::time::advance(Duration::from_millis(1)).await;
        until(|| upstream.is_closed()).await;

        let upstream = leave(&state, 1, &[DONE]).await;
        let stopped = Instant::now();
        stop.cancel();
        until(|| upstream.is_closed()).await;
        assert!(stopped.elapsed() < READ_ON_TIME);
        writer.await.expect("no panic");

        let rows = state.db.read(|conn| {
            let mut rows =
                conn.prepare("SELECT status, estimated, tok_in FROM usage ORDER BY id")?;
            let rows = rows.query_map([], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
            rows.collect::<rusqlite::Result<Vec<(u16, bool, i64)>>>()
        });
        let cut_off = (499, true, 10);
        let expected = [
            cut_off,
            cut_off,
            (200, false, 3),
            (200, true, 10),
            cut_off,
            cut_off,
            cut_off,
        ];
        assert_eq!(rows.await.expect("rows"), expected);
    }

    #[tokio::test(start_paused = true)]
    async fn only_so_many_answers_are_read_on_for_a_user_and_for_all() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = crate::server::testing::state(&dir);
        let full = MAX_ALL_READ_ONS / MAX_READ_ONS;
        let users = (0..).take(full + 1);
        let mut upstreams = Vec::new();
        for user in users.flat_map(|user| [user; MAX_READ_ONS + 1]) {
            upstreams.push(leave(&state, user, &[DONE]).await);
        }
        for (n, of_user) in upstreams.chunks(MAX_READ_ONS + 1).enumerate() {
            let open = of_user.iter().filter(|upstream| !upstream.is_closed());
            let expected = MAX_READ_ONS * usize::from(n < full);
            assert_eq!(open.count(), expected, "user {n}");
        }
        tokio::time::advance(READ_ON_TIME).await;
        until(|| upstreams.iter().all(mpsc::Sender::is_closed)).await;
        assert!(!leave(&state, 1, &[DONE]).await.is_closed(), "free again");
    }
}
