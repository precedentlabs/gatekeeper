//! Sends a request to the endpoints that the balancer picks, until one of them answers.

use std::{io, sync::Arc, time::Duration};

use gk_policy::Qos;
use http::{HeaderMap, StatusCode, header::CONTENT_TYPE};
use reqwest::Response;
use tokio::time::{Instant, sleep, timeout};

use super::{
    Operation,
    balance::{Balancer, NoSlot, Want},
    body::Body,
    headers,
    meter::Meter,
    session_key::SessionKey,
    uploads::{Sending, Try, Upload},
};
use crate::{
    catalog::{Model, Route, UserToken},
    error::ApiError,
    state::AppState,
};

/// Between sending a request and receiving response headers, and between non-empty body chunks.
pub(super) const READ_TIMEOUT: Duration = Duration::from_mins(15);
/// For all endpoints of a request together.
const MAX_WAIT: Duration = Duration::from_secs(30);
const MAX_ENDPOINTS: usize = 3;
const RETRY_PAUSE: Duration = Duration::from_millis(250);

/// A checked request.
pub(super) struct Outgoing<'a> {
    pub(super) model: &'a Model,
    /// The user's own, if the provider of the model requires one.
    pub(super) token: Option<&'a UserToken>,
    pub(super) operation: &'static Operation,
    pub(super) user: i64,
    pub(super) query: Option<&'a str>,
    /// As the client sent them.
    pub(super) headers: &'a HeaderMap,
    pub(super) body: &'a Body<'a>,
    pub(super) upload: &'a Upload,
    pub(super) session: Option<SessionKey>,
    pub(super) forced: Option<i64>,
    pub(super) arrived: Instant,
}

/// Returns the first answer that is not about a server being down. After its head there is no
/// second try.
pub(super) async fn send(
    state: &AppState,
    request: &Outgoing<'_>,
    meter: &mut Meter,
) -> Result<Response, ApiError> {
    let deadline = request.arrived + MAX_WAIT;
    let balancer = state.balancer_of(request.model);
    let global = request.model.global.as_ref();
    // The tenant's own balancer has nobody to tell it from.
    let (tenant, class) = global.map_or((0, Qos::Normal), |global| {
        (global.assignment.tenant_id, global.assignment.terms.class)
    });
    let mut tried = Vec::new();
    // The last 429 or 529, for when nobody else can serve the request.
    let mut overloaded: Option<(usize, Response)> = None;
    let mut error = ApiError::NoEndpoint;
    while tried.len() < MAX_ENDPOINTS {
        let want = Want {
            tenant,
            class,
            user: request.user,
            model: request.model,
            api: request.operation.api,
            session: request.session,
            forced: request.forced,
            tried: &tried,
            arrived: request.arrived,
        };
        let pick = match meter.qos() {
            Some(qos) if overloaded.is_none() => {
                let slot = balancer.acquire(&want, qos, deadline);
                meter.wait_for(slot).await
            }
            qos => balancer.try_pick(&want, qos.is_some()),
        };
        let pick = match pick {
            Ok(pick) => pick,
            Err(NoSlot::NoEndpoint) => break,
            Err(NoSlot::Busy) => {
                error = ApiError::EndpointBusy;
                break;
            }
        };
        let (index, was_pinned) = (pick.route, pick.was_pinned);
        let Some(route) = request.model.routes.get(index) else {
            break; // it is an index into these routes
        };
        // Kept in case nobody else can serve the request, but not with one more form of the body.
        if let Some((_, answer)) = &overloaded
            && let Some(its_try) = answer.extensions().get::<Arc<Try>>()
        {
            drop(its_try.take_back());
        }
        meter.start(index, pick.lease);
        match reach(state, balancer, request, route, meter).await {
            // Moving a session would lose its prompt cache.
            Ok(Some(answer)) if is_overloaded(answer.status()) && !was_pinned => {
                overloaded = Some((index, answer));
            }
            Ok(Some(answer)) => return Ok(answer),
            Ok(None) => {}
            Err(end) => {
                error = end;
                break;
            }
        }
        // The slot has to be free before the next endpoint is picked.
        meter.release();
        tried.push(route.endpoint.id);
    }
    let (index, answer) = overloaded.ok_or(error)?;
    meter.answered_by(index);
    Ok(answer)
}

/// Asks an endpoint, and once more if it is down. `None`: it still is. An error ends the request.
async fn reach(
    state: &AppState,
    balancer: &Balancer,
    request: &Outgoing<'_>,
    route: &Route,
    meter: &mut Meter,
) -> Result<Option<Response>, ApiError> {
    let endpoint = &*route.endpoint;
    let global = request.model.global.as_ref();
    let is_global = global.is_some();
    // The tenant that asks, if it shares the endpoint with others.
    let sharer = global.map(|global| global.assignment.tenant_id);
    let client = match state.client(endpoint, is_global) {
        Ok(client) => client,
        Err(error) => {
            tracing::warn!(endpoint = endpoint.id, cause = %error, "a request failed");
            balancer.report(endpoint.id, false, Instant::now());
            return Ok(None);
        }
    };
    let body = request.upload.render(request.body, &route.upstream_name)?;
    let route_url = endpoint.url(request.operation.route);
    for is_retry in [false, true] {
        if is_retry {
            sleep(RETRY_PAUSE).await;
        }
        let mut url = route_url.clone();
        if let Some(query) = request.query {
            url.set_query(Some(query));
        }
        // Dropped with this try, or with the body of its answer.
        let (body, mut this_try) = Sending::new(body.clone(), meter.sending());
        let outgoing = client
            .post(url)
            .headers(headers::to_upstream(
                request.headers,
                endpoint,
                request.token,
            ))
            .header(CONTENT_TYPE, "application/json")
            // reqwest cannot send such a body twice, so this loop is the only retry.
            .body(reqwest::Body::wrap(body));
        let (status, is_over, is_unreachable, cause) =
            match timeout(READ_TIMEOUT, this_try.send(outgoing)).await {
                Ok(Ok(answer)) => {
                    let status = answer.status();
                    let up = !is_down(status);
                    balancer.report_answer(endpoint.id, sharer, up, Instant::now());
                    if up {
                        meter.set_sent(true); // it may answer before it reads the body
                        let mut answer = client.answered(answer);
                        answer.extensions_mut().insert(Arc::new(this_try));
                        return Ok(Some(answer));
                    }
                    (Some(status.as_u16()), false, false, None)
                }
                Ok(Err(error)) => {
                    if error.is_builder() {
                        meter.set_sent(false);
                        // Escaped, it does not fit into an address any more.
                        return Err(ApiError::InvalidRequest("The query is too long."));
                    }
                    (
                        None,
                        is_too_slow(&error),
                        error.is_connect(),
                        Some(cause(error)),
                    )
                }
                Err(_elapsed) => (None, true, false, Some("request timed out".to_owned())),
            };
        meter.set_sent(false);
        tracing::warn!(
            endpoint = endpoint.id,
            global = is_global,
            status,
            cause,
            "a request failed"
        );
        if is_over {
            return Err(ApiError::NoEndpoint);
        }
        if is_unreachable {
            balancer.report(endpoint.id, false, Instant::now());
        }
    }
    Ok(None)
}

const fn is_down(status: StatusCode) -> bool {
    matches!(status.as_u16(), 502..=504)
}

const fn is_overloaded(status: StatusCode) -> bool {
    matches!(status.as_u16(), 429 | 529)
}

/// The endpoint has the request and gave no answer in time. The system calls a connection that died a
/// timeout too, but reports it as an I/O error.
fn is_too_slow(error: &reqwest::Error) -> bool {
    let mut causes = anyhow::Chain::new(error);
    error.is_timeout()
        && !error.is_connect()
        && !causes.any(<dyn std::error::Error>::is::<io::Error>)
}

/// Why a request to an endpoint failed, for the log. Without the URL, whose query is the client's.
pub fn cause(error: reqwest::Error) -> String {
    let error = error.without_url();
    // Once connected, the chain can quote the endpoint: HTTP/2 lets it send a text with an error.
    if error.is_connect() || error.is_timeout() {
        format!("{:#}", anyhow::Error::from(error))
    } else {
        error.to_string()
    }
}

#[cfg(test)]
mod tests {
    use std::{
        net::Ipv4Addr,
        pin::{Pin, pin},
        sync::Arc,
    };

    use bytes::Bytes;
    use futures_util::{FutureExt as _, stream};
    use tokio::{net::TcpListener, sync::Notify};

    use super::*;
    use crate::catalog::{Api, testing};

    fn client() -> reqwest::Client {
        let client = reqwest::Client::builder().no_proxy().build();
        client.expect("a client")
    }

    #[tokio::test]
    async fn the_log_does_not_quote_the_query_of_the_client() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let listener = listener.expect("a free port");
        let address = listener.local_addr().expect("bound");
        let request = client().get(format!("http://{address}/?q=SECRET"));
        let hang_up = async { drop(listener.accept().await.expect("accepts")) };
        let (answer, ()) = tokio::join!(request.send(), hang_up);
        let error = answer.expect_err("no answer");
        assert!(error.to_string().contains("SECRET"), "{error}");
        let cause = cause(error);
        assert!(!cause.is_empty() && !cause.contains("SECRET"), "{cause}");
    }

    #[tokio::test]
    async fn a_connection_that_died_is_not_taken_for_a_slow_endpoint() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let listener = listener.expect("a free port");
        let address = listener.local_addr().expect("bound");
        // What the system reports when a host stops answering, here from the body.
        let died = io::Error::from(io::ErrorKind::TimedOut);
        let body = reqwest::Body::wrap_stream(stream::iter([Err::<Bytes, _>(died)]));
        let request = client().post(format!("http://{address}/")).body(body);
        let error = request.send().await.expect_err("no answer");
        assert!(error.is_timeout() && !error.is_connect(), "{error:?}");
        assert!(!is_too_slow(&error), "{error:?}");
    }

    async fn accept_silently(listener: TcpListener, seen: Arc<Notify>, stop: Arc<Notify>) -> usize {
        use tokio::io::AsyncReadExt as _;

        let mut streams = Vec::new();
        let mut buf = [0u8; 256];
        loop {
            let (mut stream, _) = tokio::select! {
                () = stop.notified() => break,
                accepted = listener.accept() => accepted.expect("accepts"),
            };
            let read = stream.read(&mut buf).await.expect("reads request");
            assert!(read > 0);
            streams.push(stream);
            seen.notify_one();
        }
        streams.len()
    }

    type Answer = Result<Option<Response>, ApiError>;
    type Reaching<'a> = Pin<&'a mut (dyn Future<Output = Answer> + Send)>;

    /// Asks the endpoint at `url`, for as long as `wait` does. Returns whether it counts as sent.
    async fn reach_during(url: &str, wait: impl AsyncFnOnce(Reaching<'_>)) -> bool {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = crate::server::testing::state(&dir);
        let route = Route {
            endpoint: Arc::new(testing::endpoint(url)),
            upstream_name: "m".into(),
        };
        let model = Arc::new(testing::model(Arc::from([route])));
        let operation = &super::super::OPERATIONS[0];
        let mut meter =
            super::super::meter::test_meter(Arc::clone(&state), Arc::clone(&model), operation)
                .await;
        let upload = state.proxy.uploads.read(1, r#"{"model":"m"}"#.into()).await;
        let upload = upload.expect("a body");
        let body = Body::parse(&upload.bytes, Api::Chat).expect("valid body");
        let headers = HeaderMap::new();
        let request = Outgoing {
            model: &model,
            token: None,
            operation,
            user: 1,
            query: None,
            headers: &headers,
            body: &body,
            upload: &upload,
            session: None,
            forced: None,
            arrived: Instant::now(),
        };
        let route = &model.routes[0];
        wait(pin!(reach(
            &state,
            &state.balancer,
            &request,
            route,
            &mut meter
        )))
        .await;
        meter.is_sent()
    }

    #[tokio::test(start_paused = true)]
    async fn response_head_timeout_returns_no_endpoint_without_retry() {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))
            .await
            .expect("a free port");
        let address = listener.local_addr().expect("bound");
        let seen = Arc::new(Notify::new());
        let stop = Arc::new(Notify::new());
        let server = tokio::spawn(accept_silently(
            listener,
            Arc::clone(&seen),
            Arc::clone(&stop),
        ));

        let is_sent = reach_during(&format!("http://{address}/v1"), async |mut reach| {
            tokio::select! {
                result = &mut reach => panic!("reach ended before READ_TIMEOUT: {result:?}"),
                () = seen.notified() => {}
            }

            // Just before READ_TIMEOUT the request is still in flight.
            tokio::time::advance(READ_TIMEOUT.saturating_sub(Duration::from_secs(1))).await;
            assert!(reach.as_mut().now_or_never().is_none());

            // At READ_TIMEOUT it fails with NoEndpoint after a single attempt.
            tokio::time::advance(Duration::from_secs(1)).await;
            let error = reach.await.expect_err("expected timeout");
            assert!(matches!(error, ApiError::NoEndpoint), "{error:?}");
        })
        .await;
        assert!(!is_sent);

        stop.notify_one();
        assert_eq!(server.await.expect("server task"), 1);
    }

    /// Gives a request up as soon as a server, which never answers, has got a part of it.
    async fn is_sent_to_silence(scheme: &str) -> bool {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let listener = listener.expect("a free port");
        let address = listener.local_addr().expect("bound");
        let seen = Arc::new(Notify::new());
        let server = accept_silently(listener, Arc::clone(&seen), Arc::default());
        let server = tokio::spawn(server);
        let is_sent = reach_during(&format!("{scheme}://{address}/v1"), async |reach| {
            tokio::select! {
                result = reach => panic!("{scheme}: {result:?}"),
                () = seen.notified() => {}
            }
        })
        .await;
        server.abort();
        is_sent
    }

    #[tokio::test]
    async fn a_request_counts_as_sent_only_on_a_connection() {
        assert!(!is_sent_to_silence("https").await, "TLS is not set up yet");
        assert!(is_sent_to_silence("http").await);
    }
}
