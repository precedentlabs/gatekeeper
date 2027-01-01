//! The pass-through proxy for the `/v1` routes.
//!
//! A request is read, checked and admitted here, sent by [`upstream`], and its answer passes through
//! [`meter`], which records it however it ends.

pub mod balance;
pub mod body;
pub mod headers;
mod json;
pub mod meter;
pub mod models;
pub mod records;
pub mod responses;
pub mod session_key;
pub mod uploads;
pub mod upstream;
pub mod upstream_error;
pub mod usage;

use std::sync::Arc;

use axum::{
    Extension, Router,
    extract::{Request, State},
    response::Response,
    routing::{any, get, head, post},
};
use gk_policy::Denial;
use http::{
    Uri,
    header::{UPGRADE, USER_AGENT},
};
use jiff::Timestamp;
use serde_json::Map;
use tokio::{task::block_in_place, time::Instant};

use self::{
    body::Body,
    meter::{Admitted, Meter},
    records::Records,
    responses::{EndpointKey, Responses},
    session_key::SessionKey,
    uploads::Uploads,
    upstream::Outgoing,
};
use crate::{
    audit::{Event, Kind, REASON, Severity},
    catalog::{Api, EndpointRoute, Model, Route, UserToken},
    error::{ApiError, Dialect},
    filter,
    ssh::Identity,
    state::{AppState, Shared, Snapshot},
    store::usage::COUNT_TOKENS,
};

/// Up to this size, work on a body takes few milliseconds.
const LARGE_BODY: usize = 1 << 20;

/// What requests share, besides the balancer.
pub struct ProxyState {
    pub responses: Responses,
    pub records: Records,
    pub uploads: Uploads,
}

impl ProxyState {
    pub fn new(shared: &Shared) -> Self {
        let config = &shared.config;
        let of_realm = config.upload_memory_bytes() / 2;
        let server = Arc::clone(&shared.upload_memory);
        Self {
            responses: Responses::default(),
            records: Records::default(),
            uploads: Uploads::new(config.max_body_bytes(), of_realm, server),
        }
    }
}

/// A route that is passed through.
pub struct Operation {
    /// Below `/v1/`, here and at the endpoint.
    route: EndpointRoute,
    api: Api,
    /// In usage records.
    name: &'static str,
    /// Whether it counts toward limits and takes a slot of the endpoint.
    is_limited: bool,
}

const OPERATIONS: [Operation; 7] = [
    Operation::new(EndpointRoute::ChatCompletions, Api::Chat, "chat"),
    Operation::new(EndpointRoute::Completions, Api::Completions, "completions"),
    Operation::new(EndpointRoute::Responses, Api::Responses, "responses"),
    Operation::new(EndpointRoute::Messages, Api::Messages, "messages"),
    Operation::new(EndpointRoute::Embeddings, Api::Embeddings, "embeddings"),
    Operation::new(EndpointRoute::Rerank, Api::Rerank, "rerank"),
    Operation {
        is_limited: false,
        ..Operation::new(EndpointRoute::CountTokens, Api::Messages, COUNT_TOKENS)
    },
];

impl Operation {
    const fn new(route: EndpointRoute, api: Api, name: &'static str) -> Self {
        Self {
            route,
            api,
            name,
            is_limited: true,
        }
    }
}

pub fn routes() -> Router<Arc<AppState>> {
    let mut routes = Router::new()
        // Claude Code asks whether the server is there.
        .route("/api/hello", head(async || {}))
        .route("/v1/models", get(models::list))
        .route("/v1/models/{*name}", get(models::get))
        .route("/v1/{*path}", any(unsupported));
    for operation in &OPERATIONS {
        let handler = async |State(state): State<Arc<AppState>>,
                             Extension(identity): Extension<Identity>,
                             request: Request| {
            let dialect = Dialect::of_path(request.uri().path());
            relay(&state, identity, operation, request, Timestamp::now)
                .await
                .unwrap_or_else(|error| error.render(dialect))
        };
        routes = routes.route(&format!("/v1/{}", operation.route.path()), post(handler));
    }
    routes
        .method_not_allowed_fallback(unsupported)
        .layer(filter::filter(refuse_websocket))
}

/// Codex tries a WebSocket first, and falls back to HTTP at once only on status 426.
fn refuse_websocket(request: &Request) -> Option<Response> {
    let upgrade = request.headers().get(UPGRADE)?;
    upgrade
        .as_bytes()
        .eq_ignore_ascii_case(b"websocket")
        .then(|| ApiError::WebSocketRefused.render(Dialect::of_path(request.uri().path())))
}

async fn unsupported(uri: Uri) -> Response {
    ApiError::UnsupportedEndpoint.render(Dialect::of_path(uri.path()))
}

/// Passes one request through. `clock` is read when the whole request is there.
async fn relay(
    state: &Arc<AppState>,
    identity: Identity,
    operation: &'static Operation,
    request: Request,
    clock: impl Fn() -> Timestamp + Send,
) -> Result<Response, ApiError> {
    let (head, body) = request.into_parts();
    // Until this returns: with the head of the answer, after which there is no retry. What is still
    // being sent then keeps its memory until the answer ends.
    let upload = state.proxy.uploads.read(identity.user_id, body).await?;
    let bytes = &upload.bytes;
    let (body, session) = off_runtime(bytes.len(), || {
        let body = Body::parse(bytes, operation.api)?;
        let session = SessionKey::find(operation.api, &head.headers, &body);
        Ok::<_, ApiError>((body, session))
    })?;
    let previous = responses::previous_id(&body)?;

    // The last wait before the clock is read.
    let place = state.proxy.records.reserve().await?;
    let live = state.live.load_full();
    let (model, token) = find_model(state, &live, &identity, body.model())?;
    let token = token.cloned();
    if model.global.is_some() && !state.shared.ledger.is_writable() {
        return Err(ApiError::NoEndpoint);
    }
    let speaks = |route: &Route| route.endpoint.apis.contains(operation.api);
    if !model.routes.iter().any(speaks) {
        return Err(ApiError::UnsupportedApi);
    }
    let stored = previous
        .map(|id| {
            let (key, tokens) = state.proxy.responses.get(&id, identity.user_id)?;
            let mut routes = model.routes.iter();
            let route = routes.find(|route| key == EndpointKey::new(&model, route))?;
            Some((route.endpoint.id, tokens))
        })
        .map(|stored| stored.ok_or(ApiError::PreviousResponseNotFound))
        .transpose()?;
    let (forced, stored_tokens) = stored.unzip();

    let (now, arrived) = (clock(), Instant::now());
    let (user, id) = (identity.user_id, model.id);
    let permit = if operation.is_limited {
        let global = model.global.as_ref();
        let assigned = global.map(|global| &global.assignment.limits);
        let permit = live.policy.admit(&state.counters, user, id, assigned, now);
        permit.map(Some)
    } else {
        live.policy.check_open(user, id, now).map(|()| None)
    };
    let permit = permit
        .map_err(|denial| refuse(state, &identity, body.model(), ApiError::Denied(denial)))?;
    drop(live); // the answer may take hours

    let mut meter = Meter::new(
        Arc::clone(state),
        place,
        Admitted {
            identity,
            model: Arc::clone(&model),
            operation,
            permit,
            now,
            arrived,
            request_bytes: bytes.len() as u64,
            estimated_input: body.input_tokens().max(stored_tokens.unwrap_or(0)),
            user_agent: head.headers.get(USER_AGENT).cloned(),
        },
    );
    let outgoing = Outgoing {
        model: &model,
        token: token.as_deref(),
        operation,
        user,
        query: head.uri.query(),
        headers: &head.headers,
        body: &body,
        upload: &upload,
        session,
        forced,
        arrived,
    };
    let answer = match upstream::send(state, &outgoing, &mut meter).await {
        Ok(answer) if model.global.is_some() && upstream_error::is_hidden(answer.status()) => {
            // It costs nothing, also if the client leaves before it is read.
            meter.set_sent(false);
            let endpoint = meter.endpoint().map(|key| key.id);
            Err(upstream_error::read(answer, endpoint).await)
        }
        answer => answer,
    };
    match answer {
        Ok(answer) => Ok(meter.relay(answer, body.hides_usage())),
        Err(error) => {
            meter.fail(&error);
            Err(refuse(state, meter.identity(), body.model(), error))
        }
    }
}

/// Runs `work` on a body of `bytes`. A large one can take half a second, in which this thread must
/// not keep other requests waiting. Needs the multi-threaded runtime for that.
fn off_runtime<T>(bytes: usize, work: impl FnOnce() -> T) -> T {
    if bytes > LARGE_BODY {
        block_in_place(work)
    } else {
        work()
    }
}

/// The published model if the user has any path to it, with the user's token if its provider
/// requires one. Both refusals without a path look the same to the client, whether or not a token
/// is missing too.
fn find_model<'a>(
    state: &AppState,
    live: &'a Snapshot,
    identity: &Identity,
    name: &str,
) -> Result<(Arc<Model>, Option<&'a Arc<UserToken>>), ApiError> {
    let user = identity.user_id;
    let globals = state.shared.globals.load();
    let model = live.catalog.by_name(name);
    let error = match model.and_then(|model| globals.in_force(model)) {
        Some(model) if live.policy.can_use(user, model.id) => match live.user_token(user, &model) {
            Ok(token) => return Ok((model, token)),
            Err(error) => error,
        },
        Some(_) => ApiError::Denied(Denial::NoAccess),
        None => ApiError::ModelNotFound,
    };
    Err(refuse(state, identity, name, error))
}

/// Records why the user did not get `model`, unless that has nothing to do with access.
fn refuse(state: &AppState, identity: &Identity, model: &str, error: ApiError) -> ApiError {
    let reason = match &error {
        ApiError::ModelNotFound => "unknown_model",
        ApiError::Denied(Denial::NoAccess) => "not_allowed",
        ApiError::Denied(Denial::OutsideWindow { .. }) => "outside_window",
        ApiError::Denied(Denial::Monthly { .. }) => "monthly_limit",
        ApiError::Denied(Denial::Rate { .. }) => "rate",
        ApiError::Denied(Denial::Concurrency) => "streams",
        ApiError::EndpointBusy => "endpoint_busy",
        ApiError::UserTokenRequired { .. } => "no_token",
        _ => return error,
    };
    state.audit.note(&Event {
        kind: Kind::AccessRefused,
        severity: Severity::Info,
        actor: identity.into(),
        target: Some(model.into()),
        detail: Map::from_iter([(REASON.to_owned(), reason.into())]),
    });
    error
}

#[cfg(test)]
mod tests {
    use std::{
        net::Ipv4Addr,
        pin::pin,
        sync::atomic::{AtomicBool, AtomicI64, Ordering::SeqCst},
        time::Duration,
    };

    use bytes::Bytes;
    use futures_util::{FutureExt as _, future::OptionFuture, stream};
    use gk_policy::{BlockSettings, Limit, Target, Windows};
    use http_body_util::BodyExt as _;
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::{TcpListener, TcpSocket, TcpStream},
        runtime::Handle,
        task::yield_now,
        time::{advance, pause, resume, timeout},
    };

    use super::*;
    use crate::{
        server::testing::{state, until},
        store::{
            providers,
            testing::{
                ADMIN, NOW, add_model, add_policy, add_provider, add_user, endpoint, policy, write,
            },
        },
    };

    const COUNT_TOKENS: usize = 6;
    const BODY: &str = r#"{"model":"m"}"#;

    /// Alice may use the model `m` within `settings`. Its only endpoint is disabled, so a request
    /// that is let through gets 503.
    async fn with_policy(
        dir: &tempfile::TempDir,
        settings: BlockSettings,
    ) -> (Arc<AppState>, Identity) {
        with_endpoints(dir, settings, &[]).await
    }

    /// The same with endpoints that are enabled, and asked in this order.
    async fn with_endpoints(
        dir: &tempfile::TempDir,
        settings: BlockSettings,
        endpoints: &[&TcpListener],
    ) -> (Arc<AppState>, Identity) {
        let state = state(dir);
        let user_id = add_user(&state.db, "alice").await;
        let provider_id = add_provider(&state.db, "local").await;
        let urls = if endpoints.is_empty() {
            vec![None]
        } else {
            let addresses = endpoints.iter().map(|e| e.local_addr().expect("bound"));
            addresses.map(|a| Some(format!("http://{a}/v1"))).collect()
        };
        let ids = write(&state.db, move |t| {
            let create = |((priority, name), url): (_, Option<String>)| {
                let mut gpu = endpoint(name);
                gpu.priority = priority;
                gpu.enabled = url.is_some();
                gpu.base_url = url.as_deref().unwrap_or(gpu.base_url);
                providers::create_endpoint(t, NOW, ADMIN, provider_id, &gpu)
            };
            let names = (0..).zip(["a", "b"]);
            names.zip(urls).map(create).collect::<Result<Vec<_>, _>>()
        });
        let ids = ids.await.expect("new endpoints");
        add_model(&state.db, provider_id, "m", &ids).await;
        let targets = [Target::User { user_id }, Target::Provider { provider_id }];
        let mut policy = policy("p", &targets, &[(0, 1)]);
        policy.blocks[0].settings = settings;
        policy.blocks[1].settings.all_models = true;
        add_policy(&state.db, policy).await.expect("valid");
        state.reload().await.expect("reloads");
        let identity = Identity {
            realm: state.realm,
            user_id,
            username: "alice".into(),
            key_id: 1,
            key_fingerprint: "SHA512:x".into(),
            is_admin_key: false,
            conn_id: 1,
            ip: [192, 0, 2, 1].into(),
            ip_str: "192.0.2.1".into(),
        };
        (state, identity)
    }

    async fn code(
        state: &Arc<AppState>,
        identity: &Identity,
        operation: usize,
        body: axum::body::Body,
        clock: impl Fn() -> Timestamp + Send,
    ) -> &'static str {
        let request = Request::new(body);
        let operation = &OPERATIONS[operation];
        let answer = relay(state, identity.clone(), operation, request, clock).await;
        let (_, code) = answer.expect_err("no endpoint").status_and_code();
        code
    }

    #[tokio::test]
    async fn a_slow_upload_does_not_reset_the_rate_limit() {
        let dir = tempfile::tempdir().expect("temp dir");
        let settings = BlockSettings {
            rpm: Some(Limit::Max(std::num::NonZeroU32::MIN)),
            ..BlockSettings::default()
        };
        let (state, identity) = with_policy(&dir, settings).await;
        let seconds = Arc::new(AtomicI64::new(0));
        let clock = {
            let seconds = Arc::clone(&seconds);
            move || NOW + jiff::SignedDuration::from_secs(seconds.load(SeqCst))
        };
        // While this body arrives, over a minute passes and another request is counted.
        let meanwhile = (Arc::clone(&state), identity.clone(), clock.clone());
        let slow = stream::once(async move {
            let (state, identity, clock) = meanwhile;
            seconds.store(90, SeqCst);
            let other = code(&state, &identity, 0, BODY.into(), clock).await;
            assert_eq!(other, "no_endpoint_available");
            Ok::<_, std::io::Error>(BODY)
        });
        let slow = axum::body::Body::from_stream(slow);
        let slow = code(&state, &identity, 0, slow, clock).await;
        assert_eq!(slow, "rate_limit_exceeded");
    }

    #[tokio::test]
    async fn a_window_closes_on_the_minute() {
        let dir = tempfile::tempdir().expect("temp dir");
        let windows = r#"[{"days":["mon"],"from":"22:00","to":"06:00"}]"#;
        let windows: Windows = serde_json::from_str(windows).expect("valid");
        let settings = BlockSettings {
            windows: Some(windows),
            ..BlockSettings::default()
        };
        let (state, identity) = with_policy(&dir, settings).await;
        // A Tuesday.
        let (open, closed) = ("2027-01-05T05:59:59+01:00", "2027-01-05T06:00:00+01:00");
        for (operation, time, expected) in [
            (0, open, "no_endpoint_available"),
            (0, closed, "outside_time_window"),
            (COUNT_TOKENS, open, "no_endpoint_available"),
            (COUNT_TOKENS, closed, "outside_time_window"),
        ] {
            let now: Timestamp = time.parse().expect("a time");
            let code = code(&state, &identity, operation, BODY.into(), || now).await;
            assert_eq!(code, expected, "{time} {operation}");
        }
    }

    /// Its connections have small buffers, so that a large body waits for its reader.
    fn listener() -> TcpListener {
        let socket = TcpSocket::new_v4().expect("a socket");
        socket.set_recv_buffer_size(16 << 10).expect("a size");
        let address = (Ipv4Addr::LOCALHOST, 0).into();
        socket.bind(address).expect("a free port");
        socket.listen(16).expect("listens")
    }

    /// A connection on which a request arrives.
    async fn asked(endpoint: &TcpListener) -> TcpStream {
        let accepted = timeout(Duration::from_secs(10), endpoint.accept()).await;
        let (mut socket, _) = accepted.expect("no new connection").expect("accepts");
        let read = socket.read_buf(&mut Vec::with_capacity(1024)).await;
        assert!(read.expect("readable") > 0);
        socket
    }

    /// Answers the next request with a 429.
    async fn refuse(endpoint: &TcpListener) -> TcpStream {
        let mut socket = asked(endpoint).await;
        let busy = b"HTTP/1.1 429 Too Many Requests\r\ncontent-length: 4\r\n\r\nbusy";
        socket.write_all(busy).await.expect("writes");
        socket
    }

    /// The status after 15 minutes of silence of the last endpoint, before which another one may
    /// have refused the request.
    async fn after_silence(is_refused_before: bool) -> u16 {
        let dir = tempfile::tempdir().expect("temp dir");
        let (busy, silent) = (listener(), listener());
        let endpoints = [&busy, &silent];
        let endpoints = &endpoints[usize::from(!is_refused_before)..];
        let settings = BlockSettings::default();
        let (state, identity) = with_endpoints(&dir, settings, endpoints).await;
        let request = Request::new(BODY.into());
        let answer = relay(&state, identity, &OPERATIONS[0], request, Timestamp::now);
        let mut answer = pin!(answer);
        let until_silence = async {
            let refused = is_refused_before.then(|| refuse(&busy));
            (OptionFuture::from(refused).await, asked(&silent).await)
        };
        let _sockets = tokio::select! {
            _ = &mut answer => panic!("answered without the silent endpoint"),
            sockets = until_silence => sockets,
        };
        assert!(!state.proxy.uploads.is_unused(), "a retry may need it");
        assert_eq!(
            state.shared.upstream.running(),
            1 + usize::from(is_refused_before),
            "kept 429 and in-flight request both count"
        );
        pause();
        advance(Duration::from_mins(15)).await;
        resume();
        let answer = tokio::select! {
            answer = answer => answer,
            _ = silent.accept() => panic!("it was asked again"),
        };
        let live = state.live.load();
        let model = live.catalog.by_name("m").expect("published");
        let silent = model.routes.last().expect("a route").endpoint.id;
        let load = state.balancer.load(silent);
        assert_eq!((load.running, load.healthy), (0, true));
        assert!(state.proxy.uploads.is_unused(), "nothing needs the body");
        assert_eq!(
            state.shared.upstream.running(),
            usize::from(is_refused_before)
        );
        let status = answer.map_or_else(|error| error.status_and_code().0, |a| a.status());
        assert_eq!(state.shared.upstream.running(), 0);
        status.as_u16()
    }

    #[tokio::test]
    async fn an_endpoint_that_does_not_answer_in_time_is_not_asked_again() {
        assert_eq!(Box::pin(after_silence(false)).await, 503);
        assert_eq!(
            Box::pin(after_silence(true)).await,
            429,
            "of the other endpoint"
        );
    }

    /// More than the system takes for a connection that nobody reads.
    fn large_body() -> Bytes {
        format!(r#"{{"model":"m","x":"{}"}}"#, "a".repeat(16 << 20)).into()
    }

    /// Reads on from [`asked`] to the end. Returns whether the whole `body` came.
    async fn read_rest(socket: &mut TcpStream, body: &[u8]) -> bool {
        let mut received = Vec::with_capacity(body.len());
        while !received.ends_with(b"\"}")
            && socket.read_buf(&mut received).await.is_ok_and(|n| n > 0)
        {}
        received.ends_with(&body[1024..])
    }

    /// Sends a large request, which the endpoint answers with `head` or not at all. Then the endpoint
    /// reads on or the client reads the answer, before the client leaves.
    async fn leave(
        state: &Arc<AppState>,
        identity: Identity,
        endpoint: &TcpListener,
        head: &str,
        (is_body_read, is_answer_read): (bool, bool),
    ) -> TcpStream {
        let uploads = &state.proxy.uploads;
        let body = large_body();
        let request = Request::new(body.clone().into());
        let answer = relay(state, identity, &OPERATIONS[0], request, Timestamp::now);
        let mut answer = Box::pin(answer);
        let mut socket = tokio::select! {
            _ = &mut answer => panic!("answered without the endpoint"),
            socket = asked(endpoint) => socket,
        };
        assert!(!uploads.is_unused(), "the answer is awaited");
        if head.is_empty() {
            return socket;
        }
        socket.write_all(head.as_bytes()).await.expect("writes");
        let answer = answer.await.expect("an answer").into_body();
        assert!(!uploads.is_unused(), "it may still be read");
        if is_body_read {
            assert!(read_rest(&mut socket, &body).await);
            assert!(uploads.is_unused(), "it is sent");
        }
        if is_answer_read {
            answer.collect().await.expect("a whole answer");
        }
        socket
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_request_that_is_over_keeps_neither_its_body_nor_its_connection() {
        const EMPTY: &str = "HTTP/1.1 429 Busy\r\ncontent-length: 0\r\n\r\n";
        const BUSY: &str = "HTTP/1.1 429 Busy\r\ncontent-length: 4\r\n\r\nbusy";
        const ANSWER: &str = "HTTP/1.1 200 OK\r\ncontent-length: 2\r\n\r\n{}";
        const STREAM: &str = "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\n";

        let dir = tempfile::tempdir().expect("temp dir");
        let endpoint = listener();
        let (state, identity) = with_endpoints(&dir, BlockSettings::default(), &[&endpoint]).await;
        for (case, head, reads) in [
            ("refused without a body", EMPTY, (false, true)),
            ("refused, answer dropped", BUSY, (false, false)),
            ("answered", ANSWER, (false, true)),
            ("the client leaves the stream", STREAM, (false, false)),
            ("the client leaves before the head", "", (false, false)),
            ("read after the head", STREAM, (true, false)),
        ] {
            let tasks = || Handle::current().metrics().num_alive_tasks();
            let before = tasks();
            let _open = leave(&state, identity.clone(), &endpoint, head, reads).await;
            // hyper has a task for each connection. Reading here would let it end by itself.
            let over = until(|| state.proxy.uploads.is_unused() && tasks() == before);
            let over = timeout(Duration::from_secs(10), over).await;
            assert!(over.is_ok(), "{case}: {} tasks more", tasks() - before);
        }
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_refused_body_is_taken_back_for_the_next_endpoint_but_its_answer_is_not() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (busy, down) = (listener(), listener());
        let settings = BlockSettings::default();
        let (state, identity) = with_endpoints(&dir, settings, &[&busy, &down]).await;
        let body = large_body();
        let request = Request::new(body.clone().into());
        let answer = relay(&state, identity, &OPERATIONS[0], request, Timestamp::now);
        let endpoints = async {
            let mut refused = asked(&busy).await;
            let head = b"HTTP/1.1 429 Busy\r\ntransfer-encoding: chunked\r\n\r\n2\r\nbu\r\n";
            refused.write_all(head).await.expect("writes");
            drop(asked(&down).await);
            // Before that, there is a pause in which the rest would come.
            let mut again = tokio::select! {
                _ = read_rest(&mut refused, &body) => panic!("it was sent on, or cut off"),
                again = asked(&down) => again,
            };
            assert!(read_rest(&mut again, &body).await, "asked again");
            let down = b"HTTP/1.1 503 Down\r\ncontent-length: 0\r\n\r\n";
            again.write_all(down).await.expect("writes");
            let rest = b"2\r\nsy\r\n0\r\n\r\n";
            refused.write_all(rest).await.expect("writes");
            refused
        };
        let answer = async {
            let answer = answer.await.expect("the refusal");
            assert_eq!(answer.status(), 429);
            answer.into_body().collect().await.expect("whole")
        };
        let (answer, _refused) = tokio::join!(answer, endpoints);
        assert_eq!(answer.to_bytes(), "busy");
        assert!(state.proxy.uploads.is_unused());
    }

    #[tokio::test]
    async fn open_stream_counts_on_client_until_body_ends() {
        let dir = tempfile::tempdir().expect("temp dir");
        let endpoint = listener();
        let (state, identity) = with_endpoints(&dir, BlockSettings::default(), &[&endpoint]).await;
        let head = b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ntransfer-encoding: chunked\r\n\r\na\r\ndata: hi\n\n\r\n";

        // 1. Open stream counts through relay until drained and dropped.
        let open = relay(
            &state,
            identity.clone(),
            &OPERATIONS[0],
            Request::new(BODY.into()),
            Timestamp::now,
        );
        let (answer, mut socket) = tokio::join!(open, async {
            let mut socket = asked(&endpoint).await;
            socket.write_all(head).await.expect("writes head");
            socket
        });
        let mut body = answer.expect("an answer").into_body();
        assert_eq!(state.shared.upstream.running(), 1);
        let first = body.frame().await.expect("a frame").expect("ok");
        assert_eq!(
            first.data_ref().map(AsRef::as_ref),
            Some(b"data: hi\n\n".as_slice())
        );
        assert_eq!(state.shared.upstream.running(), 1);
        socket.write_all(b"0\r\n\r\n").await.expect("ends stream");
        drop(socket);
        while let Some(frame) = body.frame().await {
            frame.expect("ok");
        }
        drop(body);
        assert_eq!(state.shared.upstream.running(), 0);

        // 2. Client leaving mid-stream releases the count.
        let open = relay(
            &state,
            identity.clone(),
            &OPERATIONS[0],
            Request::new(BODY.into()),
            Timestamp::now,
        );
        let (answer, _socket) = tokio::join!(open, async {
            let mut socket = asked(&endpoint).await;
            socket.write_all(head).await.expect("writes head");
            socket
        });
        let mut body = answer.expect("an answer").into_body();
        let _ = body.frame().await.expect("a frame").expect("ok");
        assert_eq!(state.shared.upstream.running(), 1);
        drop(body);
        assert_eq!(state.shared.upstream.running(), 0);

        // 3. No answer releases the count.
        let failed = relay(
            &state,
            identity,
            &OPERATIONS[0],
            Request::new(BODY.into()),
            Timestamp::now,
        );
        let (answer, ()) = tokio::join!(failed, async {
            drop(endpoint.accept().await.expect("first try"));
            drop(endpoint.accept().await.expect("retry"));
        });
        assert!(answer.is_err());
        assert_eq!(state.shared.upstream.running(), 0);
    }

    #[tokio::test]
    async fn a_query_that_is_too_long_does_not_count_against_the_endpoint() {
        let dir = tempfile::tempdir().expect("temp dir");
        let endpoint = listener();
        let settings = BlockSettings::default();
        let (state, identity) = with_endpoints(&dir, settings, &[&endpoint]).await;
        // Each becomes `%27`, and an address has at most 65,534 bytes.
        let query = "'".repeat(30_000);
        for _ in 0..3 {
            let mut request = Request::new(BODY.into());
            *request.uri_mut() = format!("/v1/chat/completions?{query}")
                .parse()
                .expect("valid");
            let answer = relay(
                &state,
                identity.clone(),
                &OPERATIONS[0],
                request,
                Timestamp::now,
            );
            let error = answer.await.expect_err("it cannot be sent");
            assert_eq!(error.status_and_code().1, "invalid_request");
        }
        let live = state.live.load();
        let model = live.catalog.by_name("m").expect("published");
        assert!(state.balancer.load(model.routes[0].endpoint.id).healthy);
        assert!(endpoint.accept().now_or_never().is_none(), "it was asked");
    }

    #[tokio::test]
    async fn a_request_is_admitted_once_there_is_a_place_for_its_record() {
        let dir = tempfile::tempdir().expect("temp dir");
        let (state, identity) = with_policy(&dir, BlockSettings::default()).await;
        let records = &state.proxy.records;
        let last = records.reserve().await.expect("room");
        let mut others = Vec::with_capacity(records::MAX_RECORDS);
        for _ in 1..records::MAX_RECORDS {
            others.push(records.reserve().await.expect("room"));
        }
        // Otherwise the runtime could make the request wait for its own reasons.
        yield_now().await;
        let is_admitted = AtomicBool::new(false);
        let clock = || {
            is_admitted.store(true, SeqCst);
            NOW
        };
        let request = code(&state, &identity, 0, BODY.into(), clock);
        let mut request = pin!(request);
        assert!(request.as_mut().now_or_never().is_none());
        assert!(!is_admitted.load(SeqCst));
        drop(last);
        assert_eq!(request.await, "no_endpoint_available");
        assert!(is_admitted.load(SeqCst));
        drop(others);
    }

    #[tokio::test]
    async fn refuse_websocket_short_circuits_with_unsupported_endpoint() {
        use std::{
            future::ready,
            sync::atomic::{AtomicUsize, Ordering::SeqCst},
        };

        use axum::body::Body;
        use http::StatusCode;
        use tower::ServiceExt as _;

        let hits = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&hits);
        let count = move || {
            counter.fetch_add(1, SeqCst);
            ready(())
        };
        let app = Router::new()
            .route("/v1/chat/completions", post(count))
            .layer(filter::filter(refuse_websocket));

        for upgrade in ["websocket", "WebSocket"] {
            let req = Request::post("/v1/chat/completions")
                .header(UPGRADE, upgrade)
                .body(Body::empty())
                .expect("valid");
            let res = app.clone().oneshot(req).await.expect("ok");
            assert_eq!(res.status(), StatusCode::UPGRADE_REQUIRED, "{upgrade}");
            let body = res.into_body().collect().await.expect("short").to_bytes();
            assert!(
                body.windows(20).any(|w| w == b"unsupported_endpoint"),
                "{upgrade}"
            );
            assert_eq!(hits.load(SeqCst), 0, "{upgrade}");
        }
        for upgrade in [None, Some("h2c")] {
            let base = Request::post("/v1/chat/completions");
            let req = upgrade
                .into_iter()
                .fold(base, |b, v| b.header(UPGRADE, v))
                .body(Body::empty())
                .expect("valid");
            let res = app.clone().oneshot(req).await.expect("ok");
            assert_eq!(res.status(), StatusCode::OK, "{upgrade:?}");
        }
        assert_eq!(hits.load(SeqCst), 2);

        let dir = tempfile::tempdir().expect("temp dir");
        let req = Request::post("/v1/chat/completions")
            .header(UPGRADE, "WebSocket")
            .body(Body::empty())
            .expect("valid");
        let res = routes()
            .with_state(state(&dir))
            .oneshot(req)
            .await
            .expect("ok");
        assert_eq!(res.status(), StatusCode::UPGRADE_REQUIRED);
    }
}
