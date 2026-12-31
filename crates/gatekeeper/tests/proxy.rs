//! Requests to models: the real server, tunnels to it and scripted endpoints.

use std::{convert::Infallible, net::Ipv4Addr, num::NonZeroU64, time::Duration};

use bytes::Bytes;
use early::{EVENT, End, USAGE, ended};
use futures_util::{future::join_all, stream};
use gatekeeper::{
    audit::Kind,
    catalog::{Api, AuthStyle},
    files::database_path,
    prices::Prices,
    store::providers::EndpointUpdate,
};
use gk_policy::{BlockSettings, Counting, Limit, Monthly, Qos, Target, Windows};
use harness::{
    Client, detail,
    gateway::{
        Busy, Gateway, MESSAGE, OK, PRICES, STREAM, chat, list, listed, max, ok, one_slot,
        require_tokens, row, running, set_token, settings, spawn, status, text, token_gateway,
    },
    in_time, pass, refusal, until,
    upstream::{Reply, Seen, Upstream, gate},
    within,
};
use http::{
    Method, Request,
    header::{
        AUTHORIZATION, CONNECTION, CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE, COOKIE, HOST,
        UPGRADE, USER_AGENT,
    },
};
use http_body_util::{BodyExt as _, Full};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use jiff::Timestamp;
use reqwest::{Body, RequestBuilder};
use serde_json::{Value, json};
use tokio::{
    io::{AsyncReadExt as _, AsyncWriteExt as _},
    net::TcpStream,
};

#[cfg(test)]
pub mod harness;

/// Requests that end before their time.
#[cfg(test)]
pub mod early {
    use std::time::Duration;

    use gatekeeper::{
        audit::Actor,
        store::{
            policies,
            users::{self, UserUpdate},
        },
    };
    use gk_policy::Target;
    use jiff::Timestamp;
    use tokio::sync::oneshot;
    use uuid::Uuid;

    use super::harness::{
        gateway::{Gateway, OK, STREAM, chat, max, running, settings},
        in_time,
        upstream::{Gate, Reply, Upstream, gate},
        within,
    };

    /// What ends a request.
    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    pub enum End {
        ClientLeaves,
        /// It has got everything but the end of the stream.
        ClientIsDone,
        UserDisabled,
        UpstreamBreaks,
        PolicyDeleted,
    }

    /// How long the end of a request may take to reach the endpoint. For a client that leaves, the
    /// design says at once; a loaded machine may need more, and this still tells it from never.
    const SOON: Duration = Duration::from_secs(3);

    pub const EVENT: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"12345678\"}}]}\n\n";
    pub const USAGE: &str =
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":2}}\n\n";

    impl End {
        /// Prepares the endpoint for one request. The gate is before what ends it.
        fn script(self, upstream: &Upstream, is_streaming: bool, gate: &Gate) {
            let reply = match (self, is_streaming) {
                (Self::ClientIsDone, _) => Reply::default()
                    .head(200, STREAM)
                    .send([EVENT, USAGE].concat()),
                (_, true) => Reply::default().head(200, STREAM).send(EVENT),
                (_, false) => Reply::default(),
            };
            let reply = reply.wait(gate);
            upstream.script(match self {
                Self::UpstreamBreaks => reply.disconnect(),
                _ if is_streaming => reply.send(EVENT),
                _ => reply.head(200, &[]).send(OK),
            });
            if self == Self::UpstreamBreaks && !is_streaming {
                upstream.script(Reply::default().disconnect());
            }
        }

        async fn happen(self, gateway: &Gateway, user_id: i64, policy: Uuid, gate: &Gate) {
            let server = &gateway.server;
            let (now, actor) = (Timestamp::now(), Actor::default());
            match self {
                Self::ClientLeaves | Self::ClientIsDone => {}
                Self::UserDisabled => {
                    let update = UserUpdate {
                        display_name: String::new(),
                        enabled: false,
                        ends_at: None,
                    };
                    server
                        .write(move |t| users::update(t, now, actor, user_id, &update))
                        .await;
                    server.state().conns.close_user(user_id, None);
                }
                Self::UpstreamBreaks => gate.add_permits(1),
                Self::PolicyDeleted => {
                    server
                        .write(move |t| policies::delete(t, now, actor, policy))
                        .await;
                    gateway.reload().await;
                    gate.add_permits(1);
                }
            }
        }

        /// Whether the client still gets a whole answer.
        fn is_answered(self, is_streaming: bool) -> bool {
            self == Self::PolicyDeleted || self == Self::UpstreamBreaks && !is_streaming
        }
    }

    /// Ends a request of a new user before or in the middle of the answer. Returns its record.
    pub async fn ended(
        gateway: &Gateway,
        upstream: &Upstream,
        endpoint: i64,
        end: End,
        is_streaming: bool,
    ) -> String {
        let case = format!("{end:?} {is_streaming}");
        let count = gateway.usage(0).await.len();
        let name = format!("user{count}");
        let user_id = gateway.server.user(&name).await;
        let user = (
            Target::User { user_id },
            settings(|s| s.concurrency = Some(max(1))),
        );
        let policy = gateway.policy(vec![user, gateway.pool()], &[(0, 1)]).await;
        let client = gateway.server.connect(&name, false).await;
        let gate = gate();
        end.script(upstream, is_streaming, &gate);
        let request = chat(&client, "m", r#","stream":true"#);
        let (sender, first) = oneshot::channel();
        let request = tokio::spawn(async move {
            let mut answer = request.send().await?;
            if is_streaming {
                assert_eq!(answer.chunk().await?.as_deref(), Some(EVENT.as_bytes()));
                let _ = sender.send(());
            }
            answer.text().await
        });
        if is_streaming {
            in_time("the first event", first).await.expect("sent");
        }
        running(upstream, 1).await;
        assert_eq!(gateway.running(endpoint, user_id), (1, 1), "{case}");

        if matches!(end, End::ClientLeaves | End::ClientIsDone) {
            request.abort();
        }
        end.happen(gateway, user_id, policy, &gate).await;
        within(SOON, &case, running(upstream, 0)).await;
        let record = gateway.last_usage(count + 1).await;
        assert_eq!(gateway.running(endpoint, user_id), (0, 0), "{case}");
        let result = in_time(&case, request).await;
        let is_whole = matches!(&result, Ok(Ok(_)));
        assert_eq!(
            is_whole,
            end.is_answered(is_streaming),
            "{case}: {result:?}"
        );
        record
    }
}

#[tokio::test]
async fn a_request_passes_with_only_the_endpoints_credential_and_is_recorded() {
    let gateway = Gateway::start().await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    let open = gateway.model("open", &[gpu]).await;
    gateway.model("secret", &[gpu]).await;
    let bob = gateway.server.user("bob").await;
    let provider_id = gateway.provider;
    let blocks = [
        Target::User { user_id: bob },
        Target::Provider { provider_id },
        Target::Model { model_id: open },
    ];
    let blocks = blocks.map(|target| (target, BlockSettings::default()));
    gateway.policy(blocks.into(), &[(0, 1), (1, 2)]).await;
    let client = gateway.server.connect("bob", false).await;

    // Access is decided on the value that is sent.
    let post = |body: &'static str| {
        client
            .request(Method::POST, "/v1/chat/completions?beta=true")
            .body(body)
    };
    let forbidden = post(r#"{"model":"open","model":"secret"}"#);
    assert_eq!(
        refusal(forbidden).await,
        (404, "model_not_found".to_owned())
    );
    assert!(upstream.take_seen().is_empty());

    let answer = r#"{"usage":{"prompt_tokens":100,"completion_tokens":7,"prompt_tokens_details":{"cached_tokens":60}}}"#;
    upstream.script(
        Reply::default()
            .head(
                200,
                &[("location", "http://10.0.0.7/"), ("request-id", "r1")],
            )
            .send(answer),
    );
    let body = r#"{"model":"secret","n":[ 1 ],"model":"open"}"#;
    let request = post(body)
        .header(AUTHORIZATION, "Bearer mine")
        .header("x-api-key", "mine")
        .header(COOKIE, "mine")
        // Read as UTF-7 or unpacked, the body could name another model.
        .header(CONTENT_TYPE, "application/json; charset=utf-7")
        .header(CONTENT_ENCODING, "deflate")
        .header(USER_AGENT, "codex/1")
        .header("x-custom", "1");
    let received = request.send().await.expect("an answer");
    assert_eq!(received.status(), 200);
    assert_eq!(received.headers()["request-id"], "r1");
    assert!(!received.headers().contains_key("location"));
    assert_eq!(received.text().await.expect("complete"), answer);

    let seen = upstream.take_seen().remove(0);
    assert_eq!(seen.method, Method::POST);
    assert_eq!(seen.uri, "/v1/chat/completions?beta=true");
    assert_eq!(seen.body, r#"{"model":"up/open","n":[ 1 ]}"#);
    let credentials: Vec<_> = seen.headers.get_all(AUTHORIZATION).iter().collect();
    assert_eq!(credentials, ["Bearer sk-own"]);
    let has_mine = seen
        .headers
        .values()
        .any(|v| v.as_bytes().ends_with(b"mine"));
    assert!(!has_mine, "{:?}", seen.headers);
    assert_eq!(seen.headers["x-custom"], "1");
    let kinds: Vec<_> = seen.headers.get_all(CONTENT_TYPE).iter().collect();
    assert_eq!(kinds, ["application/json"]);
    assert!(!seen.headers.contains_key(CONTENT_ENCODING));

    let mut usage = gateway.usage(1).await;
    assert_eq!(usage.len(), 1, "a refused request has no record");
    let mut usage = usage.remove(0);
    for field in ["id", "ts", "duration_ms", "ttfb_ms", "queued_ms"] {
        assert!(usage[field].take().is_i64(), "{field}");
    }
    let login = gateway.server.audit(Kind::LoginAccepted).await.remove(0);
    let expected = json!({
        "stream": "usage", "tenant": "a", "id": null, "ts": null, "user_id": bob, "username": "bob", "key_id": 1,
        "model_id": open, "model_name": "open", "provider_name": "pool", "endpoint_id": gpu,
        "endpoint_name": "gpu", "api": "chat", "status": 200, "error_code": null,
        "duration_ms": null, "ttfb_ms": null, "queued_ms": null, "tok_in": 40,
        "tok_cache_read": 60, "tok_cache_write": 0, "tok_out": 7,
        "cost_nusd": 40 * 1000 + 60 * 100 + 7 * 10_000, "estimated": false,
        "conn_id": login.conn_id, "ip": "127.0.0.1", "user_agent": "codex/1",
        "bytes_in": body.len(), "bytes_out": answer.len(), "global": false,
    });
    assert_eq!(usage, expected);
    gateway.stop().await;
}

/// The credentials that arrived with a request, however many and in whatever header.
fn credentials(seen: &Seen) -> Vec<String> {
    let headers = seen.headers.iter().filter_map(|(name, value)| {
        let value = String::from_utf8_lossy(value.as_bytes());
        let is_credential = name == AUTHORIZATION || value.contains("sk-") || value == "mine";
        is_credential.then(|| format!("{name}: {value}"))
    });
    headers.collect()
}

#[tokio::test]
async fn a_provider_with_user_tokens_gets_the_users_own_and_refuses_who_has_none() {
    let gateway = Gateway::start().await;
    let (first, second) = (Upstream::start().await, Upstream::start().await);
    let a = gateway.endpoint("a", first.address, |_| {}).await;
    let b = gateway
        .endpoint("b", second.address, |endpoint| {
            endpoint.priority = 1;
            endpoint.auth_style = AuthStyle::XApiKey;
        })
        .await;
    gateway.model("m", &[a, b]).await;
    let alice = gateway.user("alice", BlockSettings::default()).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let carol = gateway.server.connect("carol", false).await;
    let provider = gateway.provider;
    require_tokens(&gateway.state, provider, true).await;
    let alice_id = gateway.server.user("alice").await;
    set_token(&gateway.state, alice_id, provider, "sk-alice").await;

    let post = |client: &Client, path: &str| {
        client
            .request(Method::POST, &format!("/v1/{path}"))
            .header(AUTHORIZATION, "Bearer mine")
            .header("x-api-key", "mine")
            .header("x-litellm-api-key", "mine")
            .body(r#"{"model":"m"}"#)
    };
    for path in ["chat/completions", "messages/count_tokens"] {
        first.script(ok());
        assert_eq!(text(post(&alice, path)).await.0, 200, "{path}");
        let seen = first.take_seen().remove(0);
        assert_eq!(credentials(&seen), ["authorization: Bearer sk-alice"]);
    }
    first.script(status(503));
    first.script(status(503));
    second.script(ok());
    assert_eq!(text(post(&alice, "chat/completions")).await.0, 200);
    for seen in first.take_seen() {
        assert_eq!(credentials(&seen), ["authorization: Bearer sk-alice"]);
    }
    let seen = second.take_seen().remove(0);
    assert_eq!(credentials(&seen), ["x-api-key: sk-alice"]);

    let required = (403, "user_token_required".to_owned());
    assert_eq!(refusal(post(&bob, "chat/completions")).await, required);
    let (code, body) = text(post(&bob, "messages")).await;
    let expected = json!({"type": "error", "error": {
        "type": "permission_error",
        "message": "The provider pool needs your own token. Set it on the Models page of GateKeeper.",
    }});
    let body: Value = serde_json::from_str(&body).expect("JSON");
    assert_eq!((code, body), (403, expected));
    let get = |client: &Client| client.request(Method::GET, "/v1/models/m");
    assert_eq!(refusal(get(&bob)).await, required);
    // Without a policy path the model does not exist, whatever its provider requires.
    let unknown = (404, "model_not_found".to_owned());
    assert_eq!(refusal(post(&carol, "chat/completions")).await, unknown);
    assert_eq!(refusal(get(&carol)).await, unknown);
    assert_eq!((first.take_seen().len(), second.take_seen().len()), (0, 0));
    let refused = gateway.server.audit(Kind::AccessRefused).await;
    let refused: Vec<_> = refused
        .iter()
        .map(|entry| (entry.username.as_deref(), detail(entry)["reason"].clone()))
        .collect();
    let expected = [
        (Some("bob"), json!("no_token")),
        (Some("carol"), json!("not_allowed")),
    ];
    assert_eq!(refused, expected);

    first.script_list(list(&["up/m"]));
    assert_eq!(listed(&alice).await, ["m"]);
    let seen = first.take_seen().remove(0);
    assert_eq!(credentials(&seen), ["authorization: Bearer sk-alice"]);
    assert_eq!(listed(&bob).await, [""; 0]);

    require_tokens(&gateway.state, provider, false).await;
    for client in [&alice, &bob] {
        assert_eq!(listed(client).await, ["m"]);
        first.script(ok());
        assert_eq!(text(post(client, "chat/completions")).await.0, 200);
        let seen = first.take_seen().remove(0);
        assert_eq!(credentials(&seen), ["authorization: Bearer sk-own"]);
    }
    // Records are stored in order, so one of a refused request would be among them.
    let usage = gateway.usage(5).await;
    let users: Vec<_> = usage.iter().map(|row| row["username"].clone()).collect();
    assert_eq!(users, ["alice", "alice", "alice", "alice", "bob"]);
    gateway.stop().await;
}

#[tokio::test]
async fn users_see_the_models_that_their_own_token_lists() {
    let (gateway, upstream, alice) = token_gateway(&["a", "b"]).await;
    let (server, provider) = (&gateway.server, gateway.provider);
    let alice_id = server.user("alice").await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let bob_id = server.user("bob").await;
    // Nothing is asked for who can use nothing.
    let carol = server.connect("carol", false).await;
    set_token(
        &gateway.state,
        server.user("carol").await,
        provider,
        "sk-carol",
    )
    .await;
    upstream.script_list(list(&["up/a"]));
    assert_eq!(listed(&carol).await, [""; 0]);
    assert!(upstream.take_seen().is_empty());
    // The reply that is left is alice's.
    upstream.script_list(list(&["up/other", "up/b"]));
    for (client, id, token, name) in [
        (&alice, alice_id, "sk-alice", "a"),
        (&bob, bob_id, "sk-bob", "b"),
    ] {
        set_token(&gateway.state, id, provider, token).await;
        assert_eq!(listed(client).await, [name]);
        let seen = upstream.take_seen();
        assert_eq!(seen.len(), 1, "one list for both answers");
        let expected = format!("authorization: Bearer {token}");
        assert_eq!(credentials(&seen[0]), [expected]);
    }
    assert_eq!(listed(&alice).await, ["a"], "still her own list");

    // The provider decides about a request; no list is looked at.
    upstream.script(ok());
    assert_eq!(text(chat(&alice, "b", "")).await.0, 200);
    assert_eq!(upstream.take_seen().len(), 1);
    let hidden = alice.request(Method::GET, "/v1/models/b");
    assert_eq!(text(hidden).await.0, 200);

    // What is no complete list hides nothing. Each token is new, so the endpoint is asked again.
    let part = status(200).send(r#"{"data":[{"id":"up/a"}],"has_more":true}"#);
    for (case, reply) in [
        ("500", status(500)),
        ("401", status(401)),
        ("a part of the list", part),
        (
            "a broken body",
            status(200).send(r#"{"data":[{"id":"up/a"}"#),
        ),
        ("a hang-up", Reply::default().disconnect()),
    ] {
        set_token(&gateway.state, alice_id, provider, "sk-alice").await;
        upstream.script_list(reply);
        // It would count if the endpoint was asked twice.
        upstream.script_list(list(&["up/a"]));
        assert_eq!(listed(&alice).await, ["a", "b"], "{case}");
        assert_eq!(upstream.take_seen().len(), 1, "{case}");
        set_token(&gateway.state, alice_id, provider, "sk-alice").await;
        assert_eq!(listed(&alice).await, ["a"], "{case}: a new token");
        upstream.take_seen();
    }
    gateway.stop().await;
}

#[tokio::test]
async fn a_running_fetch_replaces_neither_a_later_check_nor_the_list_of_a_new_token() {
    let (gateway, upstream, alice) = token_gateway(&["a", "b"]).await;
    let (server, provider) = (&gateway.server, gateway.provider);
    let alice_id = server.user("alice").await;
    let models = || alice.request(Method::GET, "/v1/models");
    let gate = gate();
    let slow = || Reply::default().wait(&gate);
    let old = || slow().head(200, &[]).send(r#"{"data":[{"id":"up/a"}]}"#);

    set_token(&gateway.state, alice_id, provider, "sk-1").await;
    upstream.script_list(old());
    let first = spawn(models());
    running(&upstream, 1).await;
    upstream.script_list(list(&["up/b"]));
    let path = format!("/gatekeeper/api/me/tokens/{provider}/check");
    let check = alice.request(Method::POST, &path);
    let outcome = text(check.header("x-gatekeeper-csrf", "1")).await;
    assert_eq!(outcome, (200, r#"{"outcome":"accepted"}"#.to_owned()));
    assert_eq!(listed(&alice).await, ["b"], "the list of the check");
    gate.add_permits(1);
    let (_, answer) = in_time("the listing", first).await.expect("ends");
    assert!(answer.contains(r#""id":"b""#), "{answer}");
    assert_eq!(listed(&alice).await, ["b"], "not the older one");

    set_token(&gateway.state, alice_id, provider, "sk-2").await;
    upstream.script_list(old());
    let first = spawn(models());
    running(&upstream, 1).await;
    set_token(&gateway.state, alice_id, provider, "sk-3").await;
    upstream.script_list(list(&["up/b"]));
    assert_eq!(listed(&alice).await, ["b"], "asked with the new token");
    gate.add_permits(1);
    let (_, answer) = in_time("the listing", first).await.expect("ends");
    assert!(answer.contains(r#""id":"a""#), "{answer}");
    assert_eq!(listed(&alice).await, ["b"], "not of the old token");
    assert_eq!(upstream.take_seen().len(), 4);
    gateway.stop().await;
}

#[tokio::test]
async fn every_api_has_its_route_and_its_usage() {
    let gateway = Gateway::start().await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    gateway.model("m", &[gpu]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let openai = r#"{"usage":{"prompt_tokens":3,"completion_tokens":2}}"#;
    for (n, (path, answer, expected)) in [
        ("chat/completions", openai, "chat 200 - 3/0/0/2 23000"),
        ("completions", openai, "completions 200 - 3/0/0/2 23000"),
        (
            "responses",
            r#"{"id":"r","usage":{"input_tokens":9,"input_tokens_details":{"cached_tokens":4},"output_tokens":2}}"#,
            "responses 200 - 5/4/0/2 25400",
        ),
        (
            "messages",
            MESSAGE,
            "messages 200 - 1/3/2/4 45300",
        ),
        (
            "embeddings",
            r#"{"data":[],"usage":{"prompt_tokens":8}}"#,
            "embeddings 200 - 8/0/0/0 8000",
        ),
        (
            "rerank",
            r#"{"usage":{"total_tokens":9}}"#,
            "rerank 200 - 9/0/0/0 9000",
        ),
        (
            "messages/count_tokens",
            r#"{"input_tokens":70}"#,
            "count_tokens 200 - 0/0/0/0 0",
        ),
        // The 13 bytes of the request and the 5 of the text, at 4 bytes per token.
        (
            "chat/completions",
            r#"{"choices":[{"message":{"content":"hello"}}]}"#,
            "chat 200 - ~4/0/0/2 24000",
        ),
    ]
    .into_iter()
    .enumerate()
    {
        // hyper does not ask for the end of a body whose length it knows.
        let length = answer.len().to_string();
        let head = [("content-length", &*length)];
        upstream.script(Reply::default().head(200, &head).send(answer));
        let path = format!("/v1/{path}");
        let request = bob.request(Method::POST, &path).body(r#"{"model":"m"}"#);
        assert_eq!(text(request).await, (200, answer.to_owned()), "{path}");
        assert_eq!(upstream.take_seen()[0].uri, path.as_str());
        assert_eq!(gateway.last_usage(n + 1).await, expected, "{path}");
    }
    let hello = bob.request(Method::HEAD, "/api/hello").send().await;
    assert_eq!(hello.expect("an answer").status(), 200);
    gateway.stop().await;
}

#[tokio::test]
async fn bad_requests_are_refused_in_the_shape_of_their_api() {
    let gateway = Gateway::start_with(|config| {
        config.max_body_mib = 1.try_into().expect("above 0");
    })
    .await;
    let only_chat = |endpoint: &mut EndpointUpdate<'_>| {
        endpoint.apis = vec![Api::Chat].into();
        endpoint.enabled = false;
    };
    let nowhere = (Ipv4Addr::LOCALHOST, 1).into();
    let gpu = gateway.endpoint("gpu", nowhere, only_chat).await;
    gateway.model("m", &[gpu]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let large = format!(r#"{{"model":"m","x":"{}"}}"#, "x".repeat(1 << 20));
    let m = r#"{"model":"m"}"#;
    for (method, path, body, status, code) in [
        (Method::POST, "batches", m, 404, "unsupported_endpoint"),
        (Method::GET, "responses/r1", "", 404, "unsupported_endpoint"),
        (Method::DELETE, "models/m", "", 404, "unsupported_endpoint"),
        (
            Method::GET,
            "chat/completions",
            "",
            404,
            "unsupported_endpoint",
        ),
        (
            Method::POST,
            "chat/completions",
            "{",
            400,
            "invalid_request",
        ),
        (
            Method::POST,
            "chat/completions",
            "{}",
            400,
            "invalid_request",
        ),
        (
            Method::POST,
            "chat/completions",
            &large,
            413,
            "request_too_large",
        ),
        (Method::POST, "completions", m, 400, "unsupported_api"),
        (Method::GET, "models/x", "", 404, "model_not_found"),
        (Method::GET, "models/%FF", "", 404, "model_not_found"),
    ] {
        let request = bob.request(method, &format!("/v1/{path}"));
        let refused = refusal(request.body(body.to_owned())).await;
        assert_eq!(refused, (status, code.to_owned()), "{path}");
    }
    for (path, body, status, kind) in [
        ("messages/batches", m, 404, "not_found_error"),
        ("messages", "{", 400, "invalid_request_error"),
        ("messages", &large, 413, "request_too_large"),
        ("messages", r#"{"model":"x"}"#, 404, "not_found_error"),
        ("messages/count_tokens", m, 400, "invalid_request_error"),
    ] {
        let request = bob.request(Method::POST, &format!("/v1/{path}"));
        let (answered, body) = text(request.body(body.to_owned())).await;
        let body: Value = serde_json::from_str(&body).expect("JSON");
        let shape = (&body["type"], &body["error"]["type"]);
        assert_eq!(
            (answered, shape),
            (status, (&json!("error"), &json!(kind))),
            "{path}"
        );
    }
    // Codex falls back to HTTP only on this status.
    for (path, upgrade, expected) in [
        ("responses", "WebSocket", 426),
        ("models", "websocket", 426),
        ("responses", "h2c", 404),
        ("models", "h2c", 200),
    ] {
        let request = bob.request(Method::GET, &format!("/v1/{path}"));
        let request = request.header(UPGRADE, upgrade);
        let (status, body) = text(request.header(CONNECTION, "upgrade")).await;
        assert_eq!(status, expected, "{path} {upgrade}");
        let is_refused = body.contains("unsupported_endpoint");
        assert_eq!(is_refused, expected != 200, "{path} {upgrade}: {body}");
    }
    // This one is let through, and its record is stored behind any earlier one.
    let admitted = refusal(chat(&bob, "m", "")).await;
    assert_eq!(admitted, (503, "no_endpoint_available".to_owned()));
    assert_eq!(gateway.usage(1).await.len(), 1);
    gateway.stop().await;
}

#[tokio::test]
async fn a_stream_arrives_event_by_event_without_usage_nobody_asked_for() {
    const FIRST: &str = "data: {\"choices\":[{\"delta\":{\"content\":\"hi\"}}]}\n\n";
    const DONE: &str = "data: [DONE]\n\n";
    const CUT_DONE: &str = "data: [DONE]";

    let gateway = Gateway::start().await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    gateway.model("m", &[gpu]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let asked = r#","stream_options":{"include_usage":true}"#;
    let cut_usage = USAGE.trim_end();
    for (n, (fields, pieces, rest)) in [
        ("", [USAGE, DONE], DONE),
        (asked, [USAGE, DONE], &[USAGE, DONE].concat()),
        // Some servers leave out the blank line at the very end.
        ("", [USAGE, CUT_DONE], CUT_DONE),
        ("", [DONE, cut_usage], DONE),
        (asked, [DONE, cut_usage], &[DONE, cut_usage].concat()),
    ]
    .into_iter()
    .enumerate()
    {
        let gate = gate();
        let length = (FIRST.len() + pieces.concat().len()).to_string();
        let kind = ("content-type", "Text/Event-Stream; charset=utf-8");
        upstream.script(
            Reply::default()
                .head(200, &[kind, ("content-length", &length)])
                .send(FIRST)
                .wait(&gate)
                .send(pieces[0])
                .send(pieces[1]),
        );
        let request = chat(&bob, "m", &format!(r#","stream":true{fields}"#));
        let mut answer = request.send().await.expect("an answer");
        let is_whole = !fields.is_empty();
        assert_eq!(answer.headers().contains_key(CONTENT_LENGTH), is_whole);
        let first = in_time("the first event", answer.chunk()).await;
        assert_eq!(first.expect("no error").as_deref(), Some(FIRST.as_bytes()));
        gate.add_permits(1);
        assert_eq!(answer.text().await.expect("complete"), rest, "{fields}");
        let sent = upstream.take_seen().remove(0).body;
        assert!(sent.ends_with(format!("{asked}}}").as_bytes()), "{sent:?}");
        let recorded = gateway.last_usage(n + 1).await;
        assert_eq!(recorded, "chat 200 - 3/0/0/2 23000", "{pieces:?}");
    }
    gateway.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn large_bodies_pass_unchanged_and_are_counted() {
    let gateway = Gateway::start().await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    gateway.model("m", &[gpu]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let piece = "[0.25,-1],".repeat(100_000);
    let gate = gate();
    let start = r#"{"data":["#;
    let mut reply = Reply::default().head(200, &[]).send(start).wait(&gate);
    let mut answer = start.to_owned();
    for _ in 0..20 {
        reply = reply.send(piece.clone());
        answer.push_str(&piece);
    }
    let end = r#"0],"usage":{"prompt_tokens":8}}"#;
    answer.push_str(end);
    upstream.script(reply.send(end));
    let input = "x".repeat(3 << 20);
    let request = bob
        .request(Method::POST, "/v1/embeddings")
        .body(format!(r#"{{"model":"m","input":"{input}"}}"#));
    let mut received = request.send().await.expect("an answer");
    assert_eq!(received.status(), 200);
    let first = in_time("the first piece", received.chunk()).await;
    assert_eq!(first.expect("no error").as_deref(), Some(start.as_bytes()));
    gate.add_permits(1);
    let rest = received.text().await.expect("complete");
    assert!(rest == answer[start.len()..], "{} bytes", rest.len());
    let sent = upstream.take_seen().remove(0).body;
    assert!(sent == format!(r#"{{"model":"up/m","input":"{input}"}}"#));
    assert_eq!(gateway.last_usage(1).await, "embeddings 200 - 8/0/0/0 8000");
    gateway.stop().await;
}

/// A request of the Responses API that continues `previous`.
fn follow_up(client: &Client, model: &str, previous: &str) -> RequestBuilder {
    client.request(Method::POST, "/v1/responses").body(format!(
        r#"{{"model":"{model}","previous_response_id":"{previous}"}}"#
    ))
}

#[tokio::test]
async fn a_response_is_continued_only_by_its_owner_and_where_it_is_stored() {
    let gateway = Gateway::start().await;
    let (near, far) = (Upstream::start().await, Upstream::start().await);
    // The second one is only used when the first is not.
    let a = gateway.endpoint("near", near.address, |_| {}).await;
    let b = gateway
        .endpoint("far", far.address, |endpoint| endpoint.priority = 1)
        .await;
    gateway.model("m", &[a, b]).await;
    gateway.model("only-near", &[a]).await;
    let alice = gateway.user("alice", BlockSettings::default()).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;

    near.script(status(503));
    near.script(status(503));
    let created = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\n";
    let gate = gate();
    far.script(
        Reply::default()
            .head(200, STREAM)
            .send(created)
            .wait(&gate)
            .send("data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"usage\":{\"input_tokens\":1,\"output_tokens\":1}}}\n\n"),
    );
    let first = alice
        .request(Method::POST, "/v1/responses")
        .body(r#"{"model":"m","stream":true,"input":"hi"}"#);
    let mut first = first.send().await.expect("an answer");
    let event = in_time("the first event", first.chunk()).await;
    assert_eq!(
        event.expect("no error").as_deref(),
        Some(created.as_bytes())
    );

    // The client may go on as soon as it knows the id.
    far.script(
        Reply::default()
            .head(200, &[])
            .send(r#"{"id":"r2","usage":{"input_tokens":1}}"#),
    );
    assert_eq!(text(follow_up(&alice, "m", "r1")).await.0, 200);
    gate.add_permits(1);
    first.text().await.expect("complete");
    far.script(ok());
    assert_eq!(text(follow_up(&alice, "m", "r2")).await.0, 200);
    assert_eq!((near.take_seen().len(), far.take_seen().len()), (2, 3));

    // An endpoint that gives an id twice does not give Alice's response away.
    near.script(Reply::default().head(200, &[]).send(r#"{"id":"r1"}"#));
    let same_id = bob.request(Method::POST, "/v1/responses");
    assert_eq!(text(same_id.body(r#"{"model":"m"}"#)).await.0, 200);
    far.script(ok());
    assert_eq!(text(follow_up(&alice, "m", "r1")).await.0, 200);
    assert_eq!((near.take_seen().len(), far.take_seen().len()), (1, 1));

    let not_found = (400, "previous_response_not_found".to_owned());
    for (case, request) in [
        ("another user's", follow_up(&bob, "m", "r1")),
        ("unknown", follow_up(&alice, "m", "r9")),
        (
            "not at this model's endpoints",
            follow_up(&alice, "only-near", "r1"),
        ),
    ] {
        assert_eq!(refusal(request).await, not_found, "{case}");
    }
    for field in [r#""background":true"#, r#""request_id":"r1""#] {
        let request = bob.request(Method::POST, "/v1/responses");
        let refused = refusal(request.body(format!(r#"{{"model":"m",{field}}}"#))).await;
        assert_eq!(
            refused,
            (400, "unsupported_parameter".to_owned()),
            "{field}"
        );
    }

    gateway.disable("far", far.address, b).await;
    let elsewhere = refusal(follow_up(&alice, "m", "r1")).await;
    assert_eq!(elsewhere, (503, "no_endpoint_available".to_owned()));
    assert_eq!((near.take_seen().len(), far.take_seen().len()), (0, 0));
    gateway.stop().await;
}

#[tokio::test]
async fn a_session_stays_at_one_endpoint_until_that_fails() {
    let gateway = Gateway::start().await;
    let mut upstreams = vec![Upstream::start().await, Upstream::start().await];
    let a = gateway.endpoint("a", upstreams[0].address, |_| {}).await;
    let b = gateway.endpoint("b", upstreams[1].address, |_| {}).await;
    gateway.model("m", &[a, b]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let turn = || chat(&bob, "m", "").header("x-session-id", "s");
    for upstream in &upstreams {
        (0..20).for_each(|_| upstream.script(ok()));
    }
    for _ in 0..20 {
        assert_eq!(text(turn()).await.0, 200);
    }
    let mut seen = upstreams
        .iter()
        .map(|u| u.take_seen().len())
        .collect::<Vec<_>>();
    if seen[0] == 0 {
        upstreams.reverse();
        seen.reverse();
    }
    assert_eq!(seen, [20, 0]);

    // The first one is down for a moment. The retry fails too, so the session moves and stays.
    let [first, second] = &upstreams[..] else {
        unreachable!()
    };
    first.script(status(502));
    first.script(status(503));
    for _ in 0..3 {
        assert_eq!(text(turn()).await.0, 200);
    }
    assert_eq!((first.take_seen().len(), second.take_seen().len()), (2, 3));

    // Now the second one is gone, with its connections.
    first.script(ok());
    first.script(ok());
    drop(upstreams.pop());
    for _ in 0..2 {
        assert_eq!(text(turn()).await.0, 200);
    }
    assert_eq!(upstreams[0].take_seen().len(), 2);
    let usage = gateway.usage(25).await;
    assert!(usage.iter().all(|usage| usage["status"] == 200));
    assert_ne!(usage[22]["endpoint_id"], usage[24]["endpoint_id"]);
    gateway.stop().await;
}

#[tokio::test]
async fn a_failing_request_is_retried_once_and_moves_to_three_endpoints_at_most() {
    let gateway = Gateway::start().await;
    let mut upstreams = Vec::new();
    let mut endpoints = Vec::new();
    for (priority, name) in (0..).zip(["a", "b", "c", "d"]) {
        let upstream = Upstream::start().await;
        let change = move |endpoint: &mut EndpointUpdate<'_>| {
            endpoint.priority = priority;
        };
        endpoints.push(gateway.endpoint(name, upstream.address, change).await);
        upstreams.push(upstream);
    }
    gateway.model("m", &endpoints).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let seen = || {
        upstreams
            .iter()
            .map(|u| u.take_seen().len())
            .collect::<Vec<_>>()
    };

    // A connection that breaks before the answer is a failure too.
    upstreams[0].script(Reply::default().disconnect());
    upstreams[0].script(ok());
    assert_eq!(text(chat(&bob, "m", "")).await, (200, OK.to_owned()));
    assert_eq!(seen(), [2, 0, 0, 0]);
    let duration = gateway.usage(1).await[0]["duration_ms"].as_i64();
    assert!(duration >= Some(250), "no pause: {duration:?}");

    for upstream in &upstreams[..3] {
        upstream.script(status(504));
        upstream.script(Reply::default().disconnect());
    }
    let answer = chat(&bob, "m", "").send().await.expect("an answer");
    assert_eq!(answer.status(), 503);
    assert_eq!(answer.headers()["retry-after"], "10");
    drop(answer);
    assert_eq!(seen(), [2, 2, 2, 0]);
    let failed = gateway.last_usage(2).await;
    assert_eq!(failed, "chat 503 no_endpoint_available 0/0/0/0 0");
    assert_eq!(gateway.usage(2).await[1]["endpoint_name"], "c");

    // Other errors are the answer.
    let error = r#"{"error":"the prompt was: hi"}"#;
    upstreams[0].script(status(500).send(error));
    assert_eq!(text(chat(&bob, "m", "")).await, (500, error.to_owned()));
    assert_eq!(seen(), [1, 0, 0, 0]);
    let failed = gateway.last_usage(3).await;
    assert_eq!(failed, "chat 500 upstream_error 0/0/0/0 0");
    assert!(!gateway.usage(3).await[2].to_string().contains("prompt was"));

    // Broken connections do not put an endpoint out of use, three failures in a row do.
    let break_off = || Reply::default().disconnect();
    let refuse = || status(503);
    let failures: [(usize, &dyn Fn() -> Reply); 5] = [
        (2, &break_off),
        (2, &break_off),
        (2, &refuse),
        (2, &refuse),
        (0, &refuse),
    ];
    for (count, failure) in failures {
        (0..count).for_each(|_| upstreams[0].script(failure()));
        upstreams[1].script(ok());
        assert_eq!(text(chat(&bob, "m", "")).await.0, 200);
        assert_eq!(seen(), [count, 1, 0, 0]);
    }
    // Nor can one be used that nobody can connect to.
    let nowhere = (Ipv4Addr::LOCALHOST, 0).into();
    let gone = gateway.endpoint("gone", nowhere, |_| {}).await;
    gateway.model("gone", &[gone]).await;
    for _ in 0..2 {
        assert_eq!(text(chat(&bob, "gone", "")).await.0, 503);
    }
    assert!(!gateway.server.state().balancer.load(gone).healthy);
    gateway.stop().await;
}

#[tokio::test]
async fn a_busy_answer_moves_only_requests_without_a_cache() {
    let gateway = Gateway::start().await;
    let (first, second) = (Upstream::start().await, Upstream::start().await);
    let a = gateway.endpoint("a", first.address, |_| {}).await;
    let b = gateway
        .endpoint("b", second.address, |endpoint| {
            endpoint.priority = 1;
            one_slot(endpoint);
        })
        .await;
    gateway.model("m", &[a, b]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let busy = |status, text: &str| {
        Reply::default()
            .head(status, &[("retry-after", "7"), ("x-should-retry", "true")])
            .send(text.to_owned())
    };
    let seen = || (first.take_seen().len(), second.take_seen().len());

    // The first turn of a session has no cache yet.
    for (session, status) in [("", 429), ("s", 529)] {
        first.script(busy(status, "a"));
        second.script(ok());
        let request = chat(&bob, "m", "").header("x-session-id", session);
        assert_eq!(text(request).await.0, 200, "{session:?}");
        assert_eq!(seen(), (1, 1), "{session:?}");
    }
    // It went to the second one, which is where its cache is.
    let large = "b".repeat(2 << 20);
    second.script(busy(429, &large));
    first.script(busy(429, "a")); // for the next request
    let answer = chat(&bob, "m", "").header("x-session-id", "s").send().await;
    let answer = answer.expect("an answer");
    assert_eq!(answer.status(), 429);
    assert_eq!(answer.headers()["retry-after"], "7");
    assert_eq!(answer.headers()["x-should-retry"], "true");
    assert_eq!(answer.text().await.expect("complete"), large);
    assert_eq!(seen(), (0, 1));

    // Without another free endpoint, the last such answer passes.
    second.script(busy(529, "b"));
    assert_eq!(text(chat(&bob, "m", "")).await, (529, "b".to_owned()));
    first.script(busy(429, "a"));
    second.script(status(503));
    second.script(status(503));
    assert_eq!(text(chat(&bob, "m", "")).await, (429, "a".to_owned()));
    assert_eq!(gateway.usage(5).await[4]["endpoint_name"], "a");
    let gate = gate();
    second.script(Reply::default().wait(&gate).head(200, &[]).send(OK));
    first.script(busy(429, "a"));
    let holder = spawn(chat(&bob, "m", ""));
    running(&second, 1).await;
    first.script(busy(429, "a"));
    let at_once = in_time("no waiting", text(chat(&bob, "m", ""))).await;
    assert_eq!(at_once, (429, "a".to_owned()));

    // A client that leaves while its request waits after a failure has used nothing.
    first.script(status(503));
    first.script(status(503));
    let waiting = spawn(chat(&bob, "m", ""));
    gateway.waiting(1).await;
    assert_eq!(
        gateway.running(a, 0).0,
        0,
        "the failed attempt holds no slot"
    );
    waiting.abort();
    let left = gateway.last_usage(7).await;
    assert_eq!(left, "chat 499 client_closed 0/0/0/0 0");
    gate.add_permits(1);
    assert_eq!(in_time("the holder", holder).await.expect("ends").0, 200);
    gateway.stop().await;
}

#[tokio::test]
async fn a_free_slot_goes_to_the_highest_class_and_never_to_a_client_that_left() {
    let Busy {
        gateway,
        upstream,
        endpoint,
        alice,
        gate,
        holder,
    } = Busy::start().await;
    let low = gateway
        .user("low", settings(|s| s.qos = Some(Qos::Low)))
        .await;
    let high = settings(|s| {
        s.qos = Some(Qos::High);
        s.concurrency = Some(max(1));
    });
    let high = gateway.user("high", high).await;
    let high_id = gateway.server.user("high").await;

    let low = spawn(chat(&low, "m", r#","who":"low""#));
    gateway.waiting(1).await;
    let gone = spawn(chat(&high, "m", r#","who":"gone""#));
    gateway.waiting(2).await;
    assert_eq!(
        gateway.running(endpoint, high_id),
        (1, 1),
        "it counts while it waits"
    );
    // Counting tokens neither waits nor needs the slot.
    upstream.script(Reply::default().head(200, &[]).send("{}"));
    let count = alice.request(Method::POST, "/v1/messages/count_tokens");
    assert_eq!(text(count.body(r#"{"model":"m"}"#)).await.0, 200);
    gone.abort();
    gateway.waiting(1).await;
    assert_eq!(gateway.running(endpoint, high_id), (1, 0));
    let left = gateway.last_usage(2).await;
    assert_eq!(left, "chat 499 client_closed 0/0/0/0 0");
    let left = gateway.usage(2).await.remove(1);
    assert_eq!(left["endpoint_id"], Value::Null);
    assert!(left["queued_ms"].as_i64() > Some(0), "{left}");

    let high = spawn(chat(&high, "m", r#","who":"high""#));
    gateway.waiting(2).await;
    upstream.script(ok());
    upstream.script(ok());
    gate.add_permits(1);
    for request in [holder, high, low] {
        assert_eq!(in_time("an answer", request).await.expect("ends").0, 200);
    }
    let order: Vec<String> = upstream
        .take_seen()
        .iter()
        .filter_map(|seen| {
            let body: Value = serde_json::from_slice(&seen.body).expect("JSON");
            Some(body["who"].as_str()?.to_owned())
        })
        .collect();
    assert_eq!(order, ["alice", "high", "low"]);
    assert_eq!(gateway.usage(5).await.len(), 5);
    gateway.stop().await;
}

#[tokio::test]
async fn waiting_ends_after_30_seconds_in_total() {
    let Busy {
        gateway,
        upstream: first,
        endpoint,
        alice,
        gate: first_gate,
        holder: first_holder,
    } = Busy::start().await;
    let second = Upstream::start().await;
    let later = |endpoint: &mut EndpointUpdate<'_>| {
        endpoint.priority = 1;
        one_slot(endpoint);
    };
    let other = gateway.endpoint("other", second.address, later).await;
    gateway.model("other", &[other]).await;
    gateway.model("both", &[endpoint, other]).await;
    let second_gate = gate();
    second.script(Reply::default().wait(&second_gate).head(200, &[]).send(OK));
    let second_holder = spawn(chat(&alice, "other", ""));
    running(&second, 1).await;

    let waiting = chat(&alice, "both", "");
    let waiting = tokio::spawn(async { waiting.send().await.expect("an answer") });
    gateway.waiting(1).await;
    pass(Duration::from_secs(20)).await;
    assert_eq!(text(alice.request(Method::GET, "/v1/models")).await.0, 200);
    gateway.waiting(1).await;
    // The first endpoint is free now, but down. The time at the second one is what is left.
    let mut asked = 0;
    first.script(status(503));
    first.script(status(503));
    first_gate.add_permits(1);
    until("the failures", async || {
        asked += first.take_seen().len();
        (asked == 3).then_some(())
    })
    .await;
    // In small steps, so that the end is seen when it comes.
    until("the refusal", async || {
        pass(Duration::from_millis(250)).await;
        waiting.is_finished().then_some(())
    })
    .await;
    let refused = waiting.await.expect("ends");
    assert_eq!(refused.status(), 429);
    assert_eq!(refused.headers()["retry-after"], "5");
    let refused = refused.text().await.expect("complete");
    assert!(refused.contains("endpoint_busy"), "{refused}");
    let usage = gateway.usage(2).await.remove(1);
    assert_eq!(row(&usage), "chat 429 endpoint_busy 0/0/0/0 0");
    // Without the 250 ms before the retry.
    let queued = usage["queued_ms"].as_i64().expect("a number");
    assert!((29_000..32_000).contains(&queued), "{usage}");
    let refused = gateway.server.audit(Kind::AccessRefused).await.remove(0);
    assert_eq!(detail(&refused), json!({"reason": "endpoint_busy"}));
    second_gate.add_permits(1);
    for holder in [first_holder, second_holder] {
        let answer = in_time("the holder", holder).await.expect("ends");
        assert_eq!(answer, (200, OK.to_owned()));
    }
    gateway.stop().await;
}

#[tokio::test]
async fn limits_belong_to_the_block_that_sets_them() {
    let gateway = Gateway::start().await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    let slow = gateway.model("slow", &[gpu]).await;
    gateway.model("fast", &[gpu]).await;
    let user_id = gateway.server.user("bob").await;
    let blocks = vec![
        (
            Target::User { user_id },
            settings(|s| s.rpm = Some(max(60))),
        ),
        gateway.pool(),
        (
            Target::Model { model_id: slow },
            settings(|s| s.rpm = Some(max(10))),
        ),
    ];
    gateway.policy(blocks, &[(0, 1), (1, 2)]).await;
    let bob = gateway.server.connect("bob", false).await;
    (0..12).for_each(|_| upstream.script(ok()));
    for _ in 0..10 {
        assert_eq!(text(chat(&bob, "slow", "")).await.0, 200);
    }
    let refused = chat(&bob, "slow", "").send().await.expect("an answer");
    assert_eq!(refused.status(), 429);
    let wait: u64 = refused.headers()["retry-after"]
        .to_str()
        .expect("text")
        .parse()
        .expect("a number");
    assert!((1..=60).contains(&wait), "{wait}");
    drop(refused);
    // Counting tokens is not limited, and does not count.
    let count = bob.request(Method::POST, "/v1/messages/count_tokens");
    assert_eq!(text(count.body(r#"{"model":"slow"}"#)).await.0, 200);
    assert_eq!(text(chat(&bob, "fast", "")).await.0, 200);

    // Two members share two places.
    let group_id = gateway.group("team", ["carol", "dave"]).await;
    let shared = settings(|s| {
        s.concurrency = Some(max(2));
        s.counting = Counting::Shared;
    });
    let team = vec![(Target::Group { group_id }, shared), gateway.pool()];
    gateway.policy(team, &[(0, 1)]).await;
    let (carol, dave) = (
        gateway.server.connect("carol", false).await,
        gateway.server.connect("dave", false).await,
    );
    let gate = gate();
    for _ in 0..2 {
        upstream.script(Reply::default().wait(&gate).head(200, &[]).send(OK));
    }
    let held = [
        spawn(chat(&carol, "fast", "")),
        spawn(chat(&dave, "fast", "")),
    ];
    running(&upstream, 2).await;
    for client in [&carol, &dave] {
        let third = refusal(chat(client, "fast", "")).await;
        assert_eq!(third, (429, "concurrency_limit_exceeded".to_owned()));
    }
    gate.add_permits(2);
    for held in join_all(held).await {
        assert_eq!(held.expect("ends").0, 200);
    }
    upstream.script(ok());
    assert_eq!(
        text(chat(&carol, "fast", "")).await.0,
        200,
        "a place is free again"
    );
    assert_eq!(gateway.usage(15).await.len(), 15, "refusals have no record");
    let refused = gateway.server.audit(Kind::AccessRefused).await;
    let refused: Vec<_> = refused
        .iter()
        .map(|entry| detail(entry)["reason"].clone())
        .collect();
    assert_eq!(refused, ["rate", "streams", "streams"]);
    gateway.stop().await;
}

#[tokio::test]
async fn models_without_a_path_do_not_exist_for_the_user() {
    let gateway = Gateway::start().await;
    let nowhere = (Ipv4Addr::LOCALHOST, 1).into();
    let disabled = |endpoint: &mut EndpointUpdate<'_>| endpoint.enabled = false;
    let gpu = gateway.endpoint("gpu", nowhere, disabled).await;
    let closed = gateway.model("org/closed", &[gpu]).await;
    let open = gateway.model("open", &[gpu]).await;
    gateway.model("secret", &[gpu]).await;
    let user_id = gateway.server.user("bob").await;
    // Open for one minute, about half a week from now.
    let later = Timestamp::now() + jiff::SignedDuration::from_hours(84);
    let day = later.strftime("%a").to_string().to_lowercase();
    let windows = format!(r#"[{{"days":["{day}"],"from":"12:00","to":"12:01"}}]"#);
    let windows: Windows = serde_json::from_str(&windows).expect("valid");
    let provider_id = gateway.provider;
    let none = BlockSettings::default();
    let blocks = vec![
        (Target::User { user_id }, none.clone()),
        (Target::Provider { provider_id }, none.clone()),
        (
            Target::Model { model_id: closed },
            settings(|s| s.windows = Some(windows)),
        ),
        (Target::Model { model_id: open }, none),
    ];
    gateway.policy(blocks, &[(0, 1), (1, 2), (1, 3)]).await;
    let bob = gateway.server.connect("bob", false).await;

    let model = |name: &str| {
        json!({
            "id": name, "object": "model", "created": 0, "owned_by": "pool",
            "display_name": format!("{name} (shown)"), "description": format!("About {name}."),
        })
    };
    let get = async |path: &str| {
        let (status, body) = text(bob.request(Method::GET, path)).await;
        assert_eq!(status, 200, "{path}");
        serde_json::from_str::<Value>(&body).expect("JSON")
    };
    let expected = json!({"object": "list", "data": [model("open"), model("org/closed")]});
    assert_eq!(get("/v1/models?limit=1000").await, expected);
    assert_eq!(get("/v1/models/org/closed").await, model("org/closed"));

    let outside = refusal(chat(&bob, "org/closed", "")).await;
    assert_eq!(outside, (403, "outside_time_window".to_owned()));
    let mut answers = Vec::new();
    for name in ["secret", "unknown"] {
        for request in [
            chat(&bob, name, ""),
            bob.request(Method::GET, &format!("/v1/models/{name}")),
        ] {
            let answer = request.send().await.expect("an answer");
            let mut headers = answer.headers().clone();
            headers.remove("date");
            answers.push((
                answer.status(),
                headers,
                answer.text().await.expect("complete"),
            ));
        }
    }
    assert_eq!(answers[0].0, 404);
    assert!(
        answers.iter().all(|answer| *answer == answers[0]),
        "{answers:?}"
    );
    let refused = gateway.server.audit(Kind::AccessRefused).await;
    let refused: Vec<_> = refused
        .iter()
        .map(|entry| (entry.target.as_deref(), detail(entry)["reason"].clone()))
        .collect();
    let expected = [
        (Some("org/closed"), json!("outside_window")),
        (Some("secret"), json!("not_allowed")),
        (Some("unknown"), json!("unknown_model")),
    ];
    assert_eq!(refused, expected);
    // The only request that is let through, and its record is stored behind any earlier one.
    assert_eq!(text(chat(&bob, "open", "")).await.0, 503);
    assert_eq!(gateway.usage(1).await.len(), 1);
    gateway.stop().await;
}

#[tokio::test]
async fn a_used_up_month_refuses_and_is_audited() {
    let gateway = Gateway::start().await;
    let nowhere = (Ipv4Addr::LOCALHOST, 1).into();
    let gpu = gateway.endpoint("gpu", nowhere, |_| {}).await;
    gateway.model("m", &[gpu]).await;
    let one_token = settings(|s| s.tokens_out = Some(Limit::Max(NonZeroU64::MIN)));
    let bob = gateway.user("bob", one_token).await;
    let spent = Monthly {
        tokens_out: 1,
        ..Monthly::default()
    };
    gateway.set_spent("bob", spent).await;

    let refused = refusal(chat(&bob, "m", "")).await;
    assert_eq!(refused, (403, "monthly_limit_reached".to_owned()));
    let audited = gateway.server.audit(Kind::AccessRefused).await;
    let reasons: Vec<_> = audited.iter().map(|entry| &entry.detail).collect();
    assert_eq!(reasons, [r#"{"reason":"monthly_limit"}"#]);
    gateway.stop().await;
}

#[tokio::test]
async fn the_prices_of_the_model_at_admission_count_at_whichever_endpoint_answers() {
    let gateway = Gateway::start().await;
    let (first, second) = (Upstream::start().await, Upstream::start().await);
    let a = gateway.endpoint("a", first.address, |_| {}).await;
    let b = gateway
        .endpoint("b", second.address, |endpoint| endpoint.priority = 1)
        .await;
    let model = gateway.model("m", &[a, b]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let gate = gate();
    (0..2).for_each(|_| first.script(status(503)));
    second.script(Reply::default().wait(&gate).head(200, &[]).send(OK));
    let running_since_before = spawn(chat(&bob, "m", ""));
    running(&second, 1).await;
    let output = Some(70_000_000);
    let dearer = Prices { output, ..PRICES };
    gateway.set_prices(model, dearer).await;
    gate.add_permits(1);
    running_since_before.await.expect("ends");
    assert_eq!(gateway.last_usage(1).await, "chat 200 - 1/0/0/1 11000");
    first.script(ok());
    text(chat(&bob, "m", "")).await;
    assert_eq!(gateway.last_usage(2).await, "chat 200 - 1/0/0/1 71000");
    let rows = gateway.usage(2).await;
    assert_eq!(
        [&rows[0]["endpoint_name"], &rows[1]["endpoint_name"]],
        ["b", "a"]
    );
    gateway.stop().await;
}

#[tokio::test]
async fn a_request_that_ends_early_frees_everything_and_is_recorded_once() {
    let gateway = Gateway::start().await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, one_slot).await;
    gateway.model("m", &[gpu]).await;
    // 27 bytes of the request are 7 tokens, 8 bytes of text are 2.
    for (end, is_streaming, expected) in [
        (
            End::ClientLeaves,
            false,
            "chat 499 client_closed ~7/0/0/0 7000",
        ),
        (
            End::ClientLeaves,
            true,
            "chat 499 client_closed ~7/0/0/2 27000",
        ),
        (End::ClientIsDone, true, "chat 200 - 3/0/0/2 23000"),
        (
            End::UserDisabled,
            false,
            "chat 499 client_closed ~7/0/0/0 7000",
        ),
        (
            End::UserDisabled,
            true,
            "chat 499 client_closed ~7/0/0/2 27000",
        ),
        (
            End::UpstreamBreaks,
            false,
            "chat 503 no_endpoint_available 0/0/0/0 0",
        ),
        (
            End::UpstreamBreaks,
            true,
            "chat 200 upstream_disconnected ~7/0/0/2 27000",
        ),
        (End::PolicyDeleted, true, "chat 200 - ~7/0/0/4 47000"),
    ] {
        let record = ended(&gateway, &upstream, gpu, end, is_streaming).await;
        assert_eq!(record, expected, "{end:?} {is_streaming}");
    }
    gateway.stop().await;
}

#[tokio::test]
async fn a_stopping_server_ends_requests_and_keeps_their_records() {
    let folder = tempfile::tempdir().expect("temp dir");
    let data = folder.path().join("data");
    let gateway = Gateway::start_with(|config| config.data_dir = data).await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    gateway.model("m", &[gpu]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let gate = gate();
    upstream.script(Reply::default().head(200, STREAM).send(EVENT).wait(&gate));
    upstream.script(Reply::default().wait(&gate));
    let mut streaming = chat(&bob, "m", r#","stream":true"#)
        .send()
        .await
        .expect("an answer");
    in_time("the first event", streaming.chunk())
        .await
        .expect("an event");
    let unanswered = tokio::spawn(chat(&bob, "m", "").send());
    running(&upstream, 2).await;
    let state = gateway.server.state();
    let database = database_path(&state.shared.config, state.realm);
    gateway.stop().await;
    running(&upstream, 0).await;
    streaming.chunk().await.expect_err("cut off");
    unanswered.await.expect("ends").expect_err("no answer");
    let records = rusqlite::Connection::open(database).and_then(|conn| {
        let query = "SELECT count(*) FROM usage WHERE status = 499 AND estimated";
        conn.query_row(query, [], |row| row.get::<_, i64>(0))
    });
    assert_eq!(records, Ok(2));
}

#[tokio::test]
async fn keep_alive_carries_json_and_incremental_sse_over_one_persistent_connection() {
    let gateway = Gateway::start().await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    gateway.model("m", &[gpu]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;

    let stream = TcpStream::connect(bob.tunnel.local_addr().expect("bound"))
        .await
        .expect("connects");
    let (mut sender, conn) = http1::handshake(TokioIo::new(stream))
        .await
        .expect("handshake");
    let conn = tokio::spawn(conn);

    let post = |body: &'static str| {
        Request::builder()
            .method(Method::POST)
            .uri("/v1/chat/completions")
            .header(HOST, "localhost")
            .header(CONTENT_TYPE, "application/json")
            .body(Full::new(Bytes::from_static(body.as_bytes())))
            .expect("valid request")
    };
    let json_turn = async |sender: &mut http1::SendRequest<Full<Bytes>>, expected: &'static str| {
        let len = expected.len().to_string();
        upstream.script(
            Reply::default()
                .head(200, &[("content-length", &len)])
                .send(expected),
        );
        sender.ready().await.expect("connection stays open");
        let answer = sender
            .send_request(post(r#"{"model":"m"}"#))
            .await
            .expect("json turn");
        assert_eq!(answer.status(), 200);
        let body = answer.into_body().collect().await.expect("body").to_bytes();
        assert_eq!(body.as_ref(), expected.as_bytes());
    };

    json_turn(
        &mut sender,
        r#"{"id":"turn-1","usage":{"prompt_tokens":2,"completion_tokens":3}}"#,
    )
    .await;
    json_turn(
        &mut sender,
        r#"{"id":"turn-2","usage":{"prompt_tokens":4,"completion_tokens":5}}"#,
    )
    .await;

    let gate = gate();
    let second = "data: {\"choices\":[{\"delta\":{\"content\":\"second\"}}]}\n\n";
    let done = "data: [DONE]\n\n";
    upstream.script(
        Reply::default()
            .head(200, STREAM)
            .send(EVENT)
            .wait(&gate)
            .send(second)
            .send(USAGE)
            .send(done),
    );
    sender.ready().await.expect("open before sse");
    let sse = sender
        .send_request(post(
            r#"{"model":"m","stream":true,"stream_options":{"include_usage":true}}"#,
        ))
        .await
        .expect("sse head");
    assert_eq!(sse.status(), 200);
    let mut sse_body = sse.into_body();
    let first = in_time("first sse chunk", sse_body.frame())
        .await
        .expect("frame present")
        .expect("valid frame")
        .into_data()
        .expect("data frame");
    assert_eq!(first.as_ref(), EVENT.as_bytes());
    assert_eq!(upstream.running(), 1, "chunk arrived before upstream ended");
    gate.add_permits(1);
    let mut rest = Vec::new();
    while let Some(frame) = in_time("next sse chunk", sse_body.frame()).await {
        if let Ok(data) = frame.expect("valid frame").into_data() {
            rest.extend_from_slice(&data);
        }
    }
    assert_eq!(rest, [second, USAGE, done].concat().as_bytes());

    json_turn(
        &mut sender,
        r#"{"id":"turn-4","usage":{"prompt_tokens":1,"completion_tokens":1}}"#,
    )
    .await;

    drop(sender);
    in_time("persistent connection closes", conn)
        .await
        .expect("task ends")
        .expect("clean shutdown");
    assert_eq!(gateway.usage(4).await.len(), 4);
    gateway.stop().await;
}

#[tokio::test]
async fn zstd_zip_bomb_is_rejected_promptly_and_recovers() {
    let gateway = Gateway::start_with(|config| {
        config.max_body_mib = 1.try_into().expect("above 0");
    })
    .await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    gateway.model("m", &[gpu]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;

    let sized_bomb = format!(r#"{{"model":"m","input":"{}"}}"#, "a".repeat(4 << 20));
    let chunk = Bytes::from(vec![b'a'; 64 << 10]);
    let chunks = std::iter::once(Bytes::from_static(br#"{"model":"m","input":""#))
        .chain(std::iter::repeat_n(chunk, 64))
        .chain(std::iter::once(Bytes::from_static(br#""}"#)))
        .map(Ok::<_, Infallible>);
    for (case, body) in [
        ("sized zip bomb", Body::from(sized_bomb)),
        ("chunked zip bomb", Body::wrap_stream(stream::iter(chunks))),
    ] {
        let req = bob.request(Method::POST, "/v1/chat/completions").body(body);
        assert_eq!(
            within(Duration::from_secs(5), case, refusal(req)).await,
            (413, "request_too_large".to_owned()),
            "{case}"
        );
    }
    assert!(upstream.take_seen().is_empty());

    upstream.script(ok());
    assert_eq!(
        within(
            Duration::from_secs(3),
            "valid request after bombs",
            text(chat(&bob, "m", ""))
        )
        .await,
        (200, OK.to_owned())
    );
    assert_eq!(gateway.usage(1).await.len(), 1);
    gateway.stop().await;
}

#[tokio::test]
async fn oversized_http1_headers_are_refused_with_431_and_tunnel_recovers() {
    let gateway = Gateway::start().await;
    let upstream = Upstream::start().await;
    let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    gateway.model("m", &[gpu]).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;

    // A header block under 16 KiB (e.g. an 8 KiB bearer token plus headers) still passes.
    upstream.script(ok());
    let allowed = chat(&bob, "m", "")
        .header(AUTHORIZATION, format!("Bearer {}", "k".repeat(8 << 10)))
        .header("x-pad", "p".repeat(2 << 10));
    assert_eq!(text(allowed).await, (200, OK.to_owned()));
    assert_eq!(upstream.take_seen().len(), 1);

    // Over 16 KiB (and under the 32 KiB read buffer) triggers hyper's max_header_size -> 431.
    let mut stream = TcpStream::connect(bob.tunnel.local_addr().expect("bound"))
        .await
        .expect("connects");
    let raw = format!(
        "POST /v1/chat/completions HTTP/1.1\r\nHost: localhost\r\nx-pad: {}\r\nContent-Length: 0\r\n\r\n",
        "a".repeat(17 << 10)
    );
    stream.write_all(raw.as_bytes()).await.expect("writes raw");
    let mut reply = Vec::new();
    within(
        Duration::from_secs(3),
        "431 response",
        stream.read_to_end(&mut reply),
    )
    .await
    .expect("reads response");
    let reply = String::from_utf8_lossy(&reply);
    assert!(
        reply.starts_with("HTTP/1.1 431 "),
        "expected 431 status line, got: {}",
        reply.lines().next().unwrap_or_default()
    );
    assert!(upstream.take_seen().is_empty());

    // Subsequent valid requests on the same tunnel still succeed.
    upstream.script(ok());
    assert_eq!(
        within(
            Duration::from_secs(3),
            "valid request after 431",
            text(chat(&bob, "m", ""))
        )
        .await,
        (200, OK.to_owned())
    );
    assert_eq!(gateway.usage(2).await.len(), 2);
    gateway.stop().await;
}
