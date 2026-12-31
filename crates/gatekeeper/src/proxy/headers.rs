//! Which headers pass between client and upstream, and the only place that puts a credential on a
//! request.

use http::{HeaderMap, HeaderName, HeaderValue, header::CONNECTION};

use crate::catalog::{Credential, Endpoint, Kind, UserToken};

const ANTHROPIC_VERSION: HeaderName = HeaderName::from_static("anthropic-version");

/// The headers of the request to `endpoint`: what the client sent, without its credentials and
/// anything that is about its own connection or identity.
///
/// Nor may it say how to read the body: the endpoint could find another `model` than was checked.
///
/// Where users need a token of their own, a request without `token` has no credential at all.
pub fn to_upstream(
    client: &HeaderMap,
    endpoint: &Endpoint,
    token: Option<&UserToken>,
) -> HeaderMap {
    let mut headers = forwarded(client, |name| {
        matches!(
            name,
            "authorization"
                | "ocp-apim-subscription-key"
                | "x-litellm-claude-connection-token"
                | "cookie"
                | "host"
                | "content-length"
                | "content-type"
                | "content-encoding"
                | "accept-encoding"
                | "origin"
                | "referer"
                | "openai-organization"
                | "openai-project"
                | "forwarded"
        ) || name.starts_with("x-forwarded-")
            // LiteLLM reads `x-litellm-api-key`, and on pass-through routes `litellm_user_api_key`,
            // before `authorization`: a client's own key would win over the credential put on the
            // request.
            || name.ends_with("api-key")
            || name.ends_with("api_key")
    });
    if endpoint.kind == Kind::Anthropic {
        headers
            .entry(ANTHROPIC_VERSION)
            .or_insert(HeaderValue::from_static("2023-06-01"));
    }
    let credential = match (&endpoint.credential, token) {
        (Credential::Shared(name, value), _) => Some((name.clone(), value.clone())),
        (Credential::PerUser(style), Some(token)) => token.header(*style),
        (Credential::PerUser(_), None) | (Credential::None, _) => None,
    };
    if let Some((name, value)) = credential {
        headers.insert(name, value);
    }
    headers
}

/// The headers of the answer to the client, without what names the upstream or the account there.
/// Cross-origin access is never granted, whatever the upstream says.
///
/// Of a global model's upstream (`is_global`) only a short list passes. Its other headers can show the
/// account that tenants share, what the others use of it, or where it is, under names that differ
/// from vendor to vendor.
pub fn to_client(upstream: &HeaderMap, is_global: bool) -> HeaderMap {
    forwarded(upstream, |name| {
        if is_global {
            return !matches!(
                name,
                "content-type"
                    | "content-length"
                    | "content-encoding"
                    | "cache-control"
                    | "retry-after"
                    | "x-should-retry"
                    | "request-id"
                    | "x-request-id"
            );
        }
        matches!(
            name,
            "set-cookie"
                | "location"
                | "openai-organization"
                | "openai-project"
                | "anthropic-organization-id"
        ) || name.starts_with("access-control-")
    })
}

/// A copy without the headers that only concern one connection and those that are `dropped`.
fn forwarded(headers: &HeaderMap, dropped: impl Fn(&str) -> bool) -> HeaderMap {
    let mut kept = HeaderMap::with_capacity(headers.len());
    for (name, value) in headers {
        let hop_by_hop = matches!(
            name.as_str(),
            "connection" | "keep-alive" | "te" | "trailer" | "transfer-encoding" | "upgrade"
        ) || name.as_str().starts_with("proxy-");
        if !hop_by_hop && !dropped(name.as_str()) {
            kept.append(name.clone(), value.clone());
        }
    }
    // `Connection: x-a, x-b` makes those headers hop-by-hop too. One pass over the list, which the
    // client can make long.
    for named in headers.get_all(CONNECTION) {
        for token in named.as_bytes().split(|&byte| byte == b',') {
            if let Ok(name) = std::str::from_utf8(token.trim_ascii()) {
                kept.remove(name);
            }
        }
    }
    kept
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::{ApiSet, AuthStyle, EndpointUrls, credential};

    fn endpoint(kind: Kind, credential: Credential) -> Endpoint {
        Endpoint {
            id: 1,
            name: "e".into(),
            kind,
            urls: EndpointUrls::new("http://upstream/v1".parse().expect("a URL")),
            credential,
            apis: ApiSet::default(),
            priority: 0,
            weight: 1,
            max_running: None,
            enabled: true,
        }
    }

    fn map(headers: &[(&'static str, &'static str)]) -> HeaderMap {
        headers
            .iter()
            .map(|&(name, value)| {
                (
                    HeaderName::from_static(name),
                    HeaderValue::from_static(value),
                )
            })
            .collect()
    }

    fn sent(client: &[(&'static str, &'static str)], kind: Kind) -> HeaderMap {
        to_upstream(&map(client), &endpoint(kind, Credential::None), None)
    }

    #[test]
    fn client_credentials_and_connection_details_stay_here() {
        for name in [
            "authorization",
            "x-api-key",
            "api-key",
            "x-litellm-api-key",
            "litellm_user_api_key",
            "x-goog-api-key",
            "ocp-apim-subscription-key",
            "x-litellm-claude-connection-token",
            "cookie",
            "host",
            "content-length",
            "content-type",
            "content-encoding",
            "accept-encoding",
            "origin",
            "referer",
            "openai-organization",
            "openai-project",
            "forwarded",
            "x-forwarded-for",
            "x-forwarded-host",
            "proxy-authorization",
            "proxy-connection",
            "connection",
            "keep-alive",
            "te",
            "trailer",
            "transfer-encoding",
            "upgrade",
        ] {
            let sent = sent(&[(name, "x")], Kind::Vllm);
            assert!(sent.is_empty(), "{name}: {sent:?}");
        }
    }

    #[test]
    fn other_request_headers_pass() {
        let client = [
            ("user-agent", "codex"),
            ("anthropic-beta", "a"),
            ("anthropic-beta", "b"),
            ("x-forwarded", "x"),
            ("accept", "text/event-stream"),
            ("x-litellm-tags", "a"),
            ("x-api-key-hint", "x"),
        ];
        assert_eq!(sent(&client, Kind::Vllm), map(&client));
    }

    #[test]
    fn headers_named_by_connection_are_dropped() {
        let headers = map(&[
            ("connection", "close, X-Hop"),
            ("connection", "x-other"),
            ("x-hop", "1"),
            ("x-other", "2"),
            ("x-kept", "3"),
        ]);
        let kept = map(&[("x-kept", "3")]);
        let vllm = endpoint(Kind::Vllm, Credential::None);
        assert_eq!(to_upstream(&headers, &vllm, None), kept);
        assert_eq!(to_client(&headers, false), kept);
    }

    #[test]
    fn only_the_credential_that_belongs_to_the_request_is_sent() {
        use AuthStyle::{Bearer, XApiKey};
        let shared = |style| {
            let header = credential(style, "secret").expect("a valid key");
            let (name, value) = header.expect("a header");
            Credential::Shared(name, value)
        };
        let client = map(&[("authorization", "Bearer mine"), ("x-api-key", "mine")]);
        let token = UserToken::new(1, "own").expect("a valid token");
        let bearer = |value| map(&[("authorization", value)]);
        let x_api_key = |value| map(&[("x-api-key", value)]);
        let nothing = HeaderMap::new;
        // Without and with a token of the user.
        for (case, credential, without, with) in [
            ("none", Credential::None, nothing(), nothing()),
            (
                "shared bearer",
                shared(Bearer),
                bearer("Bearer secret"),
                bearer("Bearer secret"),
            ),
            (
                "shared x-api-key",
                shared(XApiKey),
                x_api_key("secret"),
                x_api_key("secret"),
            ),
            (
                "per user bearer",
                Credential::PerUser(Bearer),
                nothing(),
                bearer("Bearer own"),
            ),
            (
                "per user x-api-key",
                Credential::PerUser(XApiKey),
                nothing(),
                x_api_key("own"),
            ),
            (
                "per user without authentication",
                Credential::PerUser(AuthStyle::None),
                nothing(),
                nothing(),
            ),
        ] {
            let endpoint = endpoint(Kind::Custom, credential);
            for (token, expected) in [(None, without), (Some(&token), with)] {
                let sent = to_upstream(&client, &endpoint, token);
                assert_eq!(sent, expected, "{case}, token: {}", token.is_some());
                assert!(sent.values().all(HeaderValue::is_sensitive), "{case}");
            }
        }
        assert!(matches!(credential(AuthStyle::None, "secret"), Ok(None)));
        assert!(credential(Bearer, "a\nb").is_err());
    }

    #[test]
    fn anthropic_requests_have_a_version() {
        let version = |client: &[_], kind| {
            let sent = sent(client, kind);
            sent.get(ANTHROPIC_VERSION)
                .map(|version| version.to_str().expect("text").to_owned())
        };
        let own = [("anthropic-version", "2030-01-01")];
        assert_eq!(version(&[], Kind::Anthropic).as_deref(), Some("2023-06-01"));
        assert_eq!(
            version(&own, Kind::Anthropic).as_deref(),
            Some("2030-01-01")
        );
        assert_eq!(version(&[], Kind::OpenAi), None);
    }

    #[test]
    fn response_headers() {
        let kept = [
            ("cache-control", "no-cache"),
            ("x-request-id", "r"),
            ("content-type", "text/event-stream"),
            ("content-length", "5"),
            ("content-encoding", "gzip"),
            ("retry-after", "7"),
            ("x-should-retry", "false"),
            ("request-id", "r"),
        ];
        let dropped = [
            ("set-cookie", "a=b"),
            ("location", "http://10.0.0.7/v1"),
            ("openai-organization", "o"),
            ("openai-project", "p"),
            ("anthropic-organization-id", "o"),
            ("access-control-allow-origin", "*"),
            ("access-control-expose-headers", "x"),
            ("connection", "keep-alive"),
            ("keep-alive", "timeout=5"),
            ("transfer-encoding", "chunked"),
            ("trailer", "x"),
            ("upgrade", "h2c"),
            ("proxy-authenticate", "Basic"),
        ];
        let of_the_account = [
            ("anthropic-ratelimit-tokens-remaining", "5"),
            ("ratelimit", "5"),
            ("x-rate-limit-reset", "5"),
            ("x-ratelimit-remaining-requests", "5"),
            ("anthropic-priority-input-tokens-remaining", "9000"),
            ("anthropic-priority-output-tokens-limit", "10000"),
            ("anthropic-fast-input-tokens-remaining", "9000"),
            ("anthropic-workspace-id", "wrkspc_1"),
            ("x-litellm-model-api-base", "https://10.0.0.7/"),
            ("x-litellm-key-spend", "12.847"),
            ("x-litellm-model-id", "deployment-7"),
            ("llm_provider-openai-organization", "o"),
            ("llm_provider-anthropic-organization-id", "o"),
            ("via", "1.1 rack-7"),
        ];
        let own = [&kept[..], &of_the_account].concat();
        let upstream = map(&[&own[..], &dropped].concat());
        assert_eq!(to_client(&upstream, false), map(&own));
        assert_eq!(to_client(&upstream, true), map(&kept));
    }
}
