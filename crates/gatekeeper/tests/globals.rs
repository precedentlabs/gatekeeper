//! Global providers through real tunnels: a service admin assigns them, the admins of the tenants
//! see what is theirs of them, and requests to their models are served and counted.

use std::time::Duration;

use gatekeeper::{
    audit::{Actor, Kind},
    store::{assignments, tenants::TenantUpdate},
};
use gk_policy::{Counted, Monthly};
use harness::{
    Client, Server, audit, detail,
    gateway::{self, Gateway, STREAM, chat, listed, ok, ok_after, running, spawn, status, text},
    globals::{
        Setup, ZONE, assigned, assignments, grant, own_model, provider_named, terms, unpriced,
    },
    holding,
    management::{call, delete, fixture, get, next_limits, post, put, refused},
    pass, refusal, until,
    upstream::{Reply, Upstream, gate},
    within, write,
};
use http::Method;
use jiff::{Timestamp, ToSpan as _, civil::Date};
use serde_json::{Value, json};
use setup::{full_access, limit_budget, policy, shown, summary, without_ids};
use tokio::time::Instant;

#[cfg(test)]
pub mod harness;

#[cfg(test)]
pub mod setup {
    use std::time::Duration;

    use gk_policy::{BlockSettings, Limit, Target};
    use serde_json::{Value, json};

    use http::Method;

    use super::harness::{
        Client,
        gateway::{self, chat, text},
        globals::{assigned, grant_with},
        management::{get, post, put},
        upstream::{Reply, Upstream, gate},
        within,
    };

    pub const SECOND: Duration = Duration::from_secs(1);
    pub async fn shown(admin: &Client) -> Vec<String> {
        summary(&assigned(admin).await)
    }

    /// `<name> <health>` of each provider, then `<name> <price of the input>` of each of its models;
    /// with a `-` in front of what is not assigned.
    pub fn summary(providers: &Value) -> Vec<String> {
        let sign = |of: &Value| if of["assigned"] == true { "" } else { "-" };
        let text = |of: &Value, field: &str| of[field].as_str().expect("text").to_owned();
        let mut shown = Vec::new();
        for provider in providers.as_array().expect("providers") {
            let (name, health) = (text(provider, "name"), text(provider, "health"));
            shown.push(format!("{}{name} {health}", sign(provider)));
            for model in provider["models"].as_array().expect("models") {
                let name = text(model, "public_name");
                shown.push(format!("{}{name} {}", sign(model), model["price_in"]));
            }
        }
        shown
    }

    /// Stores a policy: the user may use the provider and its model.
    pub async fn full_access(admin: &Client, user_id: i64, provider: &Value) -> Value {
        let id = |value: &Value| value["id"].as_i64().expect("an id");
        let targets = [
            Target::User { user_id },
            Target::Provider {
                provider_id: id(provider),
            },
            Target::Model {
                model_id: id(&provider["models"][1]),
            },
        ];
        let blocks = targets.map(|target| {
            let settings = BlockSettings {
                all_models: matches!(target, Target::Provider { .. }),
                ..BlockSettings::default()
            };
            (target, settings)
        });
        let policy = gateway::policy(blocks.into(), &[(0, 1), (1, 2)]);
        post(admin, "admin/policies", &json!(policy)).await
    }

    /// Stores a policy: the user may spend 1 USD a month on the first assigned provider.
    pub async fn limit_budget(admin: &Client, user_id: i64) {
        let provider_id = assigned(admin).await[0]["id"].take();
        let budget = Limit::Max(1_000_000.try_into().expect("above 0"));
        let user = gateway::settings(|s| s.budget = Some(budget));
        grant_with(admin, user_id, user, &provider_id).await;
    }

    /// The only policy, after it was saved again as it is.
    pub async fn policy(admin: &Client) -> Value {
        let mut policy = get(admin, "admin/policies").await[0].take();
        let path = format!("admin/policies/{}", policy["id"].as_str().expect("an id"));
        let saved = put(admin, &path, &policy).await;
        policy["version"] = saved["version"].clone();
        assert_eq!(saved, policy);
        saved
    }

    pub fn without_ids(mut list: Value) -> Value {
        for item in list.as_array_mut().expect("a list") {
            item.as_object_mut().expect("an object").remove("id");
        }
        list
    }

    /// Several choices can each have an error, and usage of a partial answer is still charged.
    pub async fn check_two_choice_errors(
        bob: &Client,
        upstream: &Upstream,
        error: &Value,
        secret: &str,
        own: &str,
    ) {
        let second_error = json!({"type": "server_error", "code": 500, "message": secret});
        let two_choices = json!({
            "id": "gen-2",
            "choices": [
                {"index": 0, "finish_reason": "error", "error": error, "message": {"role": "assistant", "content": "a"}},
                {"index": 1, "finish_reason": "error", "error": second_error, "message": {"role": "assistant", "content": "b"}},
            ],
            "usage": {"prompt_tokens": 5, "completion_tokens": 4},
        });
        upstream.script(
            Reply::default()
                .head(200, &[])
                .send(two_choices.to_string()),
        );
        let (status, answer) = text(chat(bob, "mini", "")).await;
        assert_eq!(status, 200, "two choices");
        assert!(!answer.contains(secret), "two choices leaked: {answer}");
        let mut told: Value = serde_json::from_str(&answer).expect("JSON");
        let mut expected = two_choices;
        for (n, code) in [(0, 429), (1, 500)] {
            let place = format!("/choices/{n}/error");
            let [told_error, _] = [&mut told, &mut expected]
                .map(|value| value.pointer_mut(&place).expect("an error").take());
            assert_eq!(told_error["code"], code, "choice {n}");
            assert_eq!(told_error["message"], own, "choice {n}");
        }
        assert_eq!(told, expected, "two choices: what is not the error stays");
    }

    /// Answers above the 1 MiB hold bound pass (chunked chat, and embeddings without waiting).
    pub async fn check_large_answers_pass(bob: &Client, upstream: &Upstream, large: &str) {
        let big_chat = json!({
            "id": "gen-big",
            "choices": [{"index": 0, "message": {"role": "assistant", "content": large}}],
            "usage": {"prompt_tokens": 7, "completion_tokens": 6},
        })
        .to_string();
        let (head, tail) = big_chat.split_at(100);
        upstream.script(
            Reply::default()
                .head(200, &[])
                .send(head.to_owned())
                .send(tail.to_owned()),
        );
        let passed = text(chat(bob, "mini", "")).await;
        assert_eq!(passed, (200, big_chat), "chunked chat above bound");

        let embedding = format!(
            r#"{{"object":"list","data":[{{"object":"embedding","index":0,"embedding":[{}0]}}],"usage":{{"prompt_tokens":11,"total_tokens":11}}}}"#,
            "0.125,".repeat(200_000)
        );
        assert!(embedding.len() > 1 << 20);
        let length = embedding.len().to_string();
        let (first, rest) = embedding.split_at(64);
        let hold = gate();
        upstream.script(
            Reply::default()
                .head(200, &[("content-length", &length)])
                .send(first.to_owned())
                .wait(&hold)
                .send(rest.to_owned()),
        );
        let body = json!({"model": "mini", "input": "hi"}).to_string();
        let mut response = bob
            .request(Method::POST, "/v1/embeddings")
            .body(body)
            .send()
            .await
            .expect("embeddings answer");
        assert_eq!(response.status(), 200);
        let arrived = within(
            Duration::from_secs(5),
            "first chunk of large embeddings",
            response.chunk(),
        )
        .await
        .expect("chunk")
        .expect("bytes");
        assert_eq!(arrived.as_ref(), first.as_bytes());
        hold.add_permits(1);
        let mut whole = arrived.to_vec();
        while let Some(chunk) = response.chunk().await.expect("chunk") {
            whole.extend_from_slice(&chunk);
        }
        assert_eq!(whole, embedding.as_bytes(), "embeddings body");
    }

    /// Leading keep-alive lines pass at once, and unlimited operations (`count_tokens`) still lose
    /// upstream error text in 200 answers.
    pub async fn check_keepalive_and_count_tokens(
        bob: &Client,
        upstream: &Upstream,
        error: &Value,
        secret: &str,
        own: &str,
    ) {
        let hold = gate();
        let keepalive_error = json!({"id": "gen-ka", "error": error}).to_string();
        upstream.script(
            Reply::default()
                .head(200, &[])
                .send("\n\n")
                .wait(&hold)
                .send(keepalive_error),
        );
        let mut response = chat(bob, "mini", "").send().await.expect("an answer");
        assert_eq!(response.status(), 200);
        let first = within(Duration::from_secs(5), "keep-alive lines", response.chunk())
            .await
            .expect("chunk")
            .expect("bytes");
        assert_eq!(first.as_ref(), b"\n\n");
        hold.add_permits(1);
        let mut whole = first.to_vec();
        while let Some(chunk) = response.chunk().await.expect("chunk") {
            whole.extend_from_slice(&chunk);
        }
        let body = String::from_utf8(whole).expect("UTF-8");
        assert!(!body.contains(secret), "keep-alive answer leaked: {body}");
        let told: Value = serde_json::from_str(&body).expect("JSON");
        assert_eq!(told["error"]["message"], own);

        let count_error =
            json!({"type": "error", "error": {"type": "overloaded_error", "message": secret}});
        upstream.script(
            Reply::default()
                .head(200, &[])
                .send(count_error.to_string()),
        );
        let request = bob
            .request(Method::POST, "/v1/messages/count_tokens")
            .body(r#"{"model":"mini"}"#);
        let (status, answer) = text(request).await;
        assert_eq!(status, 200, "count_tokens");
        assert!(!answer.contains(secret), "count_tokens leaked: {answer}");
        let told: Value = serde_json::from_str(&answer).expect("JSON");
        assert_eq!(
            told,
            json!({"type": "error", "error": {"type": "overloaded_error", "message": own}})
        );
    }
}

#[tokio::test]
async fn a_tenant_sees_what_is_assigned_to_it_and_keeps_its_policies_without() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        upstream,
        endpoint,
        anna,
        alice,
        bert,
        mini,
        ..
    } = &setup;
    let openai = format!("{}/{}", assignments("a"), gateway.provider);
    let answer = put(anna, &openai, &terms(&json!("all"))).await;
    let mut expected = terms(&json!("all"));
    expected["tenant"] = "a".into();
    expected["provider_id"] = gateway.provider.into();
    expected["provider"] = "openai".into();
    expected["monthly"] = json!([]);
    assert_eq!(answer, expected);
    assert_eq!(get(anna, &assignments("a")).await, json!([expected]));
    assert_eq!(get(anna, &assignments("b")).await, json!([]));
    let all = ["openai healthy", "mini 1000000", "large 1000000"];
    assert_eq!(shown(alice).await, all);
    let providers = assigned(alice).await;
    let user = get(alice, "me").await["user_id"].as_i64().expect("an id");
    let access = full_access(alice, user, &providers[0]).await;

    put(anna, &openai, &terms(&json!([mini]))).await;
    let chosen = ["openai healthy", "mini 1000000", "-large 1000000"];
    assert_eq!(shown(alice).await, chosen);
    assert_eq!(policy(alice).await["blocks"], access["blocks"]);
    delete(anna, &openai).await;
    let none = ["-openai unhealthy", "-mini 1000000", "-large 1000000"];
    assert_eq!(shown(alice).await, none);
    assert_eq!(assigned(alice).await[0]["models"][0]["apis"], json!([]));
    assert_eq!(policy(alice).await["blocks"], access["blocks"]);

    // Its own ids stay the same, or the policy would mean something else.
    put(anna, &openai, &terms(&json!("all"))).await;
    assert_eq!(assigned(alice).await, providers);
    assert_eq!(assigned(bert).await, json!([]));

    let unhealthy = ["openai unhealthy", "mini 1000000", "large 1000000"];
    for (works, expected) in [(false, unhealthy), (true, all)] {
        for _ in 0..3 {
            let balancer = &gateway.state.balancer;
            balancer.report(*endpoint, works, Instant::now());
        }
        assert_eq!(shown(alice).await, expected, "the endpoint works: {works}");
    }
    let address = upstream.address;
    gateway.disable("rack-7", address, *endpoint).await;
    assert_eq!(shown(alice).await, unhealthy);
    assert_eq!(assigned(alice).await[0]["models"][0]["apis"], json!([]));
    setup.gateway.stop().await;
}

#[tokio::test]
async fn a_change_of_the_service_is_in_every_tenant_when_it_is_answered() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        anna,
        alice,
        mini,
        large,
        ..
    } = &setup;
    let provider = gateway.provider;
    for slug in ["a", "b"] {
        setup.assign(slug, json!({})).await;
    }
    let all = |provider: &str, models: [&str; 2]| {
        let models = models.map(str::to_owned);
        [vec![provider.to_owned()], models.to_vec()].concat()
    };
    // The admin pages of a suspended tenant stay open to service admins.
    let suspended = json!({"suspended": true});
    put(anna, "service/tenants/b/suspended", &suspended).await;
    let of_b = async || get(anna, "service/tenants/b/admin/assigned-providers").await;
    let both = async |case: &str, expected: Vec<String>| {
        assert_eq!(shown(alice).await, expected, "{case}");
        assert_eq!(summary(&of_b().await), expected, "{case}, suspended");
    };

    let mut models = get(anna, "service/models").await;
    let mut model = models[0].take();
    model["public_name"] = "tiny".into();
    model["display_name"] = "Tiny".into();
    put(anna, &format!("service/models/{mini}"), &model).await;
    both(
        "model",
        all("openai healthy", ["tiny 1000000", "large 1000000"]),
    )
    .await;
    assert_eq!(of_b().await[0]["models"][0]["display_name"], "Tiny");

    let price = json!({
        "model_id": mini, "price_in": 7, "price_cache_read": 0, "price_cache_write": 0,
        "price_out": 9,
    });
    put(anna, "service/prices", &json!([price])).await;
    both("price", all("openai healthy", ["tiny 7", "large 1000000"])).await;

    let named = provider_named("azure");
    put(anna, &format!("service/providers/{provider}"), &named).await;
    both(
        "provider",
        all("azure healthy", ["tiny 7", "large 1000000"]),
    )
    .await;

    model["published"] = false.into();
    put(anna, &format!("service/models/{mini}"), &model).await;
    both(
        "unpublished",
        all("azure healthy", ["-tiny 7", "large 1000000"]),
    )
    .await;

    delete(anna, &format!("service/models/{large}")).await;
    both(
        "model deleted",
        all("azure unhealthy", ["-tiny 7", "-large 1000000"]),
    )
    .await;

    delete(anna, &format!("service/providers/{provider}")).await;
    both(
        "deleted",
        all("-azure unhealthy", ["-tiny 7", "-large 1000000"]),
    )
    .await;
    assert_eq!(get(anna, &assignments("a")).await, json!([]));
    setup.gateway.stop().await;
}

#[tokio::test]
async fn a_tenant_admin_cannot_change_a_global_provider_or_model() {
    let setup = Setup::start().await;
    let alice = &setup.alice;
    setup.assign("a", json!({})).await;
    let before = assigned(alice).await;
    let (provider, model) = (&before[0]["id"], &before[0]["models"][0]["id"]);
    let user = &get(alice, "me").await["user_id"];

    let named = provider_named("own");
    let with_tokens = json!({"name": "x", "per_user_token": true, "tokens_on_new_host": "keep"});
    let changed = unpriced("own", 1, true);
    let mut of_mirror = changed.clone();
    of_mirror["provider_id"] = provider.clone();
    let endpoint = json!({
        "provider_id": provider, "name": "gpu", "kind": "vllm", "base_url": "http://own/v1",
        "auth_style": "none", "apis": ["chat"], "priority": 0, "weight": 1, "max_running": null,
        "enabled": true,
    });
    let (provider_path, model_path) = (
        format!("admin/providers/{provider}"),
        format!("admin/models/{model}"),
    );
    let token = format!("admin/users/{user}/tokens/{provider}");
    for (method, path, body) in [
        (Method::PUT, &*provider_path, &named),
        (Method::PUT, &provider_path, &with_tokens),
        (Method::DELETE, &provider_path, &Value::Null),
        (Method::PUT, &model_path, &changed),
        (Method::DELETE, &model_path, &Value::Null),
        (Method::POST, "admin/models", &of_mirror),
        (Method::POST, "admin/endpoints", &endpoint),
        (Method::PUT, &token, &json!({"token": "sk"})),
    ] {
        let answer = refused(alice, method.clone(), path, &body.to_string()).await;
        assert_eq!(
            answer,
            (404, "not_found".to_owned()),
            "{method} {path}: {body}"
        );
    }
    let price = json!([{
        "model_id": model, "price_in": 1, "price_cache_read": 1, "price_cache_write": 1,
        "price_out": 1,
    }]);
    let answer = refused(alice, Method::PUT, "admin/prices", &price.to_string()).await;
    assert_eq!(answer, (400, "invalid_price".to_owned()));
    assert_eq!(assigned(alice).await, before);

    // An own model of the same name wins once it is published.
    let own = post(alice, "admin/providers", &named).await["id"].as_i64();
    let own = own.expect("an id");
    let mut same_name = unpriced("mini", own, false);
    let id = post(alice, "admin/models", &same_name).await["id"].take();
    assert_eq!(assigned(alice).await, before);
    same_name["published"] = true.into();
    put(alice, &format!("admin/models/{id}"), &same_name).await;
    let mut hidden = before;
    hidden[0]["models"][0]["hidden_by_own"] = true.into();
    assert_eq!(assigned(alice).await, hidden);
    // Nor are they in the lists of what is its own.
    for (path, field, name) in [
        ("admin/providers", "name", "own"),
        ("admin/models", "public_name", "mini"),
    ] {
        let list = get(alice, path).await;
        let names: Vec<_> = list.as_array().expect("a list").iter().collect();
        assert_eq!(names.len(), 1, "{path}: {list}");
        assert_eq!(names[0][field], name, "{path}");
    }
    setup.gateway.stop().await;
}

#[tokio::test]
async fn both_admins_see_the_limits_and_only_one_the_terms_and_endpoints() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        upstream,
        anna,
        alice,
        ..
    } = &setup;
    // So that the ids of the tenant are not those of the service.
    let own = provider_named("own");
    post(alice, "admin/providers", &own).await;
    let mut golden = fixture("assignments")[0].take();
    golden["tenant"] = "a".into();
    let path = format!("{}/{}", assignments("a"), gateway.provider);
    put(anna, &path, &golden).await;
    let month = get(anna, &assignments("a")).await[0]["monthly"][0]["month"].take();
    let month = month.as_str().expect("a month");
    let first: Date = format!("{month}-01").parse().expect("a date");
    let next = (first + 1.month()).in_tz(ZONE).expect("a time");
    let spent = Monthly {
        budget: 103_141_620_000,
        tokens_in: 0,
        tokens_out: 5_000_412,
    };
    let of = Counted::Assigned {
        provider: gateway.provider,
    };
    let counted = month.parse().expect("a month");
    gateway.server.state().counters.restore(of, counted, spent);

    let of_service = get(anna, &assignments("a")).await;
    for limit in golden["monthly"].as_array_mut().expect("limits") {
        limit["month"] = month.into();
        limit["resets_at"] = next.timestamp().as_millisecond().into();
    }
    assert_eq!(of_service, json!([golden]));

    let mut expected = fixture("assigned_providers")[0].take();
    expected["monthly"] = golden["monthly"].take();
    for (n, id) in ["assignment:2:budget", "assignment:2:tokens_out"]
        .into_iter()
        .enumerate()
    {
        expected["monthly"][n]["id"] = id.into();
    }
    // No request has been counted.
    for limit in ["rpm", "concurrency"] {
        expected[limit]["used"] = 0.into();
    }
    let answer = assigned(alice).await;
    assert_eq!(answer[0]["id"], 2);
    let text = answer.to_string();
    let address = upstream.address.port().to_string();
    for secret in [
        &*address,
        "127.0.0.1",
        "sk-own",
        "rack-7",
        "up/",
        "class",
        "high",
        "running",
        "waiting",
        "weight",
        "tenant",
    ] {
        assert!(!text.contains(secret), "{secret}: {text}");
    }
    let mut model = expected["models"][0].take();
    for (field, value) in [
        ("public_name", json!("mini")),
        ("display_name", json!("mini (shown)")),
        ("description", json!("About mini.")),
        ("apis", json!(["chat"])),
        ("price_in", json!(1_000_000)),
        ("price_cache_read", json!(100_000)),
        ("price_cache_write", json!(2_000_000)),
        ("price_out", json!(10_000_000)),
    ] {
        model[field] = value;
    }
    let mut answer = without_ids(answer);
    let models = without_ids(answer[0]["models"].take());
    expected["models"] = Value::Null;
    assert_eq!(answer, without_ids(json!([expected])));
    assert_eq!(models[0], without_ids(json!([model]))[0]);
    setup.gateway.stop().await;
}

#[tokio::test]
async fn an_assignment_that_is_not_valid_changes_nothing_and_every_change_is_audited() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        anna,
        mini,
        large,
        ..
    } = &setup;
    let other = provider_named("other");
    let other = post(anna, "service/providers", &other).await["id"].as_i64();
    let foreign = unpriced("foreign", other.expect("an id"), false);
    let foreign = &post(anna, "service/models", &foreign).await["id"];
    let provider = gateway.provider;
    let openai = format!("{}/{provider}", assignments("b"));
    let service = gateway.state.as_ref();
    let entries = async || {
        let entries = audit(service, Kind::AdminChanged).await.into_iter();
        let entries = entries.filter(|entry| detail(entry)["object"] == "assignment");
        entries.collect::<Vec<_>>()
    };

    let first = terms(&json!([mini]));
    put(anna, &openai, &first).await;
    let before = get(anna, &assignments("b")).await;
    for (field, value) in [
        ("models", json!([mini, foreign])),
        ("models", json!([99])),
        ("models", json!("some")),
        ("rpm", json!(0)),
        ("rpm", Value::Null),
        ("budget", json!(u64::MAX)),
        ("class", json!("best")),
        ("warn_percent", json!(0)),
        ("warn_percent", json!(100)),
    ] {
        let mut wrong = first.clone();
        wrong[field] = value.clone();
        let answer = refused(anna, Method::PUT, &openai, &wrong.to_string()).await;
        assert_eq!(
            answer,
            (400, "invalid_request".to_owned()),
            "{field}: {value}"
        );
    }
    let unassigned = format!("{}/{provider}", assignments("a"));
    let (ghost, unknown) = (
        format!("{}/{provider}", assignments("ghost")),
        format!("{}/99", assignments("b")),
    );
    for (method, path) in [
        (Method::GET, &*assignments("ghost")),
        (Method::PUT, &ghost),
        (Method::DELETE, &ghost),
        (Method::PUT, &unknown),
        (Method::DELETE, &unknown),
        (Method::DELETE, &unassigned),
    ] {
        let answer = refused(anna, method.clone(), path, &first.to_string()).await;
        assert_eq!(answer, (404, "not_found".to_owned()), "{method} {path}");
    }
    assert_eq!(get(anna, &assignments("b")).await, before);
    assert_eq!(entries().await.len(), 1);

    let mut second = terms(&json!([large, mini]));
    second["rpm"] = 5.into();
    put(anna, &openai, &second).await;
    put(anna, &openai, &second).await;
    delete(anna, &openai).await;
    let entries = entries().await;
    for entry in &entries {
        assert_eq!(entry.target.as_deref(), Some("b/openai"));
        assert_eq!(entry.username.as_deref(), Some("service/anna"));
    }
    let names = |mut terms: Value, names: &[&str]| {
        terms["models"] = names.into();
        terms
    };
    let details: Vec<_> = entries.iter().map(detail).collect();
    let changed = |old, new| json!({"object": "assignment", "old": old, "new": new});
    assert_eq!(
        details,
        [
            changed(Value::Null, names(first, &["mini"])),
            changed(
                json!({"models": ["mini"], "rpm": "unlimited"}),
                json!({"models": ["mini", "large"], "rpm": 5}),
            ),
            changed(names(second, &["mini", "large"]), Value::Null),
        ]
    );

    // They go with the tenant.
    put(anna, &openai, &terms(&json!([mini]))).await;
    let suspended = json!({"suspended": true});
    put(anna, "service/tenants/b/suspended", &suspended).await;
    delete(anna, "service/tenants/b").await;
    let left = write(service, |t| {
        let count = "SELECT (SELECT count(*) FROM assignment) + \
                     (SELECT count(*) FROM assignment_model)";
        Ok(t.query_row(count, [], |row| row.get::<_, i64>(0))?)
    });
    assert_eq!(left.await, 0);
    setup.gateway.stop().await;
}

#[tokio::test]
async fn only_a_global_model_needs_all_four_prices_to_be_published() {
    let server = Server::start().await;
    let anna = server.connect("service/anna", true).await;
    let alice = server.connect("a/alice", true).await;
    let named = provider_named("p");
    let answers = [(409, Some("prices_missing")), (200, None)];
    for (client, base, is_of_service) in [(&anna, "service", true), (&alice, "admin", false)] {
        let provider = post(client, &format!("{base}/providers"), &named).await;
        let provider = provider["id"].as_i64().expect("an id");
        let try_to = async |method: Method, path: &str, body: &Value, is_priced: bool| {
            let path = format!("{base}/{path}");
            let (status, answer) = call(client, method, &path, Some(&body.to_string())).await;
            let code = answer["error"]["code"].as_str();
            let expected = answers[usize::from(is_priced || !is_of_service)];
            assert_eq!((status, code), expected, "{path}: {body}");
        };
        let new = unpriced("new", provider, true);
        try_to(Method::POST, "models", &new, false).await;
        let mut model = unpriced("m", provider, false);
        let id = post(client, &format!("{base}/models"), &model).await["id"].take();
        let mut price = json!([{
            "model_id": id, "price_in": 1, "price_cache_read": 0, "price_cache_write": null,
            "price_out": 2,
        }]);
        try_to(Method::PUT, "prices", &price, true).await;
        model["published"] = true.into();
        let path = format!("models/{id}");
        try_to(Method::PUT, &path, &model, false).await;
        price[0]["price_cache_write"] = 0.into();
        try_to(Method::PUT, "prices", &price, true).await;
        try_to(Method::PUT, &path, &model, true).await;
        price[0]["price_cache_read"] = Value::Null;
        try_to(Method::PUT, "prices", &price, false).await;
    }
    server.stop().await;
}

#[tokio::test]
async fn a_tenant_that_has_missed_a_change_catches_up() {
    let setup = Setup::start().await;
    let all = ["openai healthy", "mini 1000000", "large 1000000"];
    let Setup {
        gateway,
        b,
        anna,
        alice,
        bert,
        ..
    } = &setup;
    let provider = gateway.provider;

    // The writer of b is busy: neither the service nor a waits for it long.
    let writer = holding(b);
    for slug in ["b", "a"] {
        let path = format!("{}/{provider}", assignments(slug));
        let terms = terms(&json!("all"));
        let assigned = put(anna, &path, &terms);
        within(5 * setup::SECOND, "the answer", assigned).await;
    }
    assert_eq!(shown(alice).await, all);
    assert_eq!(assigned(bert).await, json!([]));
    drop(writer);
    b.reload().await.expect("reloads");
    assert_eq!(shown(bert).await, all);

    // The first name waits for the writer of b, the second one is what b has.
    let writer = holding(b);
    for name in ["azure", "openai"] {
        let named = provider_named(name);
        put(anna, &format!("service/providers/{provider}"), &named).await;
    }
    drop(writer);
    write(b, |_| Ok(())).await; // runs behind what was waiting
    assert_eq!(shown(bert).await, all, "no older name comes back");

    // The server stops between the two databases.
    let gateway = *setup.gateway;
    let new = Gateway::in_realm(gateway.server, gateway.state, "mistral").await;
    let provider = new.provider;
    let unlimited = serde_json::from_value(terms(&json!("all"))).expect("terms");
    write(&new.state, move |t| {
        let (now, actor) = (Timestamp::now(), Actor::default());
        assignments::put(t, now, actor, ("a", provider), &unlimited)
    })
    .await;
    let Gateway { server, state, .. } = new;
    drop(state);
    let restarted = server.restart(|_| ()).await;
    let alice = restarted.connect("a/alice", true).await;
    let after = [&all[..], &["mistral unhealthy"]].concat();
    assert_eq!(shown(&alice).await, after);
    restarted.stop().await;
}

#[tokio::test]
async fn a_global_model_is_served_from_a_private_address_and_shows_nothing_of_its_endpoint() {
    let setup = Setup::start().await;
    let Setup {
        upstream,
        anna,
        bert,
        b,
        ..
    } = &setup;
    let public_only = json!(TenantUpdate::new("b", true));
    put(anna, "service/tenants/b", &public_only).await;
    setup.assign("b", json!({})).await;
    let bob = setup.bob("b", bert).await;
    assert_eq!(listed(&bob).await, ["large", "mini"]);

    let head = [
        ("x-ratelimit-remaining-tokens", "7"),
        ("anthropic-ratelimit-requests-limit", "7"),
        ("request-id", "r"),
    ];
    upstream.script(Reply::default().head(200, &head).send(gateway::OK));
    let answer = chat(&bob, "mini", "").send().await.expect("an answer");
    assert_eq!(answer.status(), 200);
    let headers = answer.headers().clone();
    assert_eq!(headers["request-id"], "r");
    let limit = headers.keys().find(|name| name.as_str().contains("limit"));
    assert_eq!(limit, None);
    let mut told = vec![
        format!("{headers:?}"),
        answer.text().await.expect("a complete body"),
    ];
    let seen = upstream.take_seen();
    assert_eq!(seen[0].headers["authorization"], "Bearer sk-own");
    assert_eq!(&seen[0].body[..], br#"{"model":"up/mini"}"#);

    for _ in 0..2 {
        upstream.script(status(503));
    }
    let (failed, body) = text(chat(&bob, "mini", "")).await;
    assert_eq!(failed, 503, "{body}");
    told.push(body);
    let rows = gateway::usage(b, 2).await;
    assert_eq!(gateway::row(&rows[0]), "chat 200 - 1/0/0/1 11000");
    let model = &assigned(bert).await[0]["models"][0]["id"];
    for row in &rows {
        for (field, expected) in [
            ("global", &json!(true)),
            ("provider_name", &json!("openai")),
            ("model_id", model),
            ("endpoint_id", &Value::Null),
            ("endpoint_name", &Value::Null),
        ] {
            assert_eq!(&row[field], expected, "{field}");
        }
        told.push(row.to_string());
    }
    let log = write(b, |t| {
        let all = "SELECT group_concat(coalesce(target, '') || detail) FROM audit_event";
        Ok(t.query_row(all, [], |row| row.get::<_, String>(0))?)
    });
    told.push(log.await);
    let port = format!(":{}", upstream.address.port());
    for text in told {
        for secret in ["rack-7", &port, "sk-own"] {
            assert!(!text.contains(secret), "{secret}: {text}");
        }
    }

    // An own model of the same name gets the requests, but not at such an address.
    let user_id = get(&bob, "me").await["user_id"].as_i64().expect("an id");
    let [own, _] = own_model(bert, "mini", upstream).await;
    grant(bert, user_id, &own).await;
    upstream.take_seen();
    let answer = refusal(chat(&bob, "mini", "")).await;
    assert_eq!(answer, (503, "no_endpoint_available".to_owned()));
    assert_eq!(upstream.take_seen().len(), 0);
    setup.gateway.stop().await;
}

#[tokio::test]
async fn an_error_of_a_global_model_keeps_its_name_and_loses_its_text() {
    let setup = Setup::start().await;
    let Setup { upstream, bert, .. } = &setup;
    let apis = r#"apis = '["chat","messages","responses"]'"#;
    setup.set_endpoints(apis).await;
    setup.assign("b", json!({})).await;
    let bob = setup.bob("b", bert).await;
    let own = "The provider of this model could not serve the request.";
    let secret = "organization org-AAA: Limit 30000, Used 22999";
    let error = json!({"error": {"message": secret, "type": "tokens", "code": "tpm"}}).to_string();
    let messages = |stream: bool| {
        let body = json!({"model": "mini", "stream": stream}).to_string();
        bob.request(Method::POST, "/v1/messages").body(body)
    };

    for (status, of_openai, of_anthropic) in [
        (401, "invalid_request_error", "authentication_error"),
        (402, "invalid_request_error", "billing_error"),
        (403, "invalid_request_error", "permission_error"),
        (404, "invalid_request_error", "not_found_error"),
        (429, "rate_limit_error", "rate_limit_error"),
        (500, "server_error", "api_error"),
        (529, "server_error", "overloaded_error"),
    ] {
        for (request, expected) in [
            (chat(&bob, "mini", ""), json!([of_openai, "tpm", own])),
            (messages(false), json!([of_anthropic, null, own])),
        ] {
            let head = [
                ("retry-after", "7"),
                ("x-should-retry", "false"),
                ("request-id", "7"),
                ("content-type", "text/x-upstream"),
                ("x-org", secret),
            ];
            let reply = Reply::default().head(status, &head);
            upstream.script(reply.send(error.clone()));
            let answer = request.send().await.expect("an answer");
            assert_eq!(answer.status(), status);
            let passed = head.map(|(name, _)| answer.headers().get(name));
            let passed = passed.map(|value| value.map(|it| it.to_str().expect("text")));
            let json = Some("application/json");
            let expected_head = [Some("7"), Some("false"), Some("7"), json, None];
            assert_eq!(passed, expected_head, "{status}");
            let body = answer.text().await.expect("a complete body");
            let body: Value = serde_json::from_str(&body).expect("JSON");
            let told = ["type", "code", "message"].map(|field| &body["error"][field]);
            assert_eq!(json!(told), expected, "{status}");
        }
    }
    // A proxy in front of the server, and an old vLLM.
    let page = format!("<html>{secret}</html>");
    let flat = json!({"object": "error", "message": secret, "code": 500}).to_string();
    for (body, code) in [(page, "upstream_error"), (flat, "500")] {
        upstream.script(status(500).send(body.clone()));
        let (status, told) = text(chat(&bob, "mini", "")).await;
        let told: Value = serde_json::from_str(&told).expect("JSON");
        let told = ["code", "message"].map(|field| &told["error"][field]);
        assert_eq!((status, json!(told)), (500, json!([code, own])), "{body}");
    }
    // An error of the request itself is the client's to read.
    upstream.script(status(400).send("too many messages"));
    let answer = text(chat(&bob, "mini", "")).await;
    assert_eq!(answer, (400, "too many messages".to_owned()));

    let start = "event: message_start\ndata: {\"type\": \"message_start\"}\n\n";
    let last = |text: &str| {
        let error = json!({"type": "overloaded_error", "message": text});
        let event = json!({"type": "error", "error": error});
        format!("event: error\ndata: {event}\n\n")
    };
    let reply = Reply::default().head(200, STREAM);
    // It is cut within the event.
    let told = last(secret);
    let (begin, end) = told.split_at(40);
    let reply = reply.send(format!("{start}{begin}")).send(end.to_owned());
    upstream.script(reply);
    let (_, stream) = text(messages(true)).await;
    let (first, error) = stream.split_at(start.len());
    assert_eq!(first, start);
    let data = error
        .strip_prefix("event: error\ndata: ")
        .expect("an error");
    let data: Value = serde_json::from_str(data).expect("one event");
    let expected = json!({"type": "overloaded_error", "message": own});
    assert_eq!(data, json!({"type": "error", "error": expected}));

    // The event with the usage is hidden only from a client that did not ask for it.
    let usage =
        "data: {\"choices\":[],\"usage\":{\"prompt_tokens\":1,\"completion_tokens\":1}}\n\n";
    for (asks, expected) in [(false, ""), (true, usage)] {
        upstream.script(Reply::default().head(200, STREAM).send(usage));
        let options = format!(r#","stream":true,"stream_options":{{"include_usage":{asks}}}"#);
        let answer = text(chat(&bob, "mini", &options)).await;
        assert_eq!(answer, (200, expected.to_owned()), "asks: {asks}");
    }
    setup.gateway.stop().await;
}

#[tokio::test]
async fn an_answer_of_a_global_model_that_failed_with_status_200_loses_its_text() {
    let setup = Setup::start().await;
    let Setup { upstream, .. } = &setup;
    setup
        .set_endpoints(r#"apis = '["chat","responses","embeddings","messages"]'"#)
        .await;
    setup.assign("a", json!({})).await;
    let bob = setup.bob("a", &setup.alice).await;
    let own = "The provider of this model could not serve the request.";
    let secret = "organization org-AAA: Limit 30000, Used 22999";
    // One that is too large to be read passes.
    let usage = json!({"input_tokens": 3, "output_tokens": 2});
    let large = "x".repeat(1 << 20);
    let response = |text: &str, instructions: Option<&str>| {
        let mut value = json!({"id": "resp_1", "status": "failed", "usage": usage,
                               "error": {"code": "server_error", "message": text}});
        if let Some(instructions) = instructions {
            value["instructions"] = instructions.into();
        }
        value
    };
    for (input, sent, expected, kept) in [
        ("", secret, own, None),
        (&*large, secret, secret, Some(&*large)),
    ] {
        let sent = response(sent, Some(input)).to_string();
        let length = sent.len().to_string();
        let (begin, end) = sent.split_at(40);
        let reply = Reply::default().head(200, &[("content-length", &length)]);
        let reply = reply.send(begin.to_owned()).send(end.to_owned());
        upstream.script(reply);
        let body = json!({"model": "mini", "input": "hi"}).to_string();
        let request = bob.request(Method::POST, "/v1/responses").body(body);
        let (status, answer) = text(request).await;
        let answer: Value = serde_json::from_str(&answer).expect("JSON");
        assert!(answer == response(expected, kept), "{} bytes", sent.len());
        assert_eq!(status, 200);
    }
    let rows = gateway::usage(setup.gateway.server.state(), 2).await;
    for row in &rows {
        assert_eq!([&row["tok_in"], &row["tok_out"]], [3, 2]);
    }

    // An answer without an error passes byte for byte.
    let answer = r#"{"id":"c",  "error":null,"choices":[{"error":null,"message":{"content":"an \"error\""}}]}"#;
    upstream.script(Reply::default().head(200, &[]).send(answer));
    let passed = text(chat(&bob, "mini", "")).await;
    assert_eq!(passed, (200, answer.to_owned()));
    let events = format!("data: {answer}\n\ndata: [DONE]\n\n");
    upstream.script(Reply::default().head(200, STREAM).send(events.clone()));
    let passed = text(chat(&bob, "mini", r#","stream":true"#)).await;
    assert_eq!(passed, (200, events));

    // As OpenRouter tells of an error of the vendor behind it: alone, or beside what came before it.
    let error = json!({"code": 429, "message": secret, "metadata": {"raw": secret}});
    let choice = |part: &str| {
        let mut choice = json!({"index": 0, "finish_reason": "error", "error": error});
        choice[part] = json!({"role": "assistant", "content": "partial"});
        json!({"id": "gen-1", "choices": [choice]})
    };
    let alone = json!({"id": "gen-1", "error": error});
    let of_choice = "/choices/0/error";
    let mut kept = Vec::new();
    for (case, sent, place, is_stream) in [
        ("alone", alone, "/error", false),
        ("in a choice", choice("message"), of_choice, false),
        ("in a choice of a stream", choice("delta"), of_choice, true),
    ] {
        let (reply, options, begin, end) = if is_stream {
            (
                Reply::default().head(200, STREAM),
                r#","stream":true"#,
                "data: ",
                "\n\n",
            )
        } else {
            (Reply::default().head(200, &[]), "", "", "")
        };
        upstream.script(reply.send(format!("{begin}{sent}{end}")));
        let (status, answer) = text(chat(&bob, "mini", options)).await;
        assert_eq!(status, 200, "{case}");
        let told = answer.strip_prefix(begin).expect("the same format");
        let mut told: Value = serde_json::from_str(told).expect("one JSON value");
        let mut rest = sent;
        let [told_error, _] = [&mut told, &mut rest]
            .map(|answer| answer.pointer_mut(place).expect("an error").take());
        assert_eq!(told, rest, "{case}: what is not the error stays");
        assert_eq!(told_error["code"], 429, "{case}");
        if told_error["message"] != own || answer.contains(secret) {
            kept.push((case, answer));
        }
    }
    assert!(kept.is_empty(), "the text of the upstream: {kept:#?}");

    setup::check_two_choice_errors(&bob, upstream, &error, secret, own).await;
    setup::check_large_answers_pass(&bob, upstream, &large).await;
    setup::check_keepalive_and_count_tokens(&bob, upstream, &error, secret, own).await;

    // Two Responses + two ordinary chat + three OpenRouter errors + two choices + big chat + embeddings + keep-alive + count_tokens.
    let rows = gateway::usage(setup.gateway.server.state(), 12).await;
    assert_eq!([&rows[7]["tok_in"], &rows[7]["tok_out"]], [5, 4]);
    assert_eq!([&rows[8]["tok_in"], &rows[8]["tok_out"]], [7, 6]);
    assert_eq!([&rows[9]["tok_in"], &rows[9]["tok_out"]], [11, 0]);
    setup.gateway.stop().await;
}

#[tokio::test]
async fn an_error_of_a_global_model_costs_nothing_when_the_client_leaves() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        upstream,
        endpoint,
        ..
    } = &setup;
    setup.assign("a", json!({})).await;
    let bob = setup.bob("a", &setup.alice).await;
    let gate = gate();
    let reply = Reply::default().wait(&gate).head(500, &[]);
    upstream.script(reply.send("{").wait(&gate));
    let request = spawn(chat(&bob, "mini", ""));
    running(upstream, 1).await;
    let balancer = &gateway.state.balancer;
    for _ in 0..3 {
        balancer.report(*endpoint, false, Instant::now());
    }
    gate.add_permits(1);
    // The head of the answer shows that the endpoint works.
    until("the head", async || {
        balancer.load(*endpoint).healthy.then_some(())
    })
    .await;
    request.abort();
    let rows = gateway::usage(gateway.server.state(), 1).await;
    assert_eq!(gateway::row(&rows[0]), "chat 499 client_closed 0/0/0/0 0");
    setup.gateway.stop().await;
}

#[tokio::test]
async fn failures_of_one_tenant_do_not_take_a_shared_endpoint_from_the_others() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        upstream,
        anna,
        alice,
        bert,
        ..
    } = &setup;
    for slug in ["a", "b"] {
        setup.assign(slug, json!({})).await;
    }
    let of_a = setup.bob("a", alice).await;
    let of_b = setup.bob("b", bert).await;
    // The third failure is the first of the two attempts of the second request.
    for asked in [2, 2, 0] {
        (0..asked).for_each(|_| upstream.script(status(504)));
        let answer = refusal(chat(&of_a, "mini", "")).await;
        assert_eq!(answer, (503, "no_endpoint_available".to_owned()));
        assert_eq!(upstream.take_seen().len(), asked);
        upstream.script(ok());
        assert_eq!(text(chat(&of_b, "mini", "")).await.0, 200, "{asked}");
        upstream.take_seen();
    }

    // The admins of each see what holds for them, a service admin what holds for any.
    let health = async || {
        let providers = get(anna, "service/providers").await;
        let of_service = providers[0]["endpoints"][0]["health"].clone();
        let [of_a, of_b] = [assigned(alice).await, assigned(bert).await];
        json!([of_service, of_a[0]["health"], of_b[0]["health"]])
    };
    let expected = json!(["unhealthy", "unhealthy", "healthy"]);
    assert_eq!(health().await, expected);
    let of_a = format!("{}/{}", assignments("a"), gateway.provider);
    delete(anna, &of_a).await;
    assert_eq!(health().await[0], "healthy", "for all that may use it");
    setup.gateway.stop().await;
}

#[tokio::test]
async fn each_limit_of_an_assignment_stops_its_tenant_only_and_a_refusal_counts_for_nobody() {
    let setup = Setup::start().await;
    let Setup {
        gateway, upstream, ..
    } = &setup;
    let a = gateway.server.state();
    for slug in ["a", "b"] {
        setup.assign(slug, json!({})).await;
    }
    let of_a = setup.bob("a", &setup.alice).await;
    let of_b = setup.bob("b", &setup.bert).await;
    setup.start_endless_month();
    let serve = async |client: &Client| {
        upstream.script(ok());
        let (status, body) = text(chat(client, "mini", "")).await;
        assert_eq!(status, 200, "{body}");
    };
    let counted = async || {
        let models = get(&of_a, "me/models").await;
        models[0]["paths"][0]["rpm"]["used"].clone()
    };

    setup.assign("a", json!({"rpm": 1})).await;
    serve(&of_a).await;
    gateway::usage(a, 1).await;
    for (limit, status, code) in [
        ("rpm", 429, "rate_limit_exceeded"),
        // What was spent before there was such a limit counts too.
        ("budget", 403, "monthly_limit_reached"),
        ("tokens_in", 403, "monthly_limit_reached"),
        ("tokens_out", 403, "monthly_limit_reached"),
    ] {
        setup.assign("a", json!({ limit: 1 })).await;
        let (answered, body) = text(chat(&of_a, "mini", "")).await;
        assert_eq!(answered, status, "{limit}: {body}");
        assert!(body.contains(code), "{limit}: {body}");
        let is_shared = body.contains("Your organization's");
        assert_eq!(is_shared, status == 403, "{limit}: {body}");
        serve(&of_b).await;
        assert_eq!(counted().await, 1, "{limit}");
    }

    setup.assign("a", json!({"concurrency": 1})).await;
    let gate = gate();
    upstream.script(ok_after(&gate));
    let holder = spawn(chat(&of_a, "mini", ""));
    running(upstream, 1).await;
    let answer = refusal(chat(&of_a, "large", "")).await;
    assert_eq!(answer, (429, "concurrency_limit_exceeded".to_owned()));
    serve(&of_b).await;
    assert_eq!(counted().await, 2);
    gate.add_permits(1);
    assert_eq!(holder.await.expect("no panic").0, 200);
    gateway::usage(a, 2).await;
    serve(&of_a).await;
    setup.gateway.stop().await;
}

#[tokio::test]
async fn an_assignments_limit_is_shown_to_both_admins_and_audited_when_it_is_reached() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        upstream,
        anna,
        alice,
        ..
    } = &setup;
    let a = gateway.server.state();
    // So that the ids of the tenant are not those of the service.
    let own = provider_named("own");
    post(alice, "admin/providers", &own).await;
    let limits = json!({"budget": 20, "warn_percent": 50});
    setup.assign("a", limits).await;
    let bob = setup.bob("a", alice).await;
    setup.start_endless_month();
    let (mut of_alice, mut of_bob) = (alice.tunnel.limits(), bob.tunnel.limits());
    assert_eq!(next_limits(&mut of_alice).await[0]["state"], "ok");
    assert_eq!(next_limits(&mut of_bob).await, json!([]));

    for (count, kind, used, state) in [
        (1, Kind::LimitWarning, 11, "warning"),
        (2, Kind::LimitUsedUp, 22, "used_up"),
    ] {
        upstream.script(ok());
        assert_eq!(text(chat(&bob, "mini", "")).await.0, 200, "{state}");
        gateway::usage(a, count).await;
        let entries = audit(a, kind).await;
        assert_eq!(entries.len(), 1, "{state}");
        assert_eq!(entries[0].target.as_deref(), Some("openai"), "{state}");
        assert_eq!(entries[0].username.as_deref(), Some("bob"), "{state}");
        let expected = json!({"limit": "budget", "source": "assignment", "shared": true,
                              "amount": 20, "used": used, "month": "9000-01"});
        assert_eq!(detail(&entries[0]), expected, "{state}");

        let budgets = get(alice, "me/budgets").await;
        assert_eq!(budgets, assigned(alice).await[0]["monthly"], "{state}");
        assert_eq!(next_limits(&mut of_alice).await, budgets, "{state}");
        let of_service = &get(anna, &assignments("a")).await[0]["monthly"];
        for (limits, id) in [
            (&budgets, "assignment:2:budget"),
            (of_service, "assignment:1:budget"),
        ] {
            let shown = ["id", "used", "state"].map(|field| &limits[0][field]);
            assert_eq!(shown, [&json!(id), &json!(used), &json!(state)]);
        }
    }
    setup.assign("a", json!({"budget": 100})).await;
    // The client's third pause on this stream, of up to 4 s.
    pass(Duration::from_secs(4)).await;
    let raised = next_limits(&mut of_alice).await;
    assert_eq!(
        (&raised[0]["limit"], &raised[0]["state"]),
        (&json!(100), &json!("ok"))
    );

    assert_eq!(get(&bob, "me/budgets").await, json!([]));
    // The first event since the empty list: bob was told nothing of the organization's limit.
    let user_id = gateway.server.user("a/bob").await;
    limit_budget(alice, user_id).await;
    assert_eq!(next_limits(&mut of_bob).await[0]["source"], "policy");
    setup.gateway.stop().await;
}

#[tokio::test]
async fn an_admin_sees_the_own_limits_first_and_then_those_of_each_provider_oldest_first() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        anna,
        alice,
        ..
    } = &setup;
    let azure = provider_named("azure");
    let azure = &post(anna, "service/providers", &azure).await["id"];
    let mut limited = terms(&json!("all"));
    limited["budget"] = 10.into();
    put(anna, &format!("{}/{azure}", assignments("a")), &limited).await;
    setup
        .assign("a", json!({"budget": 20, "tokens_out": 30}))
        .await;
    limit_budget(alice, gateway.server.user("a/alice").await).await;

    let limits = get(alice, "me/budgets").await;
    let limits = limits.as_array().expect("limits").iter();
    let shown = limits.map(|limit| ["source", "name", "kind"].map(|field| &limit[field]));
    let expected = [
        ["policy", "alice", "budget"],
        ["assignment", "openai", "budget"],
        ["assignment", "openai", "tokens_out"],
        ["assignment", "azure", "budget"],
    ];
    assert_eq!(shown.collect::<Vec<_>>(), expected);
    setup.gateway.stop().await;
}

#[tokio::test]
async fn a_withdrawn_model_is_gone_at_once_also_where_the_reload_is_held_up() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        upstream,
        b,
        anna,
        large,
        ..
    } = &setup;
    setup.assign("b", json!({})).await;
    let bob = setup.bob("b", &setup.bert).await;
    let gate = gate();
    let event = |text| {
        let delta = json!({"choices": [{"delta": {"content": text}}]});
        format!("data: {delta}\n\n")
    };
    let begun = Reply::default().head(200, STREAM).send(event("first"));
    upstream.script(begun.wait(&gate).send(event("last")));
    let request = chat(&bob, "mini", r#","stream":true"#);
    let mut stream = request.send().await.expect("an answer");
    let first = stream.chunk().await.expect("an event");
    assert_eq!(first.as_deref(), Some(event("first").as_bytes()));

    // The new name has to be written, so every reload of b waits for its writer.
    let writer = holding(b);
    let named = provider_named("azure");
    let provider = format!("service/providers/{}", gateway.provider);
    put(anna, &provider, &named).await;
    setup
        .assign("b", json!({"models": [large], "rpm": 1}))
        .await;
    let gone = (404, "model_not_found".to_owned());
    assert_eq!(refusal(chat(&bob, "mini", "")).await, gone);
    let model = bob.request(Method::GET, "/v1/models/mini");
    assert_eq!(refusal(model).await, gone);
    assert_eq!(listed(&bob).await, ["large"]);
    let review = get(&setup.bert, "admin/access-review").await;
    let mut users = review["users"].as_array().expect("users").iter();
    let reviewed = users.find(|user| user["username"] == "bob").expect("bob");
    let reviewed = reviewed["models"].as_array().expect("models").iter();
    let reviewed: Vec<_> = reviewed.map(|model| &model["public_name"]).collect();
    assert_eq!(reviewed, ["large"]);
    // The terms of what is left are the new ones too.
    upstream.script(ok());
    assert_eq!(text(chat(&bob, "large", "")).await.0, 200);
    let limited = (429, "rate_limit_exceeded".to_owned());
    assert_eq!(refusal(chat(&bob, "large", "")).await, limited);
    let knows_mini = || b.live.load().catalog.by_name("mini").is_some();
    assert!(knows_mini(), "b was reloaded");

    gate.add_permits(1);
    let rest = stream.text().await.expect("the whole stream");
    assert_eq!(rest, event("last"));
    drop(writer);
    b.reload().await.expect("reloads");
    assert!(!knows_mini());
    assert_eq!(refusal(chat(&bob, "mini", "")).await, gone);
    setup.gateway.stop().await;
}

#[tokio::test]
async fn an_own_endpoint_cannot_claim_a_response_that_another_tenant_has_at_the_service() {
    let setup = Setup::start().await;
    let Setup {
        upstream, alice, ..
    } = &setup;
    setup
        .set_endpoints(r#"apis = '["chat","responses"]'"#)
        .await;
    for slug in ["a", "b"] {
        setup.assign(slug, json!({})).await;
    }
    let of_a = setup.bob("a", alice).await;
    let of_b = setup.bob("b", &setup.bert).await;
    let own = Upstream::start().await;
    let [provider, endpoint] = own_model(alice, "own", &own).await;
    assert_eq!(endpoint, setup.endpoint, "this is about equal ids");
    let user_id = get(&of_a, "me").await["user_id"].as_i64().expect("an id");
    grant(alice, user_id, &provider).await;

    let ask = |client: &Client, model: &str, previous: Option<&str>| {
        let body = json!({"model": model, "input": "hi", "previous_response_id": previous});
        let request = client.request(Method::POST, "/v1/responses");
        request.body(body.to_string())
    };
    let named = |id: &str| status(200).send(json!({ "id": id }).to_string());
    upstream.script(named("resp_b"));
    assert_eq!(text(ask(&of_b, "mini", None)).await.0, 200);
    own.script(named("resp_b"));
    assert_eq!(text(ask(&of_a, "own", None)).await.0, 200);
    upstream.take_seen();
    let answer = refusal(ask(&of_a, "mini", Some("resp_b"))).await;
    assert_eq!(answer, (400, "previous_response_not_found".to_owned()));
    assert_eq!(upstream.take_seen().len(), 0);

    // Each goes on where its response is.
    own.script(named("resp_2"));
    assert_eq!(text(ask(&of_a, "own", Some("resp_b"))).await.0, 200);
    upstream.script(named("resp_3"));
    assert_eq!(text(ask(&of_b, "mini", Some("resp_b"))).await.0, 200);
    setup.gateway.stop().await;
}

#[tokio::test]
async fn the_same_session_of_two_tenants_has_two_pins() {
    let setup = Setup::start().await;
    let Setup {
        gateway, upstream, ..
    } = &setup;
    let other = Upstream::start().await;
    let second = gateway.endpoint("rack-8", other.address, |_| {}).await;
    let both = gateway.model("both", &[setup.endpoint, second]).await;
    for slug in ["a", "b"] {
        setup.assign(slug, json!({"models": [both]})).await;
    }
    let of_a = setup.bob("a", &setup.alice).await;
    let of_b = setup.bob("b", &setup.bert).await;
    let ids = async |client: &Client| {
        let user = get(client, "me").await["user_id"].take();
        [user, get(client, "me/models").await[0]["id"].take()]
    };
    assert_eq!(
        ids(&of_a).await,
        ids(&of_b).await,
        "this is about equal ids"
    );

    // While the first endpoint of a's session is the busier one, b's goes to the other.
    let gate = gate();
    let upstreams = [upstream, &other];
    for upstream in upstreams {
        upstream.script(ok_after(&gate));
    }
    let turn = |client| chat(client, "both", "").header("x-session-id", "s");
    let first = spawn(turn(&of_a));
    let used = until("the first endpoint", async || {
        upstreams.iter().position(|at| at.running() == 1)
    });
    let used = used.await;
    let next = spawn(turn(&of_b));
    running(upstreams[1 - used], 1).await;
    gate.add_permits(2);
    for request in [first, next] {
        assert_eq!(request.await.expect("no panic").0, 200);
    }
    let asked = || upstreams.map(|at| at.take_seen().len());
    // A request that finds no reply at one endpoint goes to the other, so each has to be asked once.
    assert_eq!(asked(), [1, 1]);
    for (client, pinned) in [(&of_a, used), (&of_b, 1 - used)] {
        upstreams[pinned].script(ok());
        assert_eq!(text(turn(client)).await.0, 200, "endpoint {pinned}");
        let mut expected = [0, 0];
        expected[pinned] = 1;
        assert_eq!(asked(), expected, "endpoint {pinned}");
    }
    setup.gateway.stop().await;
}

#[tokio::test]
async fn a_free_slot_goes_to_the_best_class_and_then_to_the_tenants_in_turns() {
    let setup = Setup::start().await;
    let Setup {
        gateway, upstream, ..
    } = &setup;
    setup.set_endpoints("max_running = 1").await;
    gateway.server.tenant("c").await;
    let carl = gateway.server.connect("c/carl", true).await;
    // The queue is that of the service's provider, whatever id a tenant has for it.
    let own = provider_named("own");
    post(&setup.bert, "admin/providers", &own).await;
    for (slug, class) in [("a", "low"), ("b", "low"), ("c", "normal")] {
        setup.assign(slug, json!({ "class": class })).await;
    }
    let of_a = setup.bob("a", &setup.alice).await;
    let of_b = setup.bob("b", &setup.bert).await;
    let of_c = setup.bob("c", &carl).await;

    let gate = gate();
    upstream.script(ok_after(&gate));
    let ask = |client, model, who| spawn(chat(client, model, &format!(r#","who":"{who}""#)));
    let mut requests = vec![ask(&of_a, "mini", "a0")];
    running(upstream, 1).await;
    // All models of the provider have one queue.
    for (count, (client, model, who)) in (1..).zip([
        (&of_a, "mini", "a1"),
        (&of_a, "large", "a2"),
        (&of_b, "mini", "b1"),
        (&of_b, "large", "b2"),
        (&of_c, "mini", "c1"),
    ]) {
        upstream.script(ok());
        requests.push(ask(client, model, who));
        gateway.waiting(count).await;
    }
    gate.add_permits(1);
    for request in requests {
        assert_eq!(request.await.expect("no panic").0, 200);
    }
    let seen = upstream.take_seen();
    let order = seen.iter().map(|seen| {
        let body: Value = serde_json::from_slice(&seen.body).expect("JSON");
        body["who"].as_str().expect("text").to_owned()
    });
    let order: Vec<_> = order.collect();
    assert_eq!(order, ["a0", "c1", "b1", "a1", "b2", "a2"]);
    setup.gateway.stop().await;
}
