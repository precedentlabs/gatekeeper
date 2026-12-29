//! Asks endpoints which models they serve. Admins publish them; nothing here does.

pub mod user_lists;

use std::{
    sync::Arc,
    time::{Duration, Instant},
};

use bytes::BytesMut;
use futures_util::{StreamExt as _, stream};
use http::{HeaderMap, StatusCode};
use jiff::Timestamp;
use rusqlite::Transaction;
use serde::Deserialize;
use tokio::{
    task::spawn_blocking,
    time::{MissedTickBehavior, interval, timeout},
};
use tokio_util::sync::CancellationToken;
use tracing::Instrument as _;

use crate::{
    catalog::{Endpoint, Kind, UserToken},
    error::ApiError,
    proxy::{headers, upstream},
    state::AppState,
    store::providers,
    tenants::Tenants,
};

const INTERVAL: Duration = Duration::from_mins(5);
/// How long the endpoints of one realm may take in a round. Less than [`INTERVAL`], so that a realm
/// whose endpoints do not answer does not delay the next round of the others. It is enough for 64 such
/// endpoints.
const REALM_WITHIN: Duration = Duration::from_mins(4);
const TIMEOUT: Duration = Duration::from_secs(30);
/// The list of `OpenRouter`, with hundreds of models and long descriptions, has about 1 MiB.
const MAX_BODY: usize = 8 << 20;
const PARALLEL: usize = 8;
/// How many realms ask their endpoints at once.
const REALMS_AT_ONCE: usize = 16;

/// The answer to `GET /models`. Other fields are not read.
#[derive(Deserialize)]
struct List {
    data: Vec<Listed>,
    /// Anthropic: there are more pages.
    has_more: Option<bool>,
}

#[derive(Deserialize)]
struct Listed {
    id: String,
}

/// The models an endpoint listed.
pub struct Found {
    names: Vec<String>,
    /// There are no more than these.
    is_complete: bool,
}

impl Found {
    pub fn store(
        &self,
        transaction: &Transaction<'_>,
        now: Timestamp,
        endpoint_id: i64,
    ) -> Result<(), ApiError> {
        if !self.is_complete {
            tracing::warn!(endpoint = endpoint_id, "it has more models than it listed");
        }
        providers::save_discovered(transaction, now, endpoint_id, &self.names)
    }
}

/// Why no models were found. `NoAnswer` can quote the endpoint, and so its API key or a user's
/// token: only `log` reads it.
enum Failure {
    NoAnswer(reqwest::Error),
    Refused(StatusCode),
    NotAList,
}

/// How an endpoint reacts to a request.
pub struct Test {
    /// `None` if it did not answer.
    pub status: Option<StatusCode>,
    pub duration: Duration,
}

/// Discovers the models of every enabled endpoint of all realms, now and every five minutes, until
/// `stop`.
pub async fn run(tenants: Arc<Tenants>, stop: CancellationToken) {
    let mut ticks = interval(INTERVAL);
    ticks.set_missed_tick_behavior(MissedTickBehavior::Delay);
    let rounds = async {
        loop {
            ticks.tick().await;
            stream::iter(tenants.realms())
                .for_each_concurrent(REALMS_AT_ONCE, async |state| {
                    discover_realm(&state).instrument(state.span()).await;
                })
                .await;
        }
    };
    stop.run_until_cancelled(rounds).await;
}

/// Asks one endpoint now, also a disabled one.
pub async fn discover(state: &AppState, endpoint_id: i64) -> Result<Found, ApiError> {
    let endpoint = load(state, endpoint_id).await?;
    list(state, &endpoint, None, TIMEOUT)
        .await
        .map_err(|failure| ApiError::InvalidRequest(log(&endpoint, None, failure)))
}

/// Sends the request that [`discover`] sends, without reading the answer.
pub async fn test(state: &AppState, endpoint_id: i64) -> Result<Test, ApiError> {
    let endpoint = load(state, endpoint_id).await?;
    let start = Instant::now();
    let status = match request(state, &endpoint, None, TIMEOUT).send().await {
        Ok(answer) => Some(answer.status()),
        Err(error) => {
            log(&endpoint, None, Failure::NoAnswer(error));
            None
        }
    };
    Ok(Test {
        status,
        duration: start.elapsed(),
    })
}

async fn discover_realm(state: &AppState) {
    match timeout(REALM_WITHIN, discover_all(state)).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            let error = format!("{:#}", anyhow::Error::from(error));
            tracing::error!(error, "a discovery round failed");
        }
        Err(_) => tracing::warn!("a discovery round took too long and was ended"),
    }
}

async fn discover_all(state: &AppState) -> Result<(), ApiError> {
    // Puts changes into force whose own reload failed.
    state.reload().await?;
    let cipher = Arc::clone(&state.cipher);
    let endpoints = state
        .db
        .read(move |conn| providers::upstreams(conn, &cipher))
        .await?;
    stream::iter(endpoints.into_iter().filter(|endpoint| endpoint.enabled))
        .for_each_concurrent(PARALLEL, async |endpoint| {
            match list(state, &endpoint, None, TIMEOUT).await {
                Ok(found) => match save(state, endpoint.id, found).await {
                    Ok(()) | Err(ApiError::NotFound) => {} // deleted meanwhile
                    Err(error) => {
                        let error = format!("{:#}", anyhow::Error::from(error));
                        tracing::error!(endpoint = endpoint.id, error, "storing models failed");
                    }
                },
                Err(failure) => {
                    log(&endpoint, None, failure);
                }
            }
        })
        .await;
    Ok(())
}

async fn load(state: &AppState, endpoint_id: i64) -> Result<Endpoint, ApiError> {
    let cipher = Arc::clone(&state.cipher);
    state
        .db
        .read(move |conn| providers::upstream(conn, &cipher, endpoint_id))
        .await
}

async fn save(state: &AppState, endpoint_id: i64, found: Found) -> Result<(), ApiError> {
    state
        .db
        .write(move |transaction| found.store(transaction, Timestamp::now(), endpoint_id))
        .await
}

/// `token` is that of the user on whose behalf it asks, if any; `timeout` is for the whole answer.
fn request(
    state: &AppState,
    endpoint: &Endpoint,
    token: Option<&UserToken>,
    timeout: Duration,
) -> reqwest::RequestBuilder {
    let mut url = endpoint.url("models");
    if endpoint.kind == Kind::Anthropic {
        // It lists 20 models unless told otherwise.
        url.set_query(Some("limit=1000"));
    }
    state
        .shared
        .upstream
        .get(url)
        .headers(headers::to_upstream(&HeaderMap::new(), endpoint, token))
        .timeout(timeout)
}

async fn list(
    state: &AppState,
    endpoint: &Endpoint,
    token: Option<&UserToken>,
    timeout: Duration,
) -> Result<Found, Failure> {
    let mut answer = request(state, endpoint, token, timeout)
        .send()
        .await
        .map_err(Failure::NoAnswer)?;
    if !answer.status().is_success() {
        return Err(Failure::Refused(answer.status()));
    }
    let mut body = BytesMut::new();
    while let Some(chunk) = answer.chunk().await.map_err(Failure::NoAnswer)? {
        if body.len() + chunk.len() > MAX_BODY {
            return Err(Failure::NotAList);
        }
        body.extend_from_slice(&chunk);
    }
    // Off the runtime: 8 MiB of tiny entries take a while.
    let parsed = spawn_blocking(move || serde_json::from_slice::<List>(&body)).await;
    // The error of the parser would quote the body.
    let Ok(Ok(list)) = parsed else {
        return Err(Failure::NotAList);
    };
    Ok(Found {
        names: list.data.into_iter().map(|listed| listed.id).collect(),
        is_complete: list.has_more != Some(true),
    })
}

/// Logs why, with the id of the user's token it was asked with, and returns what to tell the admin.
fn log(endpoint: &Endpoint, token: Option<&UserToken>, failure: Failure) -> &'static str {
    let (text, status, cause) = match failure {
        Failure::NoAnswer(error) => {
            let cause = upstream::cause(error);
            ("The endpoint did not answer.", None, Some(cause))
        }
        Failure::Refused(status) => (
            "The endpoint refused to list its models.",
            Some(status.as_u16()),
            None,
        ),
        Failure::NotAList => ("The endpoint did not send a list of models.", None, None),
    };
    let id = endpoint.id;
    let user_token = token.map(|token| token.id);
    tracing::warn!(endpoint = id, user_token, status, cause, failure = %text, "listing models failed");
    text
}

#[cfg(test)]
mod tests {
    use std::net::Ipv4Addr;

    use axum::{Router, body::Body, extract::State, http::Request, response::Response};
    use http::header::AUTHORIZATION;
    use parking_lot::Mutex;
    use tokio::{net::TcpListener, time::sleep};

    use super::*;
    use crate::{
        catalog::AuthStyle,
        server::testing::{Log, pass, state, tenants},
        store::{
            providers::{ApiKeyUpdate, EndpointUpdate, OnNewHost},
            testing::{ADMIN, NOW, add_model, add_provider, endpoint, require_tokens, write},
        },
    };

    /// Answers every request with the same status and body.
    #[derive(Clone, Default)]
    pub(super) struct Upstream(Arc<Mutex<Script>>);

    #[derive(Default)]
    struct Script {
        status: StatusCode,
        body: String,
        /// `<method> <path and query> <credential>` of each request.
        requests: Vec<String>,
    }

    impl Upstream {
        /// Returns the base URL too.
        pub(super) async fn start() -> (Self, String) {
            let upstream = Self::default();
            let app = Router::new()
                .fallback(Self::answer)
                .with_state(upstream.clone());
            let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
            let listener = listener.expect("a free port");
            let address = listener.local_addr().expect("bound");
            // Ends with the runtime of the test.
            tokio::spawn(async move { axum::serve(listener, app).await });
            (upstream, format!("http://{address}/v1/"))
        }

        pub(super) fn says(&self, status: u16, body: impl Into<String>) {
            let mut script = self.0.lock();
            script.status = StatusCode::from_u16(status).expect("a status");
            script.body = body.into();
        }

        pub(super) fn requests(&self) -> usize {
            self.0.lock().requests.len()
        }

        #[expect(clippy::unused_async, reason = "a handler of axum is async")]
        async fn answer(State(upstream): State<Self>, request: Request<Body>) -> Response {
            let mut script = upstream.0.lock();
            let key = request.headers().get(AUTHORIZATION);
            let key = key.map_or("-", |key| key.to_str().expect("text"));
            let line = format!("{} {} {key}", request.method(), request.uri());
            script.requests.push(line);
            Response::builder()
                .status(script.status)
                .header("location", "/elsewhere")
                .body(script.body.clone().into())
                .expect("a valid answer")
        }
    }

    pub(super) async fn add(
        state: &AppState,
        base_url: &str,
        change: impl FnOnce(&mut EndpointUpdate<'_>) + Send + 'static,
    ) -> i64 {
        let provider = add_provider(&state.db, "local").await;
        let base_url = base_url.to_owned();
        let cipher = Arc::clone(&state.cipher);
        write(&state.db, move |t| {
            let mut new = EndpointUpdate {
                base_url: &base_url,
                api_key: ApiKeyUpdate::Set {
                    api_key: "sk-1",
                    cipher: &cipher,
                },
                auth_style: AuthStyle::Bearer,
                ..endpoint("gpu")
            };
            change(&mut new);
            providers::create_endpoint(t, NOW, ADMIN, provider, &new)
        })
        .await
        .expect("a new endpoint")
    }

    async fn found(state: &AppState, id: i64) -> Vec<String> {
        let endpoint = state.db.read(move |conn| providers::endpoint(conn, id));
        let endpoint = endpoint.await.unwrap_or_else(|error| panic!("{error:?}"));
        let models = endpoint.discovered.into_iter();
        models.map(|model| model.upstream_name).collect()
    }

    #[tokio::test]
    async fn a_failed_discovery_keeps_what_is_known_and_logs_only_the_status() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let (upstream, base_url) = Upstream::start().await;
        // On demand, a disabled endpoint is asked too.
        let gpu = add(&state, &base_url, |new| new.enabled = false).await;
        upstream.says(200, r#"{"data":[{"id":"a","x":1},{"id":"b"}],"y":{}}"#);
        let listed = discover(&state, gpu).await.expect("a list of models");
        save(&state, gpu, listed).await.expect("stored");
        upstream.says(200, r#"{"data":[{"id":"c"}],"has_more":false}"#);
        let listed = discover(&state, gpu).await.expect("a list of models");
        save(&state, gpu, listed).await.expect("stored");
        assert_eq!(found(&state, gpu).await, ["a", "b", "c"]);

        let (log, logging) = Log::capture();
        let filler = " ".repeat(MAX_BODY);
        for (case, status, body) in [
            ("500", 500, "SECRET sk-1".to_owned()),
            ("redirect", 302, String::new()),
            ("not JSON", 200, "SECRET".to_owned()),
            ("no list", 200, r#"{"data":"SECRET"}"#.to_owned()),
            (
                "too large",
                200,
                format!(r#"{{"data":[{{"id":"d"}}]}}{filler}"#),
            ),
        ] {
            upstream.says(status, body);
            let error = discover(&state, gpu).await.err().expect(case).to_string();
            assert!(!error.contains("SECRET"), "{case}: {error}");
        }
        drop(logging);
        let log = log.text();
        assert_eq!(log.lines().count(), 5, "{log}");
        assert!(log.contains("status=500"), "{log}");
        assert!(!log.contains("SECRET") && !log.contains("sk-1"), "{log}");
        assert_eq!(found(&state, gpu).await, ["a", "b", "c"]);
        let requests = &upstream.0.lock().requests;
        assert_eq!(requests.len(), 7, "no redirect is followed");
        assert!(requests.iter().all(|r| r == "GET /v1/models Bearer sk-1"));
    }

    #[tokio::test]
    async fn anthropic_is_asked_for_a_full_page() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let (upstream, base_url) = Upstream::start().await;
        let claude = add(&state, &base_url, |new| new.kind = Kind::Anthropic).await;
        upstream.says(200, r#"{"data":[]}"#);
        discover(&state, claude).await.expect("a list of models");
        assert_eq!(
            upstream.0.lock().requests,
            ["GET /v1/models?limit=1000 Bearer sk-1"]
        );
    }

    #[tokio::test]
    async fn a_test_reports_the_status_or_that_nothing_answered() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let (upstream, base_url) = Upstream::start().await;
        let gpu = add(&state, &base_url, |_| {}).await;
        upstream.says(401, "SECRET");
        let answer = test(&state, gpu).await.expect("a stored endpoint");
        assert_eq!(answer.status, Some(StatusCode::UNAUTHORIZED));
        assert!(matches!(test(&state, 99).await, Err(ApiError::NotFound)));

        // Held but not listening, so nothing else can take the port.
        let silent = tokio::net::TcpSocket::new_v4().expect("a socket");
        silent
            .bind((Ipv4Addr::LOCALHOST, 0).into())
            .expect("a free port");
        let address = silent.local_addr().expect("bound");
        write(&state.db, move |t| {
            let base_url = format!("http://{address}/v1");
            let update = EndpointUpdate {
                base_url: &base_url,
                // The stored one was entered for the other address.
                api_key: ApiKeyUpdate::Remove,
                ..endpoint("gpu")
            };
            providers::update_endpoint(t, NOW, ADMIN, gpu, &update)
        })
        .await
        .expect("a valid change");
        let (log, _logging) = Log::capture();
        let answer = test(&state, gpu).await.expect("a stored endpoint");
        assert_eq!(answer.status, None);
        // The log tells an admin why. The system refuses the connection, or at times drops it.
        let log = log.text();
        assert!(log.contains("client error (Connect)"), "{log}");
    }

    #[tokio::test]
    async fn a_realm_that_takes_too_long_delays_no_round_of_the_others() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = tenants(&dir);
        let state = Arc::clone(&tenants.get("acme").expect("a tenant").state);
        let (upstream, base_url) = Upstream::start().await;
        let gpu = add(&state, &base_url, |_| {}).await;
        upstream.says(200, r#"{"data":[{"id":"new"}]}"#);
        let _held = tenants.service.state.db.hold_reads();
        let (log, _logging) = Log::capture();
        let stop = CancellationToken::new();
        let running = tokio::spawn(run(Arc::clone(&tenants), stop.clone()));
        let deadline = Instant::now() + Duration::from_secs(10);
        while found(&state, gpu).await.is_empty() {
            assert!(Instant::now() < deadline, "nothing discovered");
            sleep(Duration::from_millis(5)).await;
        }
        upstream.says(500, "");
        pass(REALM_WITHIN).await;
        pass(INTERVAL.saturating_sub(REALM_WITHIN)).await;
        // Of each realm one line, which names it.
        let lines = [
            "realm{name=service}: gatekeeper::discovery: a discovery round took too long",
            "realm{name=acme}: gatekeeper::discovery: listing models failed",
        ];
        while !lines.iter().all(|line| log.text().contains(line)) {
            assert!(Instant::now() < deadline, "{}", log.text());
            sleep(Duration::from_millis(5)).await;
        }
        stop.cancel();
        running.await.expect("ends");
        assert_eq!(upstream.requests(), 2);
    }

    #[tokio::test]
    async fn it_runs_until_it_is_stopped_and_publishes_nothing() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = tenants(&dir);
        let state = Arc::clone(&tenants.get("acme").expect("a tenant").state);
        let (upstream, base_url) = Upstream::start().await;
        let of_service = add(&tenants.service.state, &base_url, |_| {}).await;
        let gpu = add(&state, &base_url, |_| {}).await;
        let provider = state.db.read(move |conn| providers::endpoint(conn, gpu));
        let provider = provider.await.map(|endpoint| endpoint.provider_id);
        let provider = provider.unwrap_or_else(|error| panic!("{error:?}"));
        add_model(&state.db, provider, "own", &[gpu]).await;
        // Its key is still what the server itself asks with.
        require_tokens(&state.db, provider, OnNewHost::Delete).await;
        upstream.says(200, r#"{"data":[{"id":"new"}]}"#);
        let stop = CancellationToken::new();
        let running = tokio::spawn(run(Arc::clone(&tenants), stop.clone()));
        let deadline = Instant::now() + Duration::from_secs(10);
        while found(&state, gpu).await.is_empty()
            || found(&tenants.service.state, of_service).await.is_empty()
        {
            assert!(Instant::now() < deadline, "nothing discovered");
            sleep(Duration::from_millis(5)).await;
        }
        stop.cancel();
        running.await.expect("ends");
        // A change whose own reload never came is in force now.
        let live = state.live.load();
        let models: Vec<_> = live.catalog.models().map(|m| &*m.public_name).collect();
        assert_eq!(models, ["own"]);
        test(&state, gpu).await.expect("a stored endpoint");
        let requests = &upstream.0.lock().requests;
        assert!(requests.len() >= 2, "{requests:?}");
        assert!(requests.iter().all(|r| r == "GET /v1/models Bearer sk-1"));
    }
}
