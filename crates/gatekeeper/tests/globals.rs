//! Global providers through real tunnels: a service admin assigns them, and the admins of the
//! tenants see what is theirs of them.

use gatekeeper::{
    audit::{Actor, Kind},
    store::assignments,
};
use gk_policy::{Counted, Monthly};
use harness::{
    Server, audit, detail,
    gateway::{Gateway, chat, text},
    holding,
    management::{call, delete, fixture, get, post, put, refused},
    within, write,
};
use http::Method;
use jiff::{Timestamp, ToSpan as _, civil::Date};
use serde_json::{Value, json};
use setup::{
    Setup, ZONE, assigned, assignments, full_access, policy, shown, summary, terms, unpriced,
    without_ids,
};
use tokio::time::Instant;

#[cfg(test)]
pub mod harness;

#[cfg(test)]
pub mod setup {
    use std::{sync::Arc, time::Duration};

    use gatekeeper::{catalog::Api, ssh::Timing, state::AppState};
    use gk_policy::{BlockSettings, Target};
    use serde_json::{Value, json};

    use super::harness::{
        Client, Server,
        gateway::{self, Gateway},
        management::{get, post, put},
        upstream::Upstream,
    };

    pub const SECOND: Duration = Duration::from_secs(1);
    /// Of the server. Its months do not begin with those of UTC.
    pub const ZONE: &str = "Asia/Tokyo";

    /// The service with the provider `openai`, whose models `mini` and `large` are at one endpoint,
    /// and the tenants `a` and `b`, to which nothing is assigned.
    pub struct Setup {
        /// Of the service.
        pub gateway: Box<Gateway>,
        pub upstream: Upstream,
        pub endpoint: i64,
        pub b: Arc<AppState>,
        pub mini: i64,
        pub large: i64,
        /// A service admin.
        pub anna: Client,
        /// The admin of `a`.
        pub alice: Client,
        /// The admin of `b`.
        pub bert: Client,
    }

    impl Setup {
        pub async fn start() -> Self {
            let server = Server::start_with(Timing::default(), |config| {
                ZONE.clone_into(&mut config.timezone);
            });
            let server = server.await;
            let b = server.tenant("b").await;
            let service = server.realm("service");
            let gateway = Gateway::in_realm(server, service, "openai").await;
            let upstream = Upstream::start().await;
            let speaks_chat = |endpoint: &mut gatekeeper::store::providers::EndpointUpdate<'_>| {
                endpoint.apis = std::iter::once(Api::Chat).collect();
            };
            let endpoint = gateway
                .endpoint("rack-7", upstream.address, speaks_chat)
                .await;
            Self {
                mini: gateway.model("mini", &[endpoint]).await,
                large: gateway.model("large", &[endpoint]).await,
                anna: gateway.server.connect("service/anna", true).await,
                alice: gateway.server.connect("a/alice", true).await,
                bert: gateway.server.connect("b/bert", true).await,
                gateway: Box::new(gateway),
                upstream,
                endpoint,
                b,
            }
        }
    }

    /// The path of the assignments of a tenant.
    pub fn assignments(slug: &str) -> String {
        format!("service/tenants/{slug}/assignments")
    }

    /// Unlimited.
    pub fn terms(models: &Value) -> Value {
        json!({
            "models": models, "rpm": "unlimited", "concurrency": "unlimited",
            "budget": "unlimited", "tokens_in": "unlimited", "tokens_out": "unlimited",
            "class": "low", "warn_percent": 80,
        })
    }

    pub async fn assigned(admin: &Client) -> Value {
        get(admin, "admin/assigned-providers").await
    }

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

    /// The only policy, after it was saved again as it is.
    pub async fn policy(admin: &Client) -> Value {
        let mut policy = get(admin, "admin/policies").await[0].take();
        let path = format!("admin/policies/{}", policy["id"].as_str().expect("an id"));
        let saved = put(admin, &path, &policy).await;
        policy["version"] = saved["version"].clone();
        assert_eq!(saved, policy);
        saved
    }

    /// A new model of a provider, as a form sends it.
    pub fn unpriced(name: &str, provider_id: i64, published: bool) -> Value {
        json!({
            "provider_id": provider_id, "public_name": name, "display_name": name,
            "description": "", "published": published, "endpoints": [],
        })
    }

    pub fn without_ids(mut list: Value) -> Value {
        for item in list.as_array_mut().expect("a list") {
            item.as_object_mut().expect("an object").remove("id");
        }
        list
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

    // Requests to global models are not served yet.
    let answer = text(chat(alice, "mini", "")).await;
    assert_eq!(answer.0, 404, "{}", answer.1);
    assert!(answer.1.contains("model_not_found"), "{}", answer.1);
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
        let path = format!("{}/{provider}", assignments(slug));
        put(anna, &path, &terms(&json!("all"))).await;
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

    let named = json!({"name": "azure", "per_user_token": false, "tokens_on_new_host": null});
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
    let Setup {
        gateway,
        anna,
        alice,
        ..
    } = &setup;
    let openai = format!("{}/{}", assignments("a"), gateway.provider);
    put(anna, &openai, &terms(&json!("all"))).await;
    let before = assigned(alice).await;
    let (provider, model) = (&before[0]["id"], &before[0]["models"][0]["id"]);
    let user = &get(alice, "me").await["user_id"];

    let named = json!({"name": "own", "per_user_token": false, "tokens_on_new_host": null});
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
    let own = json!({"name": "own", "per_user_token": false, "tokens_on_new_host": null});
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
    let other = json!({"name": "other", "per_user_token": false, "tokens_on_new_host": null});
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
    let named = json!({"name": "p", "per_user_token": false, "tokens_on_new_host": null});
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
        let named = json!({"name": name, "per_user_token": false, "tokens_on_new_host": null});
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
