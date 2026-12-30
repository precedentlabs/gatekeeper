//! What tenants use of global models, through real tunnels: written once whatever happens, invoiced,
//! and counted toward the month of an assignment after a restart.

use std::{pin::pin, sync::Arc, time::Duration};

use gatekeeper::{files::database_path, realm::Realm};
use harness::{
    gateway::{self, Gateway, MESSAGE, STREAM, chat, ok, ok_after, running, spawn, status, text},
    globals::{Setup, assigned, assignments, grant, own_model, terms},
    holding,
    management::{delete, fixture, get, put, refused},
    refusal, until,
    upstream::{Reply, Upstream, gate},
    write,
};
use http::Method;
use jiff::{Timestamp, ToSpan as _};
use ledger::{break_ledger, invoiced, line, lines_of_a, repair_ledger, summed, today, total};
use serde_json::json;
use tokio::time::timeout;

#[cfg(test)]
pub mod harness;

#[cfg(test)]
pub mod ledger {
    use std::collections::BTreeMap;

    use gatekeeper::{state::AppState, store::usage::COUNT_TOKENS};
    use jiff::{Timestamp, tz::TimeZone};
    use serde_json::Value;

    use super::harness::{Client, globals::ZONE, management::get, until, write};

    const AMOUNTS: [&str; 5] = [
        "tok_in",
        "tok_cache_read",
        "tok_cache_write",
        "tok_out",
        "cost_nusd",
    ];

    /// The day of the server.
    pub fn today() -> String {
        let zone = TimeZone::get(ZONE).expect("known");
        zone.to_datetime(Timestamp::now()).date().to_string()
    }

    fn number(row: &Value, field: &str) -> i64 {
        row[field].as_i64().expect("a number")
    }

    /// `<tenant> <provider>/<model> <requests> ~<estimated>`, the tokens and the cost.
    pub fn line(name: &str, requests: i64, estimated: i64, amounts: [i64; 5]) -> String {
        format!("{name} {requests} ~{estimated} {amounts:?}")
    }

    /// The lines of this month's invoices, once they have this many requests.
    pub async fn invoiced(anna: &Client, requests: i64) -> Vec<String> {
        let path = format!("service/invoices?month={}", &today()[..7]);
        until("the requests in the invoices", async || {
            let rows = get(anna, &path).await;
            let rows = rows.as_array().expect("lines");
            let sum: i64 = rows.iter().map(|row| number(row, "requests")).sum();
            let show = |row: &Value| {
                let text = |field: &str| row[field].as_str().expect("text").to_owned();
                let name = format!("{} {}/{}", text("tenant"), text("provider"), text("model"));
                let [requests, estimated] = ["requests", "estimated"].map(|f| number(row, f));
                line(&name, requests, estimated, AMOUNTS.map(|f| number(row, f)))
            };
            (sum >= requests).then(|| rows.iter().map(show).collect())
        })
        .await
    }

    /// The requests and amounts of all days of a report with this key.
    pub fn total(report: &Value, key: &str) -> (i64, [i64; 5]) {
        let (mut requests, mut sums) = (0, [0; 5]);
        let buckets = report.as_array().expect("buckets").iter();
        for bucket in buckets.filter(|bucket| bucket["key"] == key) {
            requests += number(bucket, "requests");
            for (sum, field) in sums.iter_mut().zip(AMOUNTS) {
                *sum += number(bucket, field);
            }
        }
        (requests, sums)
    }

    /// The lines that belong to these usage records of a tenant.
    pub fn summed(tenant: &str, rows: &[Value]) -> Vec<String> {
        let mut sums = BTreeMap::<String, (i64, i64, [i64; 5])>::new();
        for row in rows {
            if row["global"] == false || row["api"] == COUNT_TOKENS {
                continue;
            }
            let text = |field: &str| row[field].as_str().expect("text");
            let name = format!("{tenant} {}/{}", text("provider_name"), text("model_name"));
            let (requests, estimated, sums) = sums.entry(name).or_default();
            *requests += 1;
            *estimated += i64::from(row["estimated"] == true);
            for (sum, field) in sums.iter_mut().zip(AMOUNTS) {
                *sum += number(row, field);
            }
        }
        let lines = sums.iter();
        lines
            .map(|(name, (requests, estimated, sums))| line(name, *requests, *estimated, *sums))
            .collect()
    }

    /// From now on no row of the tenant `b` can be written.
    pub async fn break_ledger(service: &AppState) {
        let fail = "CREATE TRIGGER broken BEFORE INSERT ON ledger WHEN new.tenant_id = 2 \
                    BEGIN SELECT RAISE(ABORT, 'broken'); END";
        write(service, move |t| Ok(t.execute_batch(fail)?)).await;
    }

    /// How many lines the ledger has of the tenant `a`.
    pub async fn lines_of_a(service: &AppState) -> i64 {
        let count = "SELECT count(*) FROM ledger WHERE tenant_id = 1";
        write(service, move |t| {
            Ok(t.query_row(count, [], |row| row.get(0))?)
        })
        .await
    }

    pub async fn repair_ledger(service: &AppState) {
        write(service, |t| Ok(t.execute_batch("DROP TRIGGER broken")?)).await;
    }
}

/// For [`Setup::set_endpoints`].
const APIS: &str = r#"apis = '["chat","messages"]'"#;

#[tokio::test]
async fn the_invoices_equal_the_usage_records_however_the_requests_ended() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        upstream,
        anna,
        alice,
        bert,
        b,
        ..
    } = &setup;
    setup.set_endpoints(APIS).await;
    for slug in ["a", "b"] {
        setup.assign(slug, json!({})).await;
    }
    let of_a = setup.bob("a", alice).await;
    let of_b = setup.bob("b", bert).await;
    let user_id = get(&of_a, "me").await["user_id"].as_i64().expect("an id");
    let [own, _] = own_model(alice, "own", upstream).await;
    grant(alice, user_id, &own).await;

    let messages = |path: &str| {
        let request = of_a.request(Method::POST, path);
        request.body(r#"{"model":"mini"}"#)
    };
    for (reply, request) in [
        (ok(), chat(&of_a, "mini", "")),
        (status(200).send(MESSAGE), messages("/v1/messages")),
        (status(400).send("no"), chat(&of_a, "mini", "")),
        (
            status(200).send(r#"{"input_tokens":70}"#),
            messages("/v1/messages/count_tokens"),
        ),
        (ok(), chat(&of_a, "own", "")),
        (ok(), chat(&of_b, "mini", "")),
    ] {
        upstream.script(reply);
        text(request).await;
    }
    let never = gate();
    let event = "data: {\"choices\":[{\"delta\":{\"content\":\"12345678\"}}]}\n\n";
    upstream.script(Reply::default().head(200, STREAM).send(event).wait(&never));
    let request = chat(&of_a, "large", r#","stream":true"#);
    let mut answer = request.send().await.expect("an answer");
    answer.chunk().await.expect("an event");
    drop(answer);

    let rows = gateway::usage(gateway.server.state(), 6).await;
    let ends = |api: &str, status: u16| {
        let mut rows = rows.iter();
        rows.any(|row| row["api"] == api && row["status"] == status)
    };
    assert!(ends("count_tokens", 200) && ends("chat", 400) && ends("chat", 499));
    let mut expected = summed("a", &rows);
    assert_eq!(expected.len(), 2, "{expected:?}");
    expected.extend(summed("b", &gateway::usage(b, 1).await));
    assert_eq!(invoiced(anna, 5).await, expected);

    // The tenant's own report says the same.
    let now = Timestamp::now();
    let range = format!(
        "from={}&to={}&bucket=day",
        (now - 24.hours()).as_millisecond(),
        (now + 1.hour()).as_millisecond()
    );
    let of_service = async |group: &str, key: &str| {
        let path = format!("service/usage?{range}&group_by={group}");
        total(&get(anna, &path).await, key)
    };
    let of_tenant = get(alice, &format!("admin/usage?{range}&group_by=provider")).await;
    let of_tenant = total(&of_tenant, "openai");
    assert_eq!(of_service("tenant", "a").await, of_tenant);
    for (group, key, requests) in [
        ("tenant", "a", 4),
        ("provider", "openai", 5),
        ("model", "mini", 4),
    ] {
        assert_eq!(of_service(group, key).await.0, requests, "{group}");
    }
    setup.gateway.stop().await;
}

#[tokio::test]
async fn global_models_are_refused_while_the_ledger_cannot_be_written_and_nothing_is_lost() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        upstream,
        anna,
        alice,
        b,
        ..
    } = &setup;
    for slug in ["a", "b"] {
        setup.assign(slug, json!({})).await;
    }
    let of_a = setup.bob("a", alice).await;
    let of_b = setup.bob("b", &setup.bert).await;
    let own = Upstream::start().await;
    let [provider, _] = own_model(alice, "own", &own).await;
    let user_id = get(&of_a, "me").await["user_id"].as_i64().expect("an id");
    grant(alice, user_id, &provider).await;
    let ledger = &gateway.state.shared.ledger;

    let gate = gate();
    upstream.script(ok_after(&gate));
    let begun = spawn(chat(&of_a, "mini", ""));
    running(upstream, 1).await;
    break_ledger(&gateway.state).await;
    upstream.script(ok());
    assert_eq!(text(chat(&of_b, "mini", "")).await.0, 200);
    until("a failed write", async || {
        (!ledger.is_writable()).then_some(())
    })
    .await;
    upstream.take_seen();
    for (client, model) in [(&of_a, "mini"), (&of_a, "large"), (&of_b, "mini")] {
        let answer = refusal(chat(client, model, "")).await;
        assert_eq!(answer, (503, "no_endpoint_available".to_owned()), "{model}");
    }
    assert_eq!(upstream.take_seen().len(), 0);
    own.script(ok());
    assert_eq!(text(chat(&of_a, "own", "")).await.0, 200);
    // One that was running already ends meanwhile, and goes into the same batch as that of b.
    gate.add_permits(1);
    assert_eq!(begun.await.expect("no panic").0, 200);
    gateway::usage(gateway.server.state(), 2).await;
    assert!(!ledger.is_writable());

    repair_ledger(&gateway.state).await;
    until("a write that succeeds", async || {
        ledger.is_writable().then_some(())
    })
    .await;
    upstream.script(ok());
    assert_eq!(text(chat(&of_a, "mini", "")).await.0, 200);
    let mut expected = summed("a", &gateway::usage(gateway.server.state(), 3).await);
    expected.extend(summed("b", &gateway::usage(b, 1).await));
    assert_eq!(invoiced(anna, 3).await, expected);
    setup.gateway.stop().await;
}

#[tokio::test]
async fn use_that_ends_with_the_stop_is_written_while_the_stop_waits_for_a_database() {
    let setup = Setup::start().await;
    for slug in ["a", "b"] {
        setup.assign(slug, json!({})).await;
    }
    let of_a = setup.bob("a", &setup.alice).await;
    let of_b = setup.bob("b", &setup.bert).await;
    let never = gate();
    let reply = Reply::default().head(200, STREAM).send(": begun\n\n");
    setup.upstream.script(reply.wait(&never));
    let request = chat(&of_a, "mini", r#","stream":true"#);
    let mut answer = request.send().await.expect("an answer");
    answer.chunk().await.expect("a comment");
    // The record of this request cannot be stored, which holds up the end of the server.
    let held = holding(&setup.b);
    setup.upstream.script(ok());
    assert_eq!(text(chat(&of_b, "mini", "")).await.0, 200);
    let service = Arc::clone(&setup.gateway.state);
    let written = async {
        until("the use of a in the ledger", async || {
            (lines_of_a(&service).await > 0).then_some(())
        })
        .await;
        drop(held);
    };
    tokio::join!(setup.gateway.stop(), written);
}

#[tokio::test]
async fn the_month_of_an_assignment_goes_on_after_a_restart_and_a_new_assignment() {
    let setup = Setup::start().await;
    setup.set_endpoints(APIS).await;
    setup.assign("a", json!({})).await;
    let bob = setup.bob("a", &setup.alice).await;
    setup.upstream.script(status(200).send(MESSAGE));
    let request = bob.request(Method::POST, "/v1/messages");
    let request = request.body(r#"{"model":"mini"}"#);
    assert_eq!(text(request).await.0, 200);
    // The stop of the server ends this one, so its use is known only then.
    let never = gate();
    let reply = Reply::default().head(200, STREAM).send(": begun\n\n");
    setup.upstream.script(reply.wait(&never));
    let request = chat(&bob, "mini", r#","stream":true"#);
    let mut answer = request.send().await.expect("an answer");
    answer.chunk().await.expect("a comment");
    let Setup {
        gateway,
        upstream,
        anna,
        ..
    } = setup;
    let Gateway {
        server,
        provider,
        state: gateway_state,
    } = *gateway;
    let path = format!("{}/{provider}", assignments("a"));
    delete(&anna, &path).await;
    // Of another month, another tenant and another provider: none of it counts here.
    let today = today();
    write(&gateway_state, move |t| {
        for (tenant, day, provider) in [(1, "2000-01-15", 1), (3, &today, 1), (1, &today, 99)] {
            let insert =
                "INSERT INTO ledger VALUES (?1, ?2, ?3, 1, 'other', 'x', 1, 0, 2, 3, 4, 5, 6000)";
            t.execute(insert, (tenant, day, provider))?;
        }
        Ok(())
    })
    .await;
    drop(gateway_state);

    let server = server.restart(|_| ()).await;
    drop(answer);
    let anna = server.connect("service/anna", true).await;
    let alice = server.connect("a/alice", true).await;
    let bob = server.connect("a/bob", false).await;
    let rows = gateway::usage(server.state(), 2).await;
    assert_eq!(rows[1]["estimated"], true, "{}", rows[1]);
    let mut expected = vec![line("a other/x", 1, 0, [2, 3, 4, 5, 6000])];
    expected.splice(0..0, summed("a", &rows));
    assert_eq!(invoiced(&anna, 3).await, expected);
    let sum = |field: &str| {
        let amounts = rows.iter().map(|row| row[field].as_i64());
        amounts.map(|n| n.expect("a number")).sum::<i64>()
    };
    let budget = sum("cost_nusd") / 1000; // in micro-USD
    let tokens_in = sum("tok_in") + sum("tok_cache_read") + sum("tok_cache_write");
    // The assignment had no limit when this was spent.
    let mut limited = terms(&json!("all"));
    limited["tokens_in"] = 1000.into();
    limited["tokens_out"] = 1000.into();
    for (limit, expected) in [(budget, 403), (budget + 1000, 200)] {
        limited["budget"] = limit.into();
        put(&anna, &path, &limited).await;
        let monthly = assigned(&alice).await[0]["monthly"].take();
        let used = [0, 1, 2].map(|n| &monthly[n]["used"]);
        assert_eq!(used, [budget, tokens_in, sum("tok_out")], "{monthly}");
        upstream.script(ok());
        let (status, body) = text(chat(&bob, "mini", "")).await;
        assert_eq!(status, expected, "{body}");
        assert_eq!(
            body.contains("monthly_limit_reached"),
            status == 403,
            "{body}"
        );
    }
    server.stop().await;
}

#[tokio::test]
async fn a_deleted_tenant_goes_once_its_use_is_in_the_ledger_and_stays_in_the_invoices() {
    let setup = Setup::start_with(|config| {
        // The folder does not wait for the export too.
        config.audit_file = None;
    })
    .await;
    let Setup {
        gateway,
        upstream,
        anna,
        b,
        ..
    } = &setup;
    setup.assign("b", json!({})).await;
    let bob = setup.bob("b", &setup.bert).await;
    break_ledger(&gateway.state).await;
    upstream.script(ok());
    assert_eq!(text(chat(&bob, "mini", "")).await.0, 200);
    let rows = gateway::usage(b, 1).await;

    let database = database_path(&b.shared.config, Realm::Tenant(2));
    let suspended = json!({"suspended": true});
    put(anna, "service/tenants/b/suspended", &suspended).await;
    {
        let mut deleted = pin!(delete(anna, "service/tenants/b"));
        let early = timeout(Duration::from_millis(500), &mut deleted).await;
        assert!(early.is_err(), "its use is not written yet");
        assert!(database.exists());
        repair_ledger(&gateway.state).await;
        deleted.await;
    }
    assert!(!database.exists());
    assert_eq!(invoiced(anna, 1).await, summed("b", &rows));
    setup.gateway.stop().await;
}

#[tokio::test]
async fn invoices_look_like_the_fixture_and_are_for_service_admins_only() {
    let setup = Setup::start().await;
    let Setup {
        gateway,
        anna,
        alice,
        ..
    } = &setup;
    let golden = fixture("invoices");
    write(&gateway.state, |t| {
        t.execute_batch(
            "UPDATE tenant SET slug = 'acme', name = 'ACME' WHERE id = 1;
             UPDATE tenant SET slug = 'globex', name = 'Globex', deleted_at = 1 WHERE id = 2;
             INSERT INTO ledger VALUES
               (1, '2026-12-31', 1, 1, 'openai', 'gpt-5-mini', 1, 1, 1, 1, 1, 1, 1),
               (1, '2027-01-01', 1, 1, 'openai', 'gpt-5-mini', 18000, 10, 41000000, 12000000, 0, 5000000, 103000000000),
               (1, '2027-01-31', 1, 1, 'openai', 'gpt-5-mini', 204, 2, 300000, 100000, 0, 412, 141620000),
               (1, '2027-02-01', 1, 1, 'openai', 'gpt-5-mini', 1, 1, 1, 1, 1, 1, 1),
               (2, '2027-01-15', 2, 2, 'mistral', 'mistral-large', 310, 0, 820000, 0, 0, 96000, 2216000000);",
        )?;
        Ok(())
    })
    .await;
    let january = "service/invoices?month=2027-01";
    assert_eq!(get(anna, january).await, golden);
    for (slug, expected) in [
        ("acme", json!([golden[0]])),
        ("globex", json!([golden[1]])),
        ("ghost", json!([])),
    ] {
        let path = format!("{january}&tenant={slug}");
        assert_eq!(get(anna, &path).await, expected, "{slug}");
    }

    write(&gateway.state, |t| {
        Ok(t.execute("UPDATE tenant SET name = '=1+1,\"x\"' WHERE id = 1", [])?)
    })
    .await;
    let path = "service/invoices.csv?month=2027-01";
    let expected = "month,tenant_id,tenant,name,provider,model,requests,estimated,tok_in,\
        tok_cache_read,tok_cache_write,tok_out,cost_nusd\r\n\
        2027-01,1,acme,\"'=1+1,\"\"x\"\"\",openai,gpt-5-mini,18204,12,41300000,12100000,0,5000412,\
        103141620000\r\n\
        2027-01,2,globex,Globex,mistral,mistral-large,310,0,820000,0,0,96000,2216000000\r\n";
    for (query, name, lines) in [
        ("", "invoices-2027-01.csv", 3),
        ("&tenant=acme", "invoices-2027-01-acme.csv", 2),
        ("&tenant=ghost", "invoices-2027-01-ghost.csv", 1),
    ] {
        let request = anna.request(Method::GET, &format!("/gatekeeper/api/{path}{query}"));
        let answer = request.send().await.expect("an answer");
        let disposition = format!(r#"attachment; filename="{name}""#);
        assert_eq!(answer.headers()["content-disposition"], disposition);
        let csv = answer.text().await.expect("a complete body");
        let expected: String = expected.split_inclusive("\r\n").take(lines).collect();
        assert_eq!(csv, expected, "{name}");
    }

    write(&gateway.state, |t| {
        t.execute_batch(
            "INSERT INTO tenant (id, slug, name, company, contact, email, note, created_at,
                                 suspended, public_only, deleted_at)
               VALUES (3, 'globex', 'New', '', '', '', '', 0, 0, 0, NULL),
                      (4, 'globex', 'Old', '', '', '', '', 0, 0, 0, 1);
             INSERT INTO ledger VALUES
               (3, '2027-01-15', 2, 2, 'mistral', 'mistral-large', 1, 0, 0, 0, 0, 0, 0),
               (4, '2027-01-15', 2, 2, 'mistral', 'mistral-large', 2, 0, 0, 0, 0, 0, 0);",
        )?;
        Ok(())
    })
    .await;
    let noon = "2027-01-15T03:00:00Z".parse::<Timestamp>().expect("a time");
    let noon = noon.as_millisecond();
    let path_of_day = format!("service/usage?from={noon}&to={}&group_by=tenant", noon + 1);
    let buckets = get(anna, &path_of_day).await;
    let buckets = buckets.as_array().expect("buckets").iter();
    let keys: Vec<_> = buckets.map(|b| json!([b["key"], b["requests"]])).collect();
    let deleted = "globex (deleted)";
    let expected = [
        json!(["globex", 1]),
        json!([deleted, 310]),
        json!([deleted, 2]),
    ];
    assert_eq!(keys, expected);

    for query in [
        "",
        "?month=2027",
        "?month=2027-13",
        "?month=2027-01-01",
        "?month=2027-01&tenant=a%22b",
    ] {
        let path = format!("service/invoices{query}");
        let answer = refused(anna, Method::GET, &path, "").await;
        assert_eq!(answer, (400, "invalid_request".to_owned()), "{query}");
    }
    let usage = "service/usage?from=0&to=1&group_by=tenant";
    for path in [january, path, usage] {
        let answer = refused(alice, Method::GET, path, "").await;
        assert_eq!(answer, (403, "service_admin_required".to_owned()), "{path}");
    }
    setup.gateway.stop().await;
}
