//! The local-request guard. Web pages and local programs can reach the client's end of the tunnel:
//! `Host` stops DNS rebinding, `Origin` and the CSRF header stop other web pages.

use std::sync::Arc;

use axum::{
    extract::{Request, State},
    middleware::Next,
    response::Response,
};
use http::{
    HeaderMap, HeaderValue, Method,
    header::{HOST, ORIGIN},
};
use serde_json::{Map, Value};

use crate::{
    audit::{Event, Kind, REASON, Severity},
    error::{ApiError, Dialect},
    ssh,
    state::AppState,
};

const CSRF_HEADER: &str = "x-gatekeeper-csrf";

struct Blocked<'a> {
    error: &'static ApiError,
    reason: &'static str,
    /// The header that was refused.
    value: Option<&'a HeaderValue>,
}

pub async fn check(State(state): State<Arc<AppState>>, request: Request, next: Next) -> Response {
    let path = request.uri().path();
    let allowed = &state.shared.config.extra_allowed_hosts;
    if let Err(blocked) = inspect(allowed, request.method(), path, request.headers()) {
        let mut detail = Map::from_iter([(REASON.to_owned(), blocked.reason.into())]);
        if let Some(value) = blocked.value {
            let value = String::from_utf8_lossy(value.as_bytes());
            detail.insert("value".to_owned(), Value::from(value));
        }
        state.audit.note(&Event {
            kind: Kind::GuardBlocked,
            severity: Severity::Warning,
            actor: ssh::actor(request.extensions()),
            target: None,
            detail,
        });
        return blocked.error.render(Dialect::of_path(path));
    }
    next.run(request).await
}

/// Only `Host` counts: `X-Forwarded-Host` and the like are set by whoever sends the request.
fn inspect<'a>(
    extra_allowed_hosts: &[String],
    method: &Method,
    path: &str,
    headers: &'a HeaderMap,
) -> Result<(), Blocked<'a>> {
    let mut hosts = headers.get_all(HOST).iter();
    let (Some(host), None) = (hosts.next(), hosts.next()) else {
        return Err(host_not_allowed(None));
    };
    let name = without_port(host.as_bytes());
    let is_allowed = ["localhost", "127.0.0.1", "[::1]"]
        .into_iter()
        .chain(extra_allowed_hosts.iter().map(String::as_str))
        .any(|allowed| name.eq_ignore_ascii_case(allowed.as_bytes()));
    if !is_allowed {
        return Err(host_not_allowed(Some(host)));
    }
    for origin in headers.get_all(ORIGIN) {
        if origin.as_bytes().strip_prefix(b"http://") != Some(host.as_bytes()) {
            return Err(Blocked {
                error: &ApiError::OriginNotAllowed,
                reason: "origin",
                value: Some(origin),
            });
        }
    }
    if method != Method::GET
        && path.starts_with("/gatekeeper/api")
        && headers.get(CSRF_HEADER).is_none_or(|value| value != "1")
    {
        return Err(Blocked {
            error: &ApiError::CsrfRequired,
            reason: "csrf",
            value: None,
        });
    }
    Ok(())
}

const fn host_not_allowed(value: Option<&HeaderValue>) -> Blocked<'_> {
    Blocked {
        error: &ApiError::HostNotAllowed,
        reason: "host",
        value,
    }
}

/// An IPv6 address has to be in brackets, so that its last group is no port.
fn without_port(host: &[u8]) -> &[u8] {
    let digits = host.iter().rev().take_while(|b| b.is_ascii_digit()).count();
    match host.split_at(host.len() - digits) {
        ([name @ .., b':'], [_, ..]) => name,
        _ => host,
    }
}

#[cfg(test)]
mod tests {
    use http::{HeaderName, header::FORWARDED};

    use super::*;

    const HOST_OK: (&str, &str) = ("host", "127.0.0.1:8080");

    /// `ok` or the reason why not.
    fn inspect_with(method: &Method, path: &str, headers: &[(&str, &str)]) -> &'static str {
        let headers: HeaderMap = headers
            .iter()
            .map(|(name, value)| {
                let name: HeaderName = name.parse().expect("a header name");
                (name, value.parse::<HeaderValue>().expect("a header value"))
            })
            .collect();
        let extra = ["gate.lan".to_owned()];
        match inspect(&extra, method, path, &headers) {
            Ok(()) => "ok",
            Err(blocked) => blocked.reason,
        }
    }

    #[test]
    fn hosts() {
        for (host, expected) in [
            ("localhost", "ok"),
            ("LocalHost:8080", "ok"),
            ("127.0.0.1", "ok"),
            ("127.0.0.1:8080", "ok"),
            ("[::1]", "ok"),
            ("[::1]:8080", "ok"),
            ("gate.lan", "ok"),
            ("gate.lan:8080", "ok"),
            ("evil.example", "host"),
            ("evil.example:8080", "host"),
            ("localhost.evil.example", "host"),
            ("evil.gate.lan", "host"),
            ("localhost:8080.evil.example", "host"),
            ("localhost:8080@evil.example", "host"),
            ("evil.example@localhost", "host"),
            ("127.0.0.2", "host"),
            ("::1", "host"),
            ("::1:8080", "host"),
            ("localhost:", "host"),
            ("", "host"),
        ] {
            let result = inspect_with(&Method::GET, "/", &[("host", host)]);
            assert_eq!(result, expected, "{host:?}");
        }
    }

    #[test]
    fn host_must_be_there_once_and_nothing_replaces_it() {
        let forwarded = (FORWARDED.as_str(), "host=localhost");
        for headers in [
            &[][..],
            &[("x-forwarded-host", "localhost"), forwarded],
            &[
                ("host", "evil.example"),
                ("x-forwarded-host", "localhost"),
                forwarded,
            ],
            &[HOST_OK, ("host", "evil.example")],
        ] {
            assert_eq!(inspect_with(&Method::GET, "/", headers), "host");
        }
        let forwarded = [HOST_OK, ("x-forwarded-host", "evil.example")];
        assert_eq!(inspect_with(&Method::GET, "/", &forwarded), "ok");
    }

    #[test]
    fn origins() {
        for (origin, expected) in [
            ("http://127.0.0.1:8080", "ok"),
            ("http://127.0.0.1", "origin"),
            ("http://127.0.0.1:8081", "origin"),
            ("http://localhost:8080", "origin"),
            ("https://127.0.0.1:8080", "origin"),
            ("http://evil.example", "origin"),
            ("null", "origin"),
            ("", "origin"),
        ] {
            let headers = [HOST_OK, ("origin", origin)];
            let result = inspect_with(&Method::GET, "/v1/models", &headers);
            assert_eq!(result, expected, "{origin:?}");
        }
    }

    #[test]
    fn changes_through_the_management_api_need_the_csrf_header() {
        for (method, path, csrf, expected) in [
            (Method::POST, "/gatekeeper/api/admin/users", None, "csrf"),
            (Method::DELETE, "/gatekeeper/api/me", Some("0"), "csrf"),
            (Method::HEAD, "/gatekeeper/api/me", None, "csrf"),
            (Method::POST, "/gatekeeper/api/admin/users", Some("1"), "ok"),
            (Method::GET, "/gatekeeper/api/me", None, "ok"),
            (Method::POST, "/v1/chat/completions", None, "ok"),
        ] {
            let mut headers = vec![HOST_OK];
            headers.extend(csrf.map(|value| (CSRF_HEADER, value)));
            assert_eq!(
                inspect_with(&method, path, &headers),
                expected,
                "{method} {path} {csrf:?}"
            );
        }
    }

    #[test]
    fn host_is_checked_before_origin_and_origin_before_csrf() {
        let path = "/gatekeeper/api/me";
        let evil = [("host", "evil.example"), ("origin", "http://other.example")];
        assert_eq!(inspect_with(&Method::POST, path, &evil), "host");
        let evil = [HOST_OK, ("origin", "http://other.example")];
        assert_eq!(inspect_with(&Method::POST, path, &evil), "origin");
    }
}
