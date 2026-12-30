//! Sends a request to the endpoints that the balancer picks, until one of them answers.

use std::{io, time::Duration};

use gk_policy::Qos;
use http::{HeaderMap, StatusCode, header::CONTENT_TYPE};
use reqwest::Response;
use tokio::time::{Instant, sleep};

use super::{
    Operation,
    balance::{Balancer, NoSlot, Want},
    body::Body,
    headers,
    meter::Meter,
    off_runtime,
    session_key::SessionKey,
};
use crate::{
    catalog::{Model, Route, UserToken},
    error::ApiError,
    state::AppState,
};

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
    pub(super) body_bytes: usize,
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
    let mut overloaded = None;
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
    let body = if request.body.is_unchanged(&route.upstream_name) {
        request.body.render(&route.upstream_name)?
    } else {
        off_runtime(request.body_bytes, || {
            request.body.render(&route.upstream_name)
        })?
    };
    let route_url = endpoint.url(request.operation.route);
    let with_query = request.query.map(|query| {
        let mut url = route_url.clone();
        url.set_query(Some(query));
        url
    });
    let url = with_query.as_ref().unwrap_or(route_url);
    for is_retry in [false, true] {
        if is_retry {
            sleep(RETRY_PAUSE).await;
        }
        let outgoing = client
            .post(url.clone())
            .headers(headers::to_upstream(
                request.headers,
                endpoint,
                request.token,
            ))
            .header(CONTENT_TYPE, "application/json")
            .body(body.clone());
        meter.set_sent(true);
        let (status, error) = match outgoing.send().await {
            Ok(answer) => {
                let status = answer.status();
                let up = !is_down(status);
                balancer.report_answer(endpoint.id, sharer, up, Instant::now());
                if up {
                    return Ok(Some(answer));
                }
                (Some(status.as_u16()), None)
            }
            Err(error) => (None, Some(error)),
        };
        meter.set_sent(false);
        if error.as_ref().is_some_and(reqwest::Error::is_builder) {
            // Escaped, it does not fit into an address any more.
            return Err(ApiError::InvalidRequest("The query is too long."));
        }
        let is_over = error.as_ref().is_some_and(is_too_slow);
        // A connection that breaks later says little about the endpoint: some hang up on a body that
        // is too large.
        let is_unreachable = error.as_ref().is_some_and(reqwest::Error::is_connect);
        let cause = error.map(cause);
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
    use std::net::Ipv4Addr;

    use bytes::Bytes;
    use futures_util::stream;
    use tokio::net::TcpListener;

    use super::*;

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
}
