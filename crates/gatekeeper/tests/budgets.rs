//! Monthly limits of policies through real tunnels: charged by requests, stored, shown and audited.

use std::time::Duration;

use budgets::{
    gateway_with_model, monthly, policy, raise_budget, refused_message, seen_at_signal, spend_once,
};
use gatekeeper::{audit::Kind, prices::Prices};
use gk_policy::{BlockSettings, Counting, Spent, Target};
use harness::{
    detail,
    gateway::{MESSAGE, STREAM, chat, max, running, settings, spawn, status, text},
    management::{call, get, next_limits, put},
    pass, refusal,
    upstream::{Reply, gate},
};
use http::Method;
use serde_json::{Value, json};

#[cfg(test)]
pub mod harness;

/// What the tests share.
#[cfg(test)]
pub mod budgets {
    use std::{
        num::NonZeroU64,
        pin::pin,
        sync::Arc,
        task::{Context, Wake},
    };

    use gatekeeper::{audit::Actor, state::AppState, store::policies};
    use gk_policy::{Limit, Policy};
    use jiff::Timestamp;
    use parking_lot::Mutex;
    use serde_json::Value;
    use uuid::Uuid;

    use super::harness::{
        Client,
        gateway::{Gateway, chat, ok, text},
        upstream::Upstream,
    };

    /// A gateway with the model `m`: 1 USD per million input tokens, 10 per million output.
    pub async fn gateway_with_model() -> (Gateway, Upstream, i64) {
        let gateway = Gateway::start().await;
        let upstream = Upstream::start().await;
        let gpu = gateway.endpoint("gpu", upstream.address, |_| {}).await;
        let model = gateway.model("m", &[gpu]).await;
        (gateway, upstream, model)
    }

    pub fn monthly(limit: u64) -> Limit<NonZeroU64> {
        Limit::Max(limit.try_into().expect("above 0"))
    }

    /// The stored policy.
    pub async fn policy(gateway: &Gateway, id: Uuid) -> Policy {
        gateway.server.write(move |t| policies::get(t, id)).await
    }

    /// Sends a chat request that the endpoint answers with one input and one output token, which
    /// cost 11 micro-USD, and waits until it is recorded as the `count`th.
    pub async fn spend_once(gateway: &Gateway, upstream: &Upstream, client: &Client, count: usize) {
        upstream.script(ok());
        let (status, body) = text(chat(client, "m", "")).await;
        assert_eq!(status, 200, "request {count}: {body}");
        gateway.usage(count).await;
    }

    /// Sets the budget of the blocks of the policy that have one.
    pub async fn raise_budget(gateway: &Gateway, id: Uuid, limit: u64) {
        let mut raised = policy(gateway, id).await;
        let limited = raised.blocks.iter_mut();
        for block in limited.filter(|block| block.settings.budget.is_some()) {
            block.settings.budget = Some(monthly(limit));
        }
        gateway
            .server
            .write(move |t| policies::update(t, Timestamp::now(), Actor::default(), raised))
            .await;
        gateway.reload().await;
    }

    /// Looks at the first limit of a user in the moment in which it is woken.
    struct Looker {
        state: Arc<AppState>,
        user: i64,
        seen: Mutex<Option<(u64, u64)>>,
    }

    impl Wake for Looker {
        fn wake(self: Arc<Self>) {
            let (live, counters) = (self.state.live.load(), &self.state.counters);
            let access = live
                .policy
                .describe(counters, self.user, Timestamp::now())
                .next()
                .expect("a model");
            let limit = &access.paths[0].monthly[0];
            *self.seen.lock() = Some((limit.limit, limit.used));
        }
    }

    /// The user's limit and its use as they were when `change` told the streams to look; `None` if it
    /// did not.
    pub async fn seen_at_signal(
        gateway: &Gateway,
        user: &str,
        change: impl Future<Output = ()>,
    ) -> Option<(u64, u64)> {
        let looker = Arc::new(Looker {
            state: Arc::clone(&gateway.state),
            user: gateway.server.user(user).await,
            seen: Mutex::default(),
        });
        let mut signal = gateway.state.limits_changed.subscribe();
        let mut signal = pin!(signal.changed());
        let waker = Arc::clone(&looker).into();
        let is_sent = signal.as_mut().poll(&mut Context::from_waker(&waker));
        assert!(is_sent.is_pending());
        change.await;
        looker.seen.lock().take()
    }

    /// The message of a request that a monthly limit refuses, which reaches no endpoint.
    pub async fn refused_message(upstream: &Upstream, client: &Client) -> String {
        upstream.take_seen();
        let (status, body) = text(chat(client, "m", "")).await;
        assert_eq!(status, 403, "{body}");
        let body: Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(body["error"]["code"], "monthly_limit_reached", "{body}");
        assert_eq!(upstream.take_seen().len(), 0, "{body}");
        body["error"]["message"].as_str().expect("text").to_owned()
    }
}

#[tokio::test]
async fn a_used_up_budget_refuses_also_after_a_restart_until_it_is_raised() {
    let (gateway, upstream, _) = gateway_with_model().await;
    let limited = settings(|s| s.budget = Some(monthly(10)));
    let user_id = gateway.server.user("alice").await;
    let user = (Target::User { user_id }, limited);
    let id = gateway.policy(vec![user, gateway.pool()], &[(0, 1)]).await;
    let alice = gateway.server.connect("alice", false).await;

    gateway.set_spent("alice", Spent::default()).await;
    spend_once(&gateway, &upstream, &alice, 1).await;
    let expected = "The monthly budget is used up. It starts again on 1 February 9000.";
    assert_eq!(refused_message(&upstream, &alice).await, expected);

    drop(alice);
    let gateway = gateway.restart().await;
    let alice = gateway.server.connect("alice", false).await;
    assert_eq!(refused_message(&upstream, &alice).await, expected);

    raise_budget(&gateway, id, 1000).await;
    spend_once(&gateway, &upstream, &alice, 2).await;
    gateway.stop().await;
}

#[tokio::test]
async fn a_free_model_spends_no_budget_and_stops_at_its_output_tokens() {
    let (gateway, upstream, model) = gateway_with_model().await;
    let free = Prices {
        input: Some(0),
        cache_read: Some(0),
        cache_write: Some(0),
        output: Some(0),
    };
    gateway.set_prices(model, free).await;
    let limited = settings(|s| {
        s.budget = Some(monthly(1));
        s.tokens_out = Some(monthly(2));
    });
    let alice = gateway.user("alice", limited).await;
    gateway.set_spent("alice", Spent::default()).await;
    for count in 1..=2 {
        spend_once(&gateway, &upstream, &alice, count).await;
    }
    let message = refused_message(&upstream, &alice).await;
    assert!(
        message.starts_with("The monthly limit of output tokens is used up."),
        "{message}"
    );
    gateway.stop().await;
}

#[tokio::test]
async fn a_stream_that_the_client_leaves_counts_its_estimate() {
    let (gateway, upstream, _) = gateway_with_model().await;
    let alice = gateway
        .user("alice", settings(|s| s.tokens_out = Some(monthly(1))))
        .await;
    gateway.set_spent("alice", Spent::default()).await;
    let event = "data: {\"choices\":[{\"delta\":{\"content\":\"12345678\"}}]}\n\n";
    let never = gate();
    upstream.script(Reply::default().head(200, STREAM).send(event).wait(&never));
    let request = chat(&alice, "m", r#","stream":true"#);
    let mut answer = request.send().await.expect("an answer");
    let first = answer.chunk().await.expect("an event");
    assert_eq!(first.as_deref(), Some(event.as_bytes()));
    drop(answer);
    let record = gateway.last_usage(1).await;
    assert!(record.starts_with("chat 499 client_closed ~"), "{record}");
    refused_message(&upstream, &alice).await;
    gateway.stop().await;
}

#[tokio::test]
async fn a_client_that_leaves_after_the_whole_text_pays_what_the_endpoint_reports() {
    let (gateway, upstream, _) = gateway_with_model().await;
    let limited = settings(|s| {
        s.budget = Some(monthly(500_000)); // what the two requests cost together
        s.concurrency = Some(max(1));
    });
    let alice = gateway.user("alice", limited).await;
    gateway.set_spent("alice", Spent::default()).await;
    let user = gateway.server.user("alice").await;
    let endpoint = {
        let live = gateway.state.live.load();
        live.catalog.by_name("m").expect("a model").routes[0]
            .endpoint
            .id
    };
    let cases = [
        (
            "/v1/responses",
            "data: {\"type\":\"response.output_text.delta\",\"delta\":\"hello\"}\n\n\
             data: {\"type\":\"response.output_text.done\",\"text\":\"hello\"}\n\n",
            "data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r\",\"usage\":\
             {\"input_tokens\":200000,\"output_tokens\":5000}}}\n\n",
        ),
        (
            "/v1/chat/completions",
            "data: {\"choices\":[{\"delta\":{\"content\":\"hello\"}}]}\n\n\
             data: {\"choices\":[{\"delta\":{},\"finish_reason\":\"stop\"}]}\n\n",
            "data: {\"choices\":[],\"usage\":\
             {\"prompt_tokens\":200000,\"completion_tokens\":5000}}\n\ndata: [DONE]\n\n",
        ),
    ];
    for (n, (path, said, usage)) in cases.into_iter().enumerate() {
        let has_left = gate();
        let reply = Reply::default().head(200, STREAM).send(said);
        upstream.script(reply.wait(&has_left).send(usage));
        let request = alice.request(Method::POST, path);
        let request = request.body(r#"{"model":"m","stream":true}"#);
        let mut answer = request.send().await.expect("an answer");
        let mut received = 0;
        while received < said.len() {
            let piece = answer.chunk().await.expect("no error");
            received += piece.expect("the whole text").len();
        }
        drop(answer);
        // Another request in between lets the gateway hear that the client left this one.
        assert_eq!(text(alice.request(Method::GET, "/v1/models")).await.0, 200);
        assert_eq!(gateway.running(endpoint, user), (1, 1), "{path}");
        has_left.add_permits(1);
        let rows = gateway.usage(n + 1).await;
        assert_eq!(gateway.running(endpoint, user), (0, 0), "{path}");
        let counted = ["tok_in", "tok_out"].map(|tokens| rows[n][tokens].as_u64());
        assert_eq!(counted, [Some(200_000), Some(5000)], "{path}");
    }
    refused_message(&upstream, &alice).await;
    gateway.stop().await;
}

#[tokio::test]
async fn a_continuation_that_is_cut_off_counts_at_least_the_stored_response_as_input() {
    let (gateway, upstream, _) = gateway_with_model().await;
    let alice = gateway.user("alice", BlockSettings::default()).await;
    let ask = |fields: &str| {
        let request = alice.request(Method::POST, "/v1/responses");
        request.body(format!(r#"{{"model":"m"{fields}}}"#))
    };
    let stored = "data: {\"type\":\"response.created\",\"response\":{\"id\":\"r1\"}}\n\n\
                  data: {\"type\":\"response.completed\",\"response\":{\"id\":\"r1\",\"usage\":\
                  {\"input_tokens\":200000,\"output_tokens\":5000}}}\n\n";
    upstream.script(Reply::default().head(200, STREAM).send(stored));
    assert_eq!(text(ask(r#","stream":true"#)).await.0, 200);

    let never = gate();
    let delta = "x".repeat(400); // 100 output tokens at 4 bytes/token
    // The second one continues a response whose tokens (including streamed output) are an estimate.
    for (n, (previous, id, expected_in, expected_out)) in
        [("r1", "r2", 205_000, 100), ("r2", "r3", 205_100, 100)]
            .into_iter()
            .enumerate()
    {
        let event = format!(
            "data: {{\"response\":{{\"id\":\"{id}\"}}}}\n\n\
             data: {{\"type\":\"response.output_text.delta\",\"delta\":\"{delta}\"}}\n\n"
        );
        upstream.script(
            Reply::default()
                .head(200, STREAM)
                .send(event.clone())
                .wait(&never),
        );
        let request = ask(&format!(
            r#","previous_response_id":"{previous}","stream":true"#
        ));
        let mut answer = request.send().await.expect("an answer");
        let mut received = 0;
        while received < event.len() {
            let piece = answer.chunk().await.expect("no error");
            received += piece.expect("both events").len();
        }
        drop(answer);
        let rows = gateway.usage(n + 2).await;
        assert_eq!(rows[n + 1]["tok_in"], expected_in, "{id} input");
        assert_eq!(rows[n + 1]["tok_out"], expected_out, "{id} output");
    }
    gateway.stop().await;
}

#[tokio::test]
async fn an_estimate_counts_text_by_its_bytes_but_not_base64_media() {
    let (gateway, upstream, _) = gateway_with_model().await;
    let alice = gateway.user("alice", BlockSettings::default()).await;
    let words = "word ".repeat(8000);
    let base64 = "QUJD".repeat(150_000);
    let png = format!("data:image/png;base64,{base64}");
    let pdf = format!("data:application/pdf;base64,{base64}");
    let message = |path, parts: Value| {
        let content = json!({"model": "m", "messages": [{"role": "user", "content": parts}]});
        (path, content)
    };
    let (chat, messages) = ("/v1/chat/completions", "/v1/messages");
    let source = |media_type| json!({"type": "base64", "media_type": media_type, "data": base64});
    let input = json!([{"role": "user", "content": [
        {"type": "input_text", "text": words}, {"type": "input_image", "image_url": png},
    ]}]);
    let cases = [
        ("text only", message(chat, json!(words))),
        (
            "chat, an image",
            message(
                chat,
                json!([
                    {"type": "text", "text": words}, {"type": "image_url", "image_url": {"url": png}},
                ]),
            ),
        ),
        (
            "chat, a file",
            message(
                chat,
                json!([
                    {"type": "text", "text": words}, {"type": "file", "file": {"file_data": pdf}},
                ]),
            ),
        ),
        (
            "responses, an image",
            ("/v1/responses", json!({"model": "m", "input": input})),
        ),
        (
            "messages, an image",
            message(
                messages,
                json!([
                    {"type": "text", "text": words}, {"type": "image", "source": source("image/png")},
                ]),
            ),
        ),
        (
            "messages, a document",
            message(
                messages,
                json!([
                    {"type": "text", "text": words},
                    {"type": "document", "source": source("application/pdf")},
                ]),
            ),
        ),
    ];
    let never = gate();
    for (n, (case, (path, body))) in cases.into_iter().enumerate() {
        upstream.script(Reply::default().wait(&never));
        let request = alice.request(Method::POST, path).body(body.to_string());
        let request = spawn(request);
        running(&upstream, 1).await;
        request.abort();
        let rows = gateway.usage(n + 1).await;
        running(&upstream, 0).await;
        let counted = rows[n]["tok_in"].as_u64().expect("a number");
        // The text, and at most some thousand tokens for what else is there.
        let text = words.len() as u64 / 4;
        assert!(
            (text..text + 10_000).contains(&counted),
            "{case}: {counted} input tokens"
        );
    }
    gateway.stop().await;
}

#[tokio::test]
async fn a_shared_group_limit_shows_the_groups_use_to_each_member() {
    let (gateway, upstream, _) = gateway_with_model().await;
    let group_id = gateway.group("team", ["alice", "bob"]).await;
    let shared = settings(|s| {
        s.counting = Counting::Shared;
        s.budget = Some(monthly(100));
        s.tokens_in = Some(monthly(7));
        s.tokens_out = Some(monthly(10));
    });
    let group = (Target::Group { group_id }, shared);
    let id = gateway.policy(vec![group, gateway.pool()], &[(0, 1)]).await;
    let blocks = policy(&gateway, id).await.blocks;
    let block = blocks
        .iter()
        .find(|block| block.settings.tokens_out.is_some())
        .expect("the group")
        .id;
    let alice = gateway.server.connect("alice", false).await;
    gateway.set_spent("alice", Spent::default()).await;
    upstream.script(status(200).send(MESSAGE));
    let request = alice.request(Method::POST, "/v1/messages");
    let answer = text(request.body(r#"{"model":"m"}"#)).await;
    assert_eq!(answer, (200, MESSAGE.to_owned()));
    let record = gateway.last_usage(1).await;
    assert_eq!(record, "messages 200 - 1/3/2/4 45300");

    let warnings = gateway.server.audit(Kind::LimitWarning).await;
    assert_eq!(warnings.len(), 1);
    assert_eq!(warnings[0].target.as_deref(), Some("team"));
    let expected = json!({"limit": "tokens_in", "source": "policy", "shared": true,
                          "amount": 7, "used": 6, "month": "9000-01"});
    assert_eq!(detail(&warnings[0]), expected);

    let row = |kind: &str, limit: u64, used: u64, state: &str| {
        json!({
            "id": format!("{block}:group:{group_id}:{kind}"), "source": "policy", "name": "team",
            "kind": kind, "shared": true, "limit": limit, "used": used, "month": "9000-01",
            "resets_at": 221_848_070_400_000_i64, "warn_percent": 80, "state": state
        })
    };
    let rows = json!([
        row("budget", 100, 45, "ok"),
        row("tokens_in", 7, 6, "warning"),
        row("tokens_out", 10, 4, "ok"),
    ]);
    drop(alice);
    let gateway = gateway.restart().await;
    for name in ["alice", "bob"] {
        let member = gateway.server.connect(name, false).await;
        assert_eq!(get(&member, "me/budgets").await, rows, "{name}");
        let followed = next_limits(&mut member.tunnel.limits()).await;
        assert_eq!(followed, rows, "{name}, as the desktop app is told");
    }
    gateway.stop().await;
}

#[tokio::test]
async fn a_member_is_told_when_another_one_brings_their_shared_limit_to_its_level_or_end() {
    let (gateway, upstream, _) = gateway_with_model().await;
    let group_id = gateway.group("team", ["alice", "bob"]).await;
    let shared = settings(|s| {
        s.counting = Counting::Shared;
        s.budget = Some(monthly(40));
    });
    let group = (Target::Group { group_id }, shared);
    let id = gateway.policy(vec![group, gateway.pool()], &[(0, 1)]).await;
    let alice = gateway.server.connect("alice", false).await;
    let bob = gateway.server.connect("bob", false).await;
    gateway.set_spent("alice", Spent::default()).await;
    let admin = gateway.server.connect("alice", true).await;
    put(&admin, "admin/settings", &json!({"warn_percent": 50})).await;
    let mut limits = bob.tunnel.limits();
    let mut told = async || {
        let limits = next_limits(&mut limits).await;
        ["limit", "used", "state"].map(|field| limits[0][field].clone())
    };

    assert_eq!(told().await, [json!(40), json!(0), json!("ok")]);
    for (count, state) in [
        (1, None),
        (2, Some("warning")),
        (3, None),
        (4, Some("used_up")),
    ] {
        let spend = spend_once(&gateway, &upstream, &alice, count);
        let seen = seen_at_signal(&gateway, "bob", spend).await;
        let used = 11 * u64::try_from(count).expect("small");
        assert_eq!(seen, state.map(|_| (40_000, used * 1000)), "{count}");
        if state.is_some() {
            assert_eq!(told().await, [json!(40), json!(used), json!(state)]);
        }
    }
    let raise = raise_budget(&gateway, id, 100);
    let seen = seen_at_signal(&gateway, "bob", raise).await;
    assert_eq!(seen, Some((100_000, 44_000)));
    // The client's third pause on this stream, of up to 4 s.
    pass(Duration::from_secs(4)).await;
    assert_eq!(told().await, [json!(100), json!(44), json!("ok")]);
    // With the stream still open.
    gateway.stop().await;
}

#[tokio::test]
async fn each_limit_is_audited_once_at_its_warning_level_and_once_used_up() {
    let (gateway, upstream, _) = gateway_with_model().await;
    let alice = gateway
        .user("alice", settings(|s| s.budget = Some(monthly(40))))
        .await;
    gateway.set_spent("alice", Spent::default()).await;
    let admin = gateway.server.connect("alice", true).await;
    put(&admin, "admin/settings", &json!({"warn_percent": 50})).await;
    for count in 1..=4 {
        spend_once(&gateway, &upstream, &alice, count).await;
    }
    for _ in 0..2 {
        let answer = refusal(chat(&alice, "m", "")).await;
        assert_eq!(answer, (403, "monthly_limit_reached".to_owned()));
    }

    for (kind, used) in [(Kind::LimitWarning, 22), (Kind::LimitUsedUp, 44)] {
        let entries = gateway.server.audit(kind).await;
        assert_eq!(entries.len(), 1, "{kind:?}");
        let entry = &entries[0];
        assert_eq!(entry.severity, "warning", "{kind:?}");
        assert_eq!(entry.username.as_deref(), Some("alice"), "{kind:?}");
        assert_eq!(entry.target.as_deref(), Some("alice"), "{kind:?}");
        let expected = json!({"limit": "budget", "source": "policy", "shared": false,
                              "amount": 40, "used": used, "month": "9000-01"});
        assert_eq!(detail(entry), expected, "{kind:?}");
    }
    let budgets = get(&alice, "me/budgets").await;
    assert_eq!(budgets[0]["state"], "used_up", "{budgets}");
    assert_eq!(budgets[0]["warn_percent"], 50, "{budgets}");
    gateway.stop().await;
}

#[tokio::test]
async fn the_access_review_and_the_skill_name_the_monthly_limits() {
    let (gateway, _upstream, _) = gateway_with_model().await;
    let limited = settings(|s| {
        s.budget = Some(monthly(12_500_000));
        s.tokens_in = Some(monthly(1000));
        s.tokens_out = Some(monthly(2000));
    });
    let alice = gateway.user("alice", limited).await;
    let admin = gateway.server.connect("alice", true).await;

    let review = get(&admin, "admin/access-review").await;
    let model = &review["users"][0]["models"][0];
    let shown = ["budget", "tokens_in", "tokens_out"].map(|field| &model[field]);
    assert_eq!(shown, [12_500_000, 1000, 2000], "{model}");
    let (_, csv) = call(&admin, Method::GET, "admin/access-review.csv", None).await;
    let csv = csv.as_str().expect("text");
    let header = csv.lines().next().expect("a header");
    assert!(
        header.contains(",concurrency,budget,tokens_in,tokens_out,windows,"),
        "{header}"
    );
    assert!(
        csv.contains(",unlimited,unlimited,12500000,1000,2000,always,"),
        "{csv}"
    );
    let request = alice.request(Method::GET, "/gatekeeper/skill.md");
    let (status, skill) = text(request).await;
    assert_eq!(status, 200, "{skill}");
    let limits = "| 12.5 USD per month, 1000 input tokens per month, \
                  2000 output tokens per month |";
    assert!(skill.contains(limits), "{skill}");
    gateway.stop().await;
}
