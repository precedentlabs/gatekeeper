//! The management API through real tunnels: who may call it, what a change does, and that every
//! answer has the shape of the golden fixtures in `ui/shared/fixtures`.

use std::{sync::Arc, time::Duration};

use api::{
    busy, change_and_leave, check_my_models, compact_fixture, create_group_grant, create_policies,
    insert, leave, publish_and_rename_a_model, raw_json, request, requests, seed_accounts,
    seed_catalog, send, send_and_leave, set_keys, shifted, sql, test_and_discover,
};
use futures_util::future::join_all;
use gatekeeper::{
    audit::{Kind, to_json},
    catalog::AuthStyle,
    proxy::balance::Lease,
    ssh::Timing,
    store::providers::{ApiKeyUpdate, EndpointUpdate},
};
use gk_client::tunnel::TunnelState;
use gk_policy::{BlockSettings, Qos};
use gk_proto::{
    crypto,
    invite::{Invite, InviteFor},
};
use harness::{
    Server, detail,
    gateway::{chat, ok, require_tokens, running, set_token, spawn, status, token_gateway},
    management::{ADMIN_ROUTES, call, delete, fixture, get, post, put, refused, user_change},
    new_key, refusal, until,
    upstream::{Reply, Upstream, gate},
    within,
};
use http::Method;
use jiff::{SignedDuration, Timestamp};
use russh::keys::{Algorithm, PrivateKey};
use serde_json::{Value, json};
use tokio::time::Instant;
use tokio_util::task::AbortOnDropHandle;
use tracing::subscriber::NoSubscriber;

/// Whether an audit event passes a filter.
type Matches = Box<dyn Fn(&Value) -> bool>;

#[cfg(test)]
pub mod harness;

#[cfg(test)]
pub mod api {
    use http::Method;
    use jiff::{Timestamp, tz::TimeZone};
    use rusqlite::{params_from_iter, types::Value as Sql};
    use serde_json::{Map, Value, json};
    use tokio::{
        io::{AsyncReadExt as _, AsyncWriteExt as _},
        net::TcpStream,
    };

    use super::harness::{
        Client, Server, holding, in_time,
        management::{fixture, get, post, put, refused},
        until,
        upstream::{Reply, Upstream},
    };

    /// Sends a request on a connection of its own; [`leave`] gives it up.
    pub async fn send(client: &Client, method: &str, path: &str, body: &str) -> TcpStream {
        let request = format!(
            "{method} /gatekeeper/api/{path} HTTP/1.1\r\nHost: localhost\r\n\
             x-gatekeeper-csrf: 1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        );
        let address = client.tunnel.local_addr().expect("bound");
        let mut socket = TcpStream::connect(address).await.expect("connects");
        socket.write_all(request.as_bytes()).await.expect("sent");
        socket
    }

    /// Goes away without waiting for the answer. Returns once the server has given the request up,
    /// with what it answered before that.
    pub async fn leave(mut socket: TcpStream) -> String {
        socket.shutdown().await.expect("closes its side");
        let mut answer = String::new();
        in_time("the server's end", socket.read_to_string(&mut answer))
            .await
            .expect("readable");
        answer
    }

    /// [`send`] and [`leave`] at once.
    pub async fn send_and_leave(client: &Client, method: &str, path: &str, body: &str) -> String {
        let socket = send(client, method, path, body).await;
        // A round trip through the same tunnel, without the database: the server has most likely
        // begun the request.
        get(client, "me/models").await;
        leave(socket).await
    }

    /// Makes a change whose sender goes away after it was begun and before it is committed.
    /// `is_done` asks the database for it.
    pub async fn change_and_leave(
        server: &Server,
        sender: &Client,
        (method, path, body): (&str, &str, &str),
        is_done: &'static str,
    ) {
        until("a change that was begun and then given up", async || {
            // Until the request is given up, the change cannot commit.
            let writer = holding(server.state());
            let answer = send_and_leave(sender, method, path, body).await;
            assert_eq!(answer, "", "{path}: given up before it was answered");
            drop(writer);
            // Runs behind the change, if it was begun at all.
            let done = server
                .write(move |t| Ok(t.query_row(is_done, [], |row| row.get::<_, bool>(0))?))
                .await;
            done.then_some(())
        })
        .await;
    }

    /// The objects of an array without the fields that are not columns of their table.
    fn rows(objects: &Value, no_columns: &[&str]) -> Value {
        let mut rows = objects.clone();
        for row in rows.as_array_mut().expect("an array") {
            let row = row.as_object_mut().expect("an object");
            row.retain(|name, _| !no_columns.contains(&name.as_str()));
        }
        rows
    }

    /// Moves every time under these names by `by` milliseconds.
    pub fn shifted(mut value: Value, names: &[&str], by: i64) -> Value {
        match &mut value {
            Value::Array(values) => {
                for value in values {
                    *value = shifted(value.take(), names, by);
                }
            }
            Value::Object(fields) => {
                for (name, value) in fields {
                    *value = match value.as_i64() {
                        Some(time) if names.contains(&name.as_str()) => (time + by).into(),
                        _ => shifted(value.take(), names, by),
                    };
                }
            }
            _ => {}
        }
        value
    }

    /// Reads raw JSON bytes of a GET route and checks its headers.
    pub async fn raw_json(client: &Client, path: &str) -> String {
        let url = format!("/gatekeeper/api/{path}");
        let res = client.request(Method::GET, &url).send().await.expect("ok");
        assert_eq!(res.status(), 200, "{path}");
        assert_eq!(res.headers()["content-type"], "application/json");
        assert_eq!(res.headers()["x-content-type-options"], "nosniff");
        assert_eq!(res.headers()["cache-control"], "no-store");
        res.text().await.expect("text")
    }

    /// Compacts a golden fixture in its own field order, shifting its millisecond timestamps.
    pub fn compact_fixture(raw: &str, by: i64) -> String {
        let line = |l: &str| {
            let Some((key, rest)) = l.trim().split_once(": ") else {
                return l.trim().to_owned();
            };
            let (val, end) = rest.strip_suffix(',').map_or((rest, ""), |v| (v, ","));
            let shifted = val.parse::<i64>().ok().filter(|_| val.len() == 13);
            shifted.map_or_else(
                || format!("{key}:{val}{end}"),
                |ms| format!("{key}:{}{end}", ms + by),
            )
        };
        raw.lines().map(line).collect()
    }

    fn column(value: Value) -> Sql {
        match value {
            Value::Null => Sql::Null,
            Value::Bool(value) => Sql::Integer(value.into()),
            Value::Number(number) => number.as_i64().map_or_else(
                || Sql::Real(number.as_f64().expect("a number")),
                Sql::Integer,
            ),
            Value::String(text) => Sql::Text(text),
            json @ (Value::Array(_) | Value::Object(_)) => Sql::Text(json.to_string()),
        }
    }

    /// Inserts each object of the array as a row, its fields being the columns.
    pub async fn insert(server: &Server, table: &'static str, rows: Value) {
        let Value::Array(rows) = rows else {
            panic!("rows of {table}")
        };
        server
            .write(move |t| {
                for row in rows {
                    let row: Map<String, Value> = serde_json::from_value(row).expect("an object");
                    let (columns, values): (Vec<_>, Vec<_>) = row.into_iter().unzip();
                    let marks = vec!["?"; columns.len()].join(",");
                    let columns = columns.join(",");
                    t.execute(
                        &format!("INSERT INTO {table} ({columns}) VALUES ({marks})"),
                        params_from_iter(values.into_iter().map(column)),
                    )?;
                }
                Ok(())
            })
            .await;
    }

    pub async fn sql(server: &Server, statements: &'static str) {
        server
            .write(move |t| Ok(t.execute_batch(statements)?))
            .await;
    }

    /// The users and groups of `users.json` and `groups.json`. alice exists and is user 1.
    pub async fn seed_accounts(server: &Server) {
        let mut users = rows(&fixture("users"), &["group_ids"]);
        let alice = users.as_array_mut().expect("users").remove(0);
        server
            .write(move |t| {
                Ok(t.execute(
                    "UPDATE user SET display_name = ?1, created_at = ?2 WHERE id = 1",
                    [&alice["display_name"], &alice["created_at"]].map(|v| column(v.clone())),
                )?)
            })
            .await;
        insert(server, "user", users).await;
        let groups = fixture("groups");
        insert(server, "grp", rows(&groups, &["user_ids"])).await;
        for group in groups.as_array().expect("groups") {
            let users = group["user_ids"].as_array().expect("ids").iter();
            let members = users.map(|id| json!({"group_id": group["id"], "user_id": id}));
            insert(server, "grp_member", members.collect()).await;
        }
    }

    /// The providers, endpoints, models and prices of the fixtures, in force.
    pub async fn seed_catalog(server: &Server) {
        let state = server.state();
        let providers = fixture("providers");
        insert(
            server,
            "provider",
            rows(&providers, &["tokens_missing", "waiting", "endpoints"]),
        )
        .await;
        let providers = providers.as_array().expect("providers").iter();
        for endpoint in providers.flat_map(|p| p["endpoints"].as_array().expect("endpoints")) {
            let shown = ["has_api_key", "running", "health", "discovered"];
            let mut stored = rows(&json!([endpoint]), &shown);
            if endpoint["has_api_key"] == true {
                let id = endpoint["id"].as_i64().expect("an id");
                let sealed = state
                    .cipher
                    .seal(gatekeeper::seal::Owner::Endpoint(id), "sk-stored")
                    .expect("seals");
                stored[0]["api_key_enc"] = sealed.into();
            }
            insert(server, "endpoint", stored).await;
            let mut discovered = endpoint["discovered"].clone();
            for model in discovered.as_array_mut().expect("models") {
                model["endpoint_id"] = endpoint["id"].clone();
            }
            insert(server, "discovered_model", discovered).await;
        }
        let models = fixture("models");
        insert(server, "model", rows(&models, &["endpoints", "unpriced"])).await;
        let models = models.as_array().expect("models").iter();
        let served = models.flat_map(|model| {
            let endpoints = model["endpoints"].as_array().expect("endpoints").iter();
            endpoints.map(|endpoint| {
                let mut row = endpoint.clone();
                row["model_id"] = model["id"].clone();
                row
            })
        });
        insert(server, "model_endpoint", served.collect()).await;
        state.reload().await.expect("reloads");
    }

    /// Creates the two policies of the fixtures through the API and returns `policies.json` with
    /// the ids and versions that the server gave them.
    pub async fn create_policies(admin: &Client) -> Value {
        let mut policies = fixture("policies");
        for policy in policies.as_array_mut().expect("policies") {
            let mut new = policy.clone();
            let fields = new.as_object_mut().expect("a policy");
            fields.remove("id");
            fields.remove("version");
            let created = post(admin, "admin/policies", &new).await;
            assert_eq!(created["version"], 1);
            policy["id"] = created["id"].clone();
            policy["version"] = created["version"].clone();
            assert_eq!(&created, policy);
        }
        policies
    }

    /// Gives the user's keys, oldest first, the fields of these fixture keys, with all times moved
    /// by `shift`. The fingerprints are not those of the keys: a connection stays up all the same.
    pub async fn set_keys(server: &Server, user_id: i64, keys: &Value, shift: i64) {
        let keys = keys.as_array().expect("keys").clone();
        server
            .write(move |t| {
                for (n, key) in (0_i64..).zip(keys) {
                    t.execute(
                        "UPDATE user_key SET name = ?3, fingerprint = ?4, is_admin = ?5, \
                         created_at = ?6, last_used_at = ?7 WHERE id = \
                         (SELECT id FROM user_key WHERE user_id = ?1 ORDER BY id LIMIT 1 OFFSET ?2)",
                        rusqlite::params![
                            user_id,
                            n,
                            key["name"].as_str(),
                            key["fingerprint"].as_str(),
                            key["is_admin"].as_bool(),
                            key["created_at"].as_i64().map(|at| at + shift),
                            key["last_used_at"].as_i64().map(|at| at + shift),
                        ],
                    )?;
                }
                Ok(())
            })
            .await;
    }

    /// Occupies as many threads of the blocking pool until the returned senders are dropped.
    pub async fn busy(threads: usize) -> Vec<std::sync::mpsc::Sender<()>> {
        let mut releases = Vec::new();
        for _ in 0..threads {
            let (release, held) = std::sync::mpsc::channel();
            let (start, started) = tokio::sync::oneshot::channel();
            tokio::task::spawn_blocking(move || {
                let _ = start.send(());
                // Fails when the sender is dropped.
                let _ = held.recv();
            });
            in_time("a free thread", started).await.expect("it runs");
            releases.push(release);
        }
        releases
    }

    pub fn now() -> i64 {
        Timestamp::now().as_millisecond()
    }

    /// The `usage` row of the `n`th request after `at`. alice is user 1.
    pub fn request(user: i64, at: i64, n: i64) -> Value {
        let name = if user == 1 { "alice" } else { "bob" };
        json!({"ts": at + n, "user_id": user, "username": name, "key_id": 1,
               "model_id": 1 + n % 2, "model_name": format!("model-{}", n % 2),
               "provider_name": "p", "api": "chat", "status": 200, "duration_ms": 1,
               "queued_ms": 0, "tok_in": 0, "tok_cache_read": 0, "tok_cache_write": 0,
               "tok_out": 0, "cost_nusd": 0, "estimated": false, "conn_id": 1,
               "ip": "192.0.2.1", "bytes_in": 1, "bytes_out": 1, "global": false})
    }

    /// The rows of as many requests as a fixture bucket counts, whose sums are those of the
    /// bucket: the first row holds all of them.
    pub fn requests(user: i64, at: i64, bucket: &Value) -> Value {
        let count = bucket["requests"].as_i64().expect("a count");
        let mut rows: Vec<Value> = (0..count).map(|n| request(user, at, n)).collect();
        for sum in [
            "queued_ms",
            "tok_in",
            "tok_cache_read",
            "tok_cache_write",
            "tok_out",
            "cost_nusd",
        ] {
            rows[0][sum] = bucket[sum].clone();
        }
        rows.into()
    }

    /// alice joins the batch group of the second of the fixtures' policies, whose window then
    /// opens in two hours, and has used what `my_models.json` shows.
    pub async fn check_my_models(server: &Server, admin: &Client, night: &Value) {
        let state = server.state();
        let group = json!({"name": "batch", "add_user_ids": [1], "remove_user_ids": []});
        put(admin, "admin/groups/2", &group).await;
        let now = Timestamp::now();
        let hour = (now.to_zoned_datetime(TimeZone::UTC).hour() + 2) % 24;
        let opens_at = (now.as_second() / 3600 + 2) * 3_600_000;
        let mut night = night.clone();
        assert_eq!(
            night["blocks"][0]["id"],
            "7e2d1c34-8b6a-4c1d-8f2e-6a9b0c5d0001"
        );
        night["blocks"][0]["settings"]["windows"] = json!([{
            "days": ["mon", "tue", "wed", "thu", "fri", "sat", "sun"],
            "from": format!("{hour:02}:00"),
            "to": format!("{:02}:00", (hour + 1) % 24),
        }]);
        let path = format!("admin/policies/{}", night["id"].as_str().expect("an id"));
        put(admin, &path, &night).await;

        let live = state.live.load_full();
        let claude = live
            .catalog
            .by_name("claude-sonnet-4-5")
            .expect("published");
        let admit = || {
            live.policy
                .admit(&state.counters, 1, claude.id, None, Timestamp::now())
                .expect("allowed")
        };
        let _running = admit();
        for _ in 0..11 {
            drop(admit());
        }
        let raw = include_str!("../../../ui/shared/fixtures/my_models.json")
            .replace("1798491600000", &opens_at.to_string());
        assert_eq!(raw_json(admin, "me/models").await, compact_fixture(&raw, 0));
    }

    /// Endpoint 1, which `upstream` stands for, is tested and asked for its models. Returns the
    /// endpoint as the discovery answers it.
    pub async fn test_and_discover(admin: &Client, upstream: &Upstream, api_key: &str) -> Value {
        upstream.script_list(Reply::default().head(401, &[]).send("upstream text"));
        let test = post(admin, "admin/endpoints/1/test", &json!({})).await;
        let seen = upstream.take_seen();
        assert_eq!(
            seen[0].headers["authorization"].to_str().expect("text"),
            format!("Bearer {api_key}")
        );
        assert!(test["duration_ms"].is_u64(), "{test}");
        let mut expected = fixture("endpoint_test");
        expected["status"] = 401.into();
        expected["duration_ms"] = test["duration_ms"].clone();
        assert_eq!(test, expected);
        upstream.script_list(
            Reply::default()
                .head(200, &[("content-type", "application/json")])
                .send(r#"{"data":[{"id":"qwen"}]}"#),
        );
        let discovered = post(admin, "admin/endpoints/1/discover", &json!({})).await;
        assert_eq!(discovered["discovered"][0]["upstream_name"], "qwen");
        upstream.script_list(Reply::default().disconnect());
        let test = post(admin, "admin/endpoints/1/test", &json!({})).await;
        assert_eq!(
            (&test["reachable"], &test["status"]),
            (&json!(false), &Value::Null)
        );
        discovered
    }

    /// A model of endpoint 1 of provider 1.
    pub async fn publish_and_rename_a_model(admin: &Client) {
        let mut model = json!({
            "public_name": "qwen", "display_name": " Qwen ", "description": " For code. ",
            "published": true, "endpoints": [{"endpoint_id": 1, "upstream_name": "qwen"}],
        });
        let mut new = model.clone();
        new["provider_id"] = 1.into();
        let created = post(admin, "admin/models", &new).await;
        assert_eq!(
            (
                &created["display_name"],
                &created["description"],
                &created["unpriced"]
            ),
            (&json!("Qwen"), &json!("For code."), &json!(true))
        );
        let long = "\u{e9}".repeat(1001);
        for (field, value) in [
            ("display_name", "a\u{202e}b"),
            ("description", "a\u{202e}b"),
            ("description", "a\nb"),
            ("description", &long),
        ] {
            for (method, path) in [
                (Method::POST, "admin/models"),
                (Method::PUT, "admin/models/1"),
            ] {
                let mut wrong = new.clone();
                wrong["public_name"] = "other".into();
                wrong[field] = value.into();
                let answer = refused(admin, method.clone(), path, &wrong.to_string()).await;
                let expected = (400, "invalid_request".to_owned());
                assert_eq!(answer, expected, "{method} {field} {value:?}");
            }
        }
        model["display_name"] = "Qwen 3".into();
        let longest = "\u{e9}".repeat(1000);
        model["description"] = format!(" {longest} ").into();
        let changed = put(admin, "admin/models/1", &model).await;
        assert_eq!(changed["display_name"], "Qwen 3");
        assert_eq!(changed["description"], longest);
    }

    /// The group `team` of alice may use every model of openai, 7 times a minute.
    pub async fn create_group_grant(admin: &Client) {
        post(
            admin,
            "admin/groups",
            &json!({"name": "team", "user_ids": [1]}),
        )
        .await;
        let settings = |all_models: bool, rpm: Value| {
            json!({"rpm": rpm, "concurrency": null, "windows": null, "qos": null,
                   "budget": null, "tokens_in": null, "tokens_out": null,
                   "all_models": all_models, "counting": "per_member"})
        };
        let policy = json!({
            "name": "team", "timezone": "UTC", "enabled": true, "sort": 0,
            "blocks": [
                {"id": "00000000-0000-0000-0000-000000000001", "kind": "group", "group_id": 1,
                 "settings": settings(false, json!(7)), "x": 0.0, "y": 0.0},
                {"id": "00000000-0000-0000-0000-000000000002", "kind": "provider",
                 "provider_id": 1, "settings": settings(true, Value::Null), "x": 0.0, "y": 0.0},
            ],
            "edges": [{"from": "00000000-0000-0000-0000-000000000001",
                       "to": "00000000-0000-0000-0000-000000000002"}],
        });
        post(admin, "admin/policies", &policy).await;
    }
}

#[tokio::test]
async fn only_an_admin_key_reaches_the_admin_routes() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let bob = server.connect("bob", false).await;
    let unknown = [(Method::GET, "nothing"), (Method::PATCH, "users")];
    for (method, path) in ADMIN_ROUTES.into_iter().chain(unknown) {
        let path = format!("admin/{path}");
        let answer = refused(&bob, method.clone(), &path, "{}").await;
        let expected = (403, "admin_key_required".to_owned());
        assert_eq!(answer, expected, "{method} {path}");
    }
    let (status, answer) = call(&admin, Method::GET, "admin/nothing", None).await;
    assert_eq!(
        (status, &answer["error"]["code"]),
        (404, &json!("not_found"))
    );
    for path in [
        "me",
        "me/models",
        "me/tokens",
        "me/usage?from=0&to=1&bucket=day",
    ] {
        get(&bob, path).await;
    }
    let keys = get(&bob, "me/keys").await;
    assert_eq!(keys.as_array().map(Vec::len), Some(1), "only the own one");
    assert_eq!(keys[0]["id"], get(&bob, "me").await["key_id"]);
    let denied = &server.audited(Kind::AdminDenied, 1).await[0];
    assert_eq!(denied.username.as_deref(), Some("bob"));
    assert_eq!(
        detail(denied),
        json!({"method": "GET", "path": "/gatekeeper/api/admin/users"})
    );
    server.stop().await;
}

#[tokio::test]
async fn accounts_look_like_the_fixtures() {
    let server = Server::start().await;
    server.add_key("alice", &new_key(), false).await;
    let admin = server.connect("alice", true).await;
    server.audited(Kind::LoginAccepted, 1).await;
    seed_accounts(&server).await;
    let mut me = fixture("me");
    me["organization"] = json!({"slug": "a", "name": "Tenant a"});
    assert_eq!(get(&admin, "me").await, me);
    let users = fixture("users");
    assert_eq!(get(&admin, "admin/users").await, users);
    let groups = fixture("groups");
    assert_eq!(get(&admin, "admin/groups").await, groups);

    let keys = fixture("user_keys");
    set_keys(&server, 1, &keys, 0).await;
    assert_eq!(get(&admin, "me/keys").await, keys);
    assert_eq!(get(&admin, "admin/users/1/keys").await, keys);

    let before = Timestamp::now();
    let created = post(&admin, "admin/users/2/invites", &json!({"is_admin": false})).await;
    let invite = Invite::decode(created["invite"].as_str().expect("an invite")).expect("valid");
    let InviteFor::Person { username, is_admin } = &invite.kind else {
        panic!("for one person")
    };
    assert_eq!(
        (&*invite.tenant, &**username, *is_admin),
        ("a", "bob", false)
    );
    let expires = created["expires_at"].as_i64().expect("a time");
    let valid_for = SignedDuration::from_hours(72);
    assert!(expires >= (before + valid_for).as_millisecond());
    assert!(expires <= (Timestamp::now() + valid_for).as_millisecond());
    let shape = fixture("invite_created");
    let names = |value: &Value| {
        let fields = value.as_object().expect("an object");
        fields.keys().cloned().collect::<Vec<_>>()
    };
    assert_eq!(names(&created), names(&shape));
    // Only the answer that created it has the invite.
    let invite_text = created["invite"].as_str().expect("an invite");
    for path in ["admin/users", "admin/audit", "admin/access-review"] {
        let answer = get(&admin, path).await.to_string();
        assert!(!answer.contains(invite_text), "{path}: {answer}");
        assert!(!answer.contains("code"), "{path}: {answer}");
    }
    server.stop().await;
}

#[tokio::test]
async fn accounts_are_managed_and_their_rules_hold() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let team = post(
        &admin,
        "admin/groups",
        &json!({"name": " team ", "user_ids": [1]}),
    )
    .await;
    assert_eq!(team, json!({"id": 1, "name": "team", "user_ids": [1]}));
    let new =
        json!({"username": "bob", "display_name": " Bob ", "ends_at": null, "group_ids": [1]});
    let bob = post(&admin, "admin/users", &new).await;
    assert_eq!(
        (&bob["id"], &bob["display_name"], &bob["group_ids"]),
        (&json!(2), &json!("Bob"), &json!([1]))
    );

    let (status, answer) = call(
        &admin,
        Method::POST,
        "admin/users",
        Some(r#"{"username":"=cmd","display_name":"","ends_at":null,"group_ids":[]}"#),
    )
    .await;
    assert_eq!(status, 400);
    let message = answer["error"]["message"].as_str().expect("a message");
    assert!(message.contains("a-z, 0-9"), "{message}");
    let long = "x".repeat(101);
    for name in [long.as_str(), "a\u{202e}b", "a\nb"] {
        let body =
            json!({"username": "eve", "display_name": name, "ends_at": null, "group_ids": []})
                .to_string();
        let answer = refused(&admin, Method::POST, "admin/users", &body).await;
        assert_eq!(answer, (400, "invalid_request".to_owned()), "{name:?}");
        let body = json!({"display_name": name, "enabled": true, "ends_at": null, "group_ids": []})
            .to_string();
        let answer = refused(&admin, Method::PUT, "admin/users/2", &body).await;
        assert_eq!(answer.0, 400, "{name:?}");
    }

    let other = json!({"name": "other", "user_ids": []});
    post(&admin, "admin/groups", &other).await;
    let taken = refused(&admin, Method::POST, "admin/groups", &other.to_string()).await;
    assert_eq!(taken, (409, "name_taken".to_owned()));
    let renamed = put(
        &admin,
        "admin/groups/2",
        &json!({"name": "rest", "add_user_ids": [2], "remove_user_ids": []}),
    )
    .await;
    assert_eq!(renamed["user_ids"], json!([2]));
    delete(&admin, "admin/groups/2").await;

    let public = |key: &PrivateKey| key.public_key().to_openssh().expect("encodes");
    let weak = PrivateKey::random(&mut rand::rng(), Algorithm::Ed25519).expect("supported");
    for (public_key, code) in [
        (public(&weak), "unsupported_key_type"),
        ("ssh-rsa AAAA".to_owned(), "invalid_request"),
        ("not a key".to_owned(), "invalid_request"),
    ] {
        let body = json!({"name": "x", "is_admin": false, "public_key": public_key}).to_string();
        let answer = refused(&admin, Method::POST, "admin/users/2/keys", &body).await;
        assert_eq!(answer, (400, code.to_owned()), "{public_key}");
    }
    let key = new_key();
    let pasted = json!({"name": "desk", "is_admin": false, "public_key": public(&key)});
    let added = post(&admin, "admin/users/2/keys", &pasted).await;
    let fingerprint = crypto::fingerprint(key.public_key()).to_string();
    assert_eq!(
        (&added["name"], &added["fingerprint"]),
        (&json!("desk"), &json!(fingerprint))
    );
    let desk = server.client("bob", key);
    desk.connected().await;
    let path = format!("admin/users/2/keys/{}", added["id"]);
    // A key of someone else is not found under this user.
    let elsewhere = format!("admin/users/1/keys/{}", added["id"]);
    let change = r#"{"name":"desk","is_admin":true}"#;
    for method in [Method::PUT, Method::DELETE] {
        let answer = refused(&admin, method.clone(), &elsewhere, change).await;
        assert_eq!(answer, (404, "not_found".to_owned()), "{method}");
    }
    let answer = refused(&admin, Method::DELETE, "admin/users/nobody", "").await;
    assert_eq!(answer, (404, "not_found".to_owned()));
    // A new name alone keeps the connection, admin rights do not.
    put(&admin, &path, &json!({"name": "tower", "is_admin": false})).await;
    put(&admin, &path, &json!({"name": "tower", "is_admin": true})).await;
    let closed = server.audited(Kind::ConnectionClosed, 1).await;
    assert_eq!(closed.len(), 1);
    assert_eq!(closed[0].username.as_deref(), Some("bob"));
    server.stop().await;
}

#[tokio::test]
async fn a_group_rename_keeps_members_who_joined() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    post(
        &admin,
        "admin/groups",
        &json!({"name": "team", "user_ids": []}),
    )
    .await;
    for username in ["bob", "carol"] {
        let joined = json!({
            "username": username, "display_name": "", "ends_at": null, "group_ids": [1],
        });
        post(&admin, "admin/users", &joined).await;
    }
    let renamed = put(
        &admin,
        "admin/groups/1",
        &json!({"name": "core", "add_user_ids": [], "remove_user_ids": []}),
    )
    .await;
    assert_eq!(renamed["user_ids"], json!([2, 3]));
    let updated = put(
        &admin,
        "admin/groups/1",
        &json!({"name": "core", "add_user_ids": [1], "remove_user_ids": [99]}),
    )
    .await;
    assert_eq!(updated["user_ids"], json!([1, 2, 3]));
    server.stop().await;
}

#[tokio::test]
async fn the_last_admin_key_stays() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    for (method, path, body) in [
        (
            Method::PUT,
            "admin/users/1",
            r#"{"display_name":"","enabled":false,"ends_at":null,"group_ids":[]}"#,
        ),
        (
            Method::PUT,
            "admin/users/1",
            r#"{"display_name":"","enabled":true,"ends_at":4102444800000,"group_ids":[]}"#,
        ),
        (Method::DELETE, "admin/users/1", ""),
        (
            Method::PUT,
            "admin/users/1/keys/1",
            r#"{"name":"laptop","is_admin":false}"#,
        ),
        (Method::DELETE, "admin/users/1/keys/1", ""),
    ] {
        let answer = refused(&admin, method.clone(), path, body).await;
        assert_eq!(
            answer,
            (409, "last_admin_key".to_owned()),
            "{method} {path}"
        );
    }
    assert_eq!(get(&admin, "me").await["role"], "admin");
    server.stop().await;
}

#[tokio::test]
async fn disabling_and_deleting_cut_the_tunnel_at_once() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let names = ["disabled", "deleted", "keyless"];
    let _clients = join_all(names.map(|name| server.connect(name, false))).await;
    let disable = user_change(false, None);
    for (n, name) in (1..).zip(names) {
        let id = server.user(name).await;
        let path = format!("admin/users/{id}");
        match name {
            "disabled" => drop(put(&admin, &path, &disable).await),
            "deleted" => delete(&admin, &path).await,
            _ => {
                let key = get(&admin, &format!("{path}/keys")).await[0]["id"].clone();
                delete(&admin, &format!("{path}/keys/{key}")).await;
            }
        }
        let closed = server.audited(Kind::ConnectionClosed, n).await;
        assert_eq!(closed.len(), n, "{name}");
        assert_eq!(closed[n - 1].username.as_deref(), Some(name));
    }
    server.stop().await;
}

#[tokio::test]
async fn an_end_date_is_a_time_or_null_and_always_said() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let bob = format!("admin/users/{}", server.user("bob").await);
    for ends_at in ["", r#""ends_at":9223372036854775807,"#] {
        for (method, path, body) in [
            (
                Method::POST,
                "admin/users",
                format!(r#"{{"username":"eve","display_name":"",{ends_at}"group_ids":[]}}"#),
            ),
            (
                Method::PUT,
                &bob,
                format!(r#"{{"display_name":"","enabled":true,{ends_at}"group_ids":[]}}"#),
            ),
        ] {
            let answer = refused(&admin, method, path, &body).await;
            assert_eq!(answer, (400, "invalid_request".to_owned()), "{body}");
        }
    }
    server.stop().await;
}

#[tokio::test]
async fn a_tunnel_closes_when_the_access_of_its_user_ends() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let _bob = server.connect("bob", false).await;
    let _carol = server.connect("carol", false).await;
    let [bob, carol] = [server.user("bob").await, server.user("carol").await];
    let until_then = async |user: i64, end: i64| {
        let change = user_change(true, Some(end));
        let saved = put(&admin, &format!("admin/users/{user}"), &change).await;
        assert_eq!(saved["ends_at"], end);
    };

    // The tunnel was opened without an end date, so the new one has to reach it.
    let end = (Timestamp::now() + SignedDuration::from_secs(2)).as_millisecond();
    until_then(bob, end).await;
    let closed = server.audited(Kind::ConnectionClosed, 1).await;
    assert!(Timestamp::now().as_millisecond() >= end, "not before");
    assert_eq!(closed[0].username.as_deref(), Some("bob"));
    assert_eq!(detail(&closed[0])["reason"], "access_ended");
    let refused = server.audited(Kind::LoginRefused, 1).await;
    assert_eq!(detail(&refused[0])["reason"], "access_ended");

    // A date that has passed already closes at once.
    until_then(carol, 1).await;
    let closed = server.audited(Kind::ConnectionClosed, 2);
    let closed = within(Duration::from_secs(1), "carol's tunnel", closed).await;
    assert_eq!(detail(&closed[1])["reason"], "access_ended");

    let review = get(&admin, "admin/access-review").await;
    let users = review["users"].as_array().expect("users").iter();
    let enabled: Vec<_> = users.map(|user| user["enabled"].as_bool()).collect();
    assert_eq!(enabled, [Some(true), Some(false), Some(false)]);
    server.stop().await;
}

#[tokio::test]
async fn a_change_takes_effect_when_its_sender_leaves_at_once() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let _bob = server.connect("bob", false).await;
    let _carol = server.connect("carol", false).await;
    let boss = server.connect("boss", true).await;
    let ids = [
        server.user("bob").await,
        server.user("carol").await,
        server.user("boss").await,
    ];
    let [bob, carol, own] = ids;
    let key = async |user: i64| {
        let path = format!("admin/users/{user}/keys");
        let keys = get(&admin, &path).await;
        format!("{path}/{}", keys[0]["id"])
    };
    let disable = user_change(false, None).to_string();
    for (n, sender, method, path, body, is_done) in [
        (
            1,
            &admin,
            "PUT",
            format!("admin/users/{bob}"),
            disable.as_str(),
            "SELECT NOT enabled FROM user WHERE username = 'bob'",
        ),
        (
            2,
            &admin,
            "DELETE",
            key(carol).await,
            "",
            "SELECT count(*) = 0 FROM user_key JOIN user ON user.id = user_id \
             WHERE username = 'carol'",
        ),
        (
            3,
            &boss,
            "PUT",
            key(own).await,
            r#"{"name":"laptop","is_admin":false}"#,
            "SELECT NOT is_admin FROM user_key JOIN user ON user.id = user_id \
             WHERE username = 'boss'",
        ),
    ] {
        change_and_leave(&server, sender, (method, &path, body), is_done).await;
        let closed = server.audited(Kind::ConnectionClosed, n).await;
        assert_eq!(closed.len(), n, "{method} {path}");
        assert_eq!(closed[n - 1].user_id, Some(ids[n - 1]), "{method} {path}");
    }
    server.stop().await;
}

#[tokio::test]
async fn a_change_that_does_not_come_into_force_is_logged_although_its_sender_has_left() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let dir = tempfile::tempdir().expect("temp dir");
    let path = dir.path().join("log");
    let file = tokio::fs::File::create(&path).await.expect("a new file");
    // Else a thread of another test, which has no log, could turn a span off for all threads.
    let _ = tracing::subscriber::set_global_default(NoSubscriber::default());
    let subscriber = tracing_subscriber::fmt()
        .with_ansi(false)
        .with_writer(file.into_std().await)
        .finish();
    let _logging = tracing::subscriber::set_default(subscriber);
    // As if the block was damaged.
    sql(
        &server,
        "INSERT INTO policy VALUES ('00000000-0000-0000-0000-000000000001', 'p', 'UTC', 1, 0, 1);
         INSERT INTO policy_block (id, policy_id, kind, user_id, settings, x, y)
         VALUES ('00000000-0000-0000-0000-000000000002', '00000000-0000-0000-0000-000000000001',
                 'user', 1, '{', 0, 0)",
    )
    .await;
    let change = (
        "POST",
        "admin/providers",
        r#"{"name":"p","per_user_token":false,"tokens_on_new_host":null}"#,
    );
    let is_done = "SELECT EXISTS (SELECT 1 FROM provider)";
    change_and_leave(&server, &admin, change, is_done).await;
    until("a line in the log", async || {
        let log = tokio::fs::read_to_string(&path).await.expect("readable");
        let line = log
            .lines()
            .find(|line| line.contains("a change is stored but not in force"))?;
        assert!(line.contains("realm{name=a}"), "{line}");
        Some(())
    })
    .await;
    server.stop().await;
}

#[tokio::test]
async fn admins_who_end_their_own_connection_get_the_answer_first() {
    let server = Server::start().await;
    let _root = server.connect("root", true).await;
    for name in ["demoted", "keyless", "disabled", "deleted"] {
        let key = new_key();
        let key_id = server.add_key(name, &key, true).await;
        let own = server.client(name, Arc::clone(&key));
        let other = server.client(name, key);
        own.connected().await;
        other.connected().await;
        let user = format!("admin/users/{}", server.user(name).await);
        let key = format!("{user}/keys/{key_id}");
        // Each of these fails without a complete answer.
        match name {
            "demoted" => {
                let change = json!({"name": "laptop", "is_admin": false});
                assert_eq!(put(&own, &key, &change).await["is_admin"], false);
            }
            "keyless" => delete(&own, &key).await,
            "disabled" => {
                let change = user_change(false, None);
                assert_eq!(put(&own, &user, &change).await["enabled"], false);
            }
            _ => delete(&own, &user).await,
        }
        // Both tunnels of this user. A demoted key logs in again, so only the first two count.
        let conns = async |kind| {
            let entries = server.audit(kind).await.into_iter();
            let own = entries.filter(|entry| entry.username.as_deref() == Some(name));
            let mut ids: Vec<_> = own.take(2).map(|entry| entry.conn_id).collect();
            ids.sort_unstable();
            (ids.len() == 2).then_some(ids)
        };
        let closed = until(name, async || conns(Kind::ConnectionClosed).await);
        assert_eq!(
            Some(closed.await),
            conns(Kind::LoginAccepted).await,
            "{name}"
        );
    }
    server.stop().await;
}

#[tokio::test]
async fn an_admin_who_lost_the_rights_changes_nothing_before_the_connection_ends() {
    let server = Server::start().await;
    // As if the change that takes the rights away was just committed.
    for (n, name, revoke) in [
        (
            1,
            "demoted",
            "UPDATE user_key SET is_admin = 0 \
             WHERE user_id = (SELECT id FROM user WHERE username = 'demoted')",
        ),
        (
            2,
            "keyless",
            "DELETE FROM user_key \
             WHERE user_id = (SELECT id FROM user WHERE username = 'keyless')",
        ),
        (
            3,
            "disabled",
            "UPDATE user SET enabled = 0 WHERE username = 'disabled'",
        ),
    ] {
        let admin = server.connect(name, true).await;
        let path = format!("admin/users/{}/keys", server.user(name).await);
        sql(&server, revoke).await;
        let public_key = new_key().public_key().to_openssh().expect("encodes");
        let backdoor = json!({"name": "backdoor", "is_admin": true, "public_key": public_key});
        let answer = refused(&admin, Method::POST, &path, &backdoor.to_string()).await;
        assert_eq!(answer, (403, "admin_key_required".to_owned()), "{name}");
        let is_added = "SELECT EXISTS (SELECT 1 FROM user_key WHERE name = 'backdoor')";
        let is_added = server
            .write(move |t| Ok(t.query_row(is_added, [], |row| row.get::<_, bool>(0))?))
            .await;
        assert!(!is_added, "{name}");
        let denied = server.audited(Kind::AdminDenied, n).await;
        assert_eq!(denied.len(), n, "{name}");
        assert_eq!(denied[n - 1].username.as_deref(), Some(name));
        let expected = json!({"method": "POST", "path": format!("/gatekeeper/api/{path}")});
        assert_eq!(detail(&denied[n - 1]), expected, "{name}");
    }

    // The attempt is recorded although its connection ends before it is refused.
    let admin = server.connect("gone", true).await;
    sql(&server, "UPDATE user_key SET is_admin = 0").await;
    let change = ("POST", "admin/groups", r#"{"name":"x","user_ids":[]}"#);
    let is_denied = "SELECT EXISTS (SELECT 1 FROM audit_event \
                     WHERE kind = 'admin.denied' AND username = 'gone')";
    change_and_leave(&server, &admin, change, is_denied).await;
    server.stop().await;
}

/// On a runtime with so few threads for the database that a test can occupy them all.
#[test]
fn reports_cannot_keep_a_disabled_user_connected() {
    const THREADS: usize = 2;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .max_blocking_threads(THREADS)
        .enable_all()
        .build();
    runtime.expect("a runtime").block_on(async {
        let server = Server::start().await;
        let admin = server.connect("alice", true).await;
        let bob = server.connect("bob", false).await;
        let path = format!("admin/users/{}", server.user("bob").await);
        let reports = &server.state().reports;
        let most = reports.available_permits();
        let threads = busy(THREADS).await;

        // A report whose client has left still waits for a thread, so it still counts.
        until("as many reports as allowed", async || {
            let report = "me/usage?from=0&to=1&bucket=day";
            let answer = send_and_leave(&bob, "GET", report, "").await;
            assert_eq!(answer, "");
            (reports.available_permits() == 0).then_some(())
        })
        .await;

        let disable = user_change(false, None);
        let cut = async {
            bob.reached("cut off", |state| *state != TunnelState::Connected)
                .await;
            // Only now can the policies be read again, so the cut did not wait for them.
            drop(threads);
        };
        let (saved, ()) = tokio::join!(put(&admin, &path, &disable), cut);
        assert_eq!(saved["enabled"], false);
        until("the end of the reports", async || {
            (reports.available_permits() == most).then_some(())
        })
        .await;
        let report = get(&admin, "me/usage?from=0&to=1&bucket=day").await;
        assert_eq!(report, json!([]));
        server.stop().await;
    });
}

#[tokio::test]
async fn the_catalog_looks_like_the_fixtures_with_its_live_state() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    seed_catalog(&server).await;
    let state = server.state();

    // As many requests as `providers.json` shows running and waiting.
    let mut leases: Vec<Lease> = Vec::new();
    let live = state.live.load_full();
    let want = |name: &str, api| gatekeeper::proxy::balance::Want {
        tenant: 0,
        class: Qos::Normal,
        user: 1,
        model: live.catalog.by_name(name).expect("published"),
        api,
        session: None,
        forced: None,
        tried: &[],
        arrived: Instant::now(),
    };
    for (model, api, running) in [
        ("gpt-5", gatekeeper::catalog::Api::Chat, 3),
        ("claude-sonnet-4-5", gatekeeper::catalog::Api::Messages, 1),
        ("qwen3-coder", gatekeeper::catalog::Api::Chat, 8),
    ] {
        for _ in 0..running {
            let pick = state.balancer.try_pick(&want(model, api), true);
            leases.push(pick.expect("a free slot").lease);
        }
    }
    let _waiting: Vec<_> = (0..3)
        .map(|_| {
            let state = Arc::clone(state);
            AbortOnDropHandle::new(tokio::spawn(async move {
                let live = state.live.load_full();
                let want = gatekeeper::proxy::balance::Want {
                    tenant: 0,
                    class: Qos::Normal,
                    user: 1,
                    model: live.catalog.by_name("qwen3-coder").expect("published"),
                    api: gatekeeper::catalog::Api::Chat,
                    session: None,
                    forced: None,
                    tried: &[],
                    arrived: Instant::now(),
                };
                let deadline = Instant::now() + Duration::from_mins(5);
                state
                    .balancer
                    .acquire(&want, Qos::Normal, deadline)
                    .await
                    .is_ok()
            }))
        })
        .collect();
    until("a queue", async || {
        (state.balancer.waiting(3) == 3).then_some(())
    })
    .await;
    for _ in 0..3 {
        state.balancer.report(4, false, Instant::now());
    }

    let providers = fixture("providers");
    assert_eq!(get(&admin, "admin/providers").await, providers);
    let models = fixture("models");
    assert_eq!(get(&admin, "admin/models").await, models);
    drop(leases);
    server.stop().await;
}

#[tokio::test]
async fn providers_endpoints_and_models_are_managed_without_showing_a_key() {
    const KEY: &str = "sk-never-shown";
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let upstream = Upstream::start().await;
    let mut named = json!({"name": "p", "per_user_token": false, "tokens_on_new_host": null});
    let provider = post(&admin, "admin/providers", &named).await;
    assert_eq!(
        provider,
        json!({
            "id": 1, "name": "p", "per_user_token": false, "tokens_on_new_host": null,
            "tokens_missing": [], "waiting": 0, "endpoints": [],
        })
    );
    named["name"] = "pool".into();
    let renamed = put(&admin, "admin/providers/1", &named).await;
    assert_eq!(renamed["name"], "pool");

    let base_url = format!("http://{}/v1", upstream.address);
    let mut endpoint = json!({
        "name": "gpu", "kind": "vllm", "base_url": base_url, "auth_style": "bearer",
        "apis": ["chat"], "priority": 0, "weight": 1, "max_running": null, "enabled": true,
    });
    let mut new = endpoint.clone();
    new["provider_id"] = 1.into();
    new["api_key"] = KEY.into();
    let mut shown = vec![post(&admin, "admin/endpoints", &new).await];
    assert_eq!(shown[0]["has_api_key"], true);
    let with_password = base_url.replace("//", "//user:secret@");
    for (name, value) in [
        ("base_url", json!(with_password)),
        ("weight", json!(0)),
        ("kind", json!("other")),
    ] {
        let mut wrong = endpoint.clone();
        wrong[name] = value;
        let answer = refused(&admin, Method::PUT, "admin/endpoints/1", &wrong.to_string()).await;
        assert_eq!(answer, (400, "invalid_request".to_owned()), "{name}");
    }
    let mut unlimited = endpoint.clone();
    unlimited
        .as_object_mut()
        .expect("fields")
        .remove("max_running");
    let answer = refused(
        &admin,
        Method::PUT,
        "admin/endpoints/1",
        &unlimited.to_string(),
    )
    .await;
    assert_eq!(answer.0, 400, "a missing limit must not mean none");
    let broken = format!(r#"{{"api_key":"{KEY}","#);
    let (status, answer) = call(&admin, Method::PUT, "admin/endpoints/1", Some(&broken)).await;
    assert_eq!(status, 400);
    shown.push(answer);
    let huge = format!(r#"{{"name":"{}"}}"#, "x".repeat(3 << 20));
    let answer = refused(&admin, Method::POST, "admin/providers", &huge).await;
    assert_eq!(answer, (413, "request_too_large".to_owned()));

    // Left out, the key stays.
    shown.push(put(&admin, "admin/endpoints/1", &endpoint).await);
    assert_eq!(shown.last().expect("one")["has_api_key"], true);

    shown.push(test_and_discover(&admin, &upstream, KEY).await);
    publish_and_rename_a_model(&admin).await;

    // `null` clears the key.
    endpoint["api_key"] = Value::Null;
    endpoint["auth_style"] = "none".into();
    shown.push(put(&admin, "admin/endpoints/1", &endpoint).await);
    assert_eq!(shown.last().expect("one")["has_api_key"], false);
    shown.push(get(&admin, "admin/providers").await);
    shown.push(get(&admin, "admin/audit.jsonl?kind=admin.changed").await);
    shown.push(get(&admin, "admin/audit?limit=3").await);
    for answer in &shown {
        let answer = answer.to_string();
        assert!(!answer.contains(KEY), "{answer}");
        assert!(!answer.contains("upstream text"), "{answer}");
    }

    delete(&admin, "admin/models/1").await;
    delete(&admin, "admin/endpoints/1").await;
    delete(&admin, "admin/providers/1").await;
    assert_eq!(get(&admin, "admin/providers").await, json!([]));
    server.stop().await;
}

#[tokio::test]
async fn the_token_options_are_stored_with_the_name_or_not_at_all() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    let body = |name: &str, on: bool, choice: Option<&str>| json!({"name": name, "per_user_token": on, "tokens_on_new_host": choice});
    let options = |of: &Value| json!([of["name"], of["per_user_token"], of["tokens_on_new_host"]]);

    let new = body("p", true, Some("keep"));
    let created = post(&admin, "admin/providers", &new).await;
    assert_eq!(options(&created), json!(["p", true, "keep"]));
    post(&admin, "admin/providers", &body("plain", false, None)).await;
    let renamed = body("pool", true, Some("keep"));
    let renamed = put(&admin, "admin/providers/1", &renamed).await;
    assert_eq!(options(&renamed), json!(["pool", true, "keep"]));
    let off = body("pool", false, Some("keep"));
    let off = put(&admin, "admin/providers/1", &off).await;
    assert_eq!(options(&off), json!(["pool", false, "keep"]));

    let stored = get(&admin, "admin/providers").await;
    let (chosen, unchosen) = ("admin/providers/1", "admin/providers/2");
    let mut wrong = vec![
        (Method::PUT, chosen, body("x", true, Some("delete"))),
        (Method::PUT, chosen, body("x", false, None)),
        (Method::PUT, unchosen, body("x", true, None)),
        (Method::PUT, unchosen, body("x", false, Some("delete"))),
        (Method::POST, "admin/providers", body("x", true, None)),
    ];
    // Each would be accepted if the missing field had a default.
    for field in ["name", "per_user_token", "tokens_on_new_host"] {
        for (method, path) in [(Method::PUT, unchosen), (Method::POST, "admin/providers")] {
            let mut incomplete = body("x", false, None);
            incomplete.as_object_mut().expect("fields").remove(field);
            wrong.push((method, path, incomplete));
        }
    }
    for (method, path, body) in wrong {
        let what = format!("{method} {path} {body}");
        let answer = refused(&admin, method, path, &body.to_string()).await;
        assert_eq!(answer, (400, "invalid_request".to_owned()), "{what}");
        assert_eq!(get(&admin, "admin/providers").await, stored, "{what}");
    }
    server.stop().await;
}

#[tokio::test]
async fn a_table_of_prices_is_stored_whole_or_not_at_all() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    seed_catalog(&server).await;
    let row = |model: i64, price: Value| {
        json!({"model_id": model, "price_in": price,
               "price_cache_read": null, "price_cache_write": null, "price_out": 0})
    };
    let good = row(1, json!(7));
    let before = get(&admin, "admin/models").await;
    let mut missing = row(2, json!(1));
    missing.as_object_mut().expect("fields").remove("price_out");
    for (case, bad, code, named) in [
        ("fraction", row(2, json!(1.5)), "invalid_price", Some(2)),
        ("negative", row(2, json!(-1)), "invalid_price", Some(2)),
        (
            "too large",
            row(2, json!(u64::MAX)),
            "invalid_price",
            Some(2),
        ),
        (
            "unknown model",
            row(99, json!(1)),
            "invalid_price",
            Some(99),
        ),
        ("repeated", row(1, json!(7)), "invalid_price", Some(1)),
        ("text", row(2, json!("1")), "invalid_request", None),
        ("missing key", missing, "invalid_request", None),
    ] {
        let body = json!([good, bad]).to_string();
        let (status, answer) = call(&admin, Method::PUT, "admin/prices", Some(&body)).await;
        let error = &answer["error"];
        assert_eq!((status, &error["code"]), (400, &json!(code)), "{case}");
        assert_eq!(error["model_id"].as_i64(), named, "{case}");
        assert_eq!(get(&admin, "admin/models").await, before, "{case}");
    }
    let saved = put(&admin, "admin/prices", &json!([good])).await;
    assert_eq!(saved, get(&admin, "admin/models").await);
    let prices = [
        "price_in",
        "price_cache_read",
        "price_cache_write",
        "price_out",
        "unpriced",
    ];
    assert_eq!(
        prices.map(|field| &saved[0][field]),
        [
            &json!(7),
            &Value::Null,
            &Value::Null,
            &json!(0),
            &json!(false)
        ]
    );
    // In force without a restart.
    let live = server.state().live.load_full();
    let model = live.catalog.by_name("gpt-5").expect("published");
    assert_eq!(model.prices.input, Some(7));
    server.stop().await;
}

#[tokio::test]
async fn policies_access_and_the_review_look_like_the_fixtures() {
    let server = Server::start().await;
    server.add_key("alice", &new_key(), false).await;
    let admin = server.connect("alice", true).await;
    server.audited(Kind::LoginAccepted, 1).await;
    seed_accounts(&server).await;
    seed_catalog(&server).await;
    let state = server.state();

    assert_eq!(raw_json(&admin, "me/models").await, "[]");
    let policies = create_policies(&admin).await;
    assert_eq!(get(&admin, "admin/policies").await, policies);

    // The review, with all of its times moved to the present.
    let review = fixture("access_review");
    let generated = review["generated_at"].as_i64().expect("a time");
    let shift = api::now() - generated;
    for _ in 0..2 {
        server.add_key("bob", &new_key(), false).await;
    }
    for (id, user) in [(1, &review["users"][0]), (2, &review["users"][1])] {
        set_keys(&server, id, &user["keys"], shift).await;
    }
    sql(&server, "DELETE FROM audit_event").await;
    let login = |id: i64, user: i64, at: i64| {
        json!({"id": id, "ts": at + shift, "severity": "info", "kind": "login.accepted",
               "user_id": user, "detail": "{}", "count": 1, "hash": ""})
    };
    let logins = json!([
        login(1, 1, 1_798_494_480_000),
        login(2, 2, 1_798_486_000_000)
    ]);
    insert(&server, "audit_event", logins).await;
    let before = api::now();
    let raw = raw_json(&admin, "admin/access-review").await;
    let parsed: Value = serde_json::from_str(&raw).expect("JSON");
    let at = parsed["generated_at"].as_i64().expect("a time");
    assert!((before..=api::now()).contains(&at), "{at}");
    let json = include_str!("../../../ui/shared/fixtures/access_review.json");
    let expected = compact_fixture(json, shift);
    let expected = expected.replacen(&(generated + shift).to_string(), &at.to_string(), 1);
    assert_eq!(raw, expected);

    // It says who may use what `/v1/models` would list.
    let live = state.live.load_full();
    let published: Vec<_> = live.catalog.models().collect();
    for user in review["users"].as_array().expect("users") {
        let id = user["user_id"].as_i64().expect("an id");
        let mut listed: Vec<&str> = user["models"]
            .as_array()
            .expect("models")
            .iter()
            .map(|model| model["public_name"].as_str().expect("a name"))
            .collect();
        listed.dedup();
        let allowed: Vec<&str> = live
            .policy
            .models(id)
            .map(|id| {
                let model = published.iter().find(|model| model.id == id);
                &*model.expect("published").public_name
            })
            .collect();
        assert_eq!(listed, allowed, "user {id}");
    }

    // The log may know of a later login than the keys, and may have forgotten an earlier one.
    insert(
        &server,
        "audit_event",
        json!([login(3, 2, 1_798_490_000_000)]),
    )
    .await;
    sql(&server, "DELETE FROM audit_event WHERE id < 3").await;
    let later = get(&admin, "admin/access-review").await;
    assert_eq!(
        later["users"][0]["last_login"],
        json!(1_798_494_480_000 + shift)
    );
    assert_eq!(
        later["users"][1]["last_login"],
        json!(1_798_490_000_000 + shift)
    );
    assert_eq!(later["users"][2]["last_login"], Value::Null);

    check_my_models(&server, &admin, &policies[1]).await;
    server.stop().await;
}

#[tokio::test]
async fn a_policy_is_saved_over_the_version_that_was_edited() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    seed_catalog(&server).await;
    let bob = server.user("bob").await;
    let block = |id: u8, target: Value| {
        let mut block = json!({
            "id": format!("00000000-0000-0000-0000-{id:012}"),
            "settings": {"rpm": null, "concurrency": null, "windows": null, "qos": null,
                         "budget": null, "tokens_in": null, "tokens_out": null,
                         "all_models": false, "counting": "per_member"},
            "x": 0.5, "y": 0.5,
        });
        let fields = block.as_object_mut().expect("fields");
        fields.extend(target.as_object().expect("a target").clone());
        block
    };
    let link = |from: u8, to: u8| {
        json!({"from": format!("00000000-0000-0000-0000-{from:012}"),
               "to": format!("00000000-0000-0000-0000-{to:012}")})
    };
    let new = json!({
        "name": "own", "timezone": "UTC", "enabled": true, "sort": 0,
        "blocks": [
            block(1, json!({"kind": "user", "user_id": 1})),
            block(2, json!({"kind": "provider", "provider_id": 1})),
            block(3, json!({"kind": "model", "model_id": 1})),
            block(4, json!({"kind": "user", "user_id": bob})),
        ],
        "edges": [link(1, 2), link(2, 3)],
    });
    // The provider of this model requires user tokens.
    set_token(server.state(), 1, 1, "sk-alice").await;
    let created = post(&admin, "admin/policies", &new).await;
    // In force for the next request.
    assert_eq!(get(&admin, "me/models").await[0]["public_name"], "gpt-5");
    let changes = server.audit(Kind::AdminChanged).await;
    let change = changes.last().expect("an entry");
    assert_eq!(
        (change.username.as_deref(), change.target.as_deref()),
        (Some("alice"), Some("own"))
    );
    assert_eq!(detail(change)["object"], "policy");

    let path = format!("admin/policies/{}", created["id"].as_str().expect("an id"));
    let mut off = created.clone();
    off["enabled"] = false.into();
    let saved = put(&admin, &path, &off).await;
    assert_eq!(saved["version"], 2);
    assert_eq!(get(&admin, "me/models").await, json!([]));
    let stale = refused(&admin, Method::PUT, &path, &created.to_string()).await;
    assert_eq!(stale, (409, "policy_changed".to_owned()));
    // Deleting a user that the policy names changes it too.
    delete(&admin, &format!("admin/users/{bob}")).await;
    let stale = refused(&admin, Method::PUT, &path, &saved.to_string()).await;
    assert_eq!(stale, (409, "policy_changed".to_owned()));

    // `error.json`: the model twice under one provider block.
    let mut twice = new.clone();
    twice["name"] = "twice".into();
    twice["blocks"] = json!([
        block(12, json!({"kind": "provider", "provider_id": 1})),
        block(13, json!({"kind": "model", "model_id": 1})),
        block(14, json!({"kind": "model", "model_id": 1})),
    ]);
    twice["edges"] = json!([link(12, 13), link(12, 14)]);
    let (status, mut answer) = call(
        &admin,
        Method::POST,
        "admin/policies",
        Some(&twice.to_string()),
    )
    .await;
    assert_eq!(status, 400);
    let mut expected = fixture("error");
    expected["error"]["block_id"] = "00000000-0000-0000-0000-000000000014".into();
    expected["error"]["message"] = answer["error"]["message"].take();
    answer["error"]["message"] = expected["error"]["message"].clone();
    assert_eq!(answer, expected);
    delete(&admin, &path).await;
    assert_eq!(get(&admin, "admin/policies").await, json!([]));
    server.stop().await;
}

#[tokio::test]
async fn the_review_as_csv_starts_no_formula() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    // The login has set the last use of the key by then.
    server.audited(Kind::LoginAccepted, 1).await;
    seed_catalog(&server).await;
    create_group_grant(&admin).await;
    // No route lets such a username in; a cell must be safe whatever is stored.
    sql(
        &server,
        "UPDATE user SET username = '=cmd()', display_name = '+1,\"x\"' WHERE id = 1;
         UPDATE grp SET name = '@team';
         UPDATE user_key SET created_at = 1796120000000, last_used_at = 1796206400000;
         INSERT INTO user (id, username, display_name, enabled, created_at)
         VALUES (2, 'zoe', '', 0, 0)",
    )
    .await;
    let response = admin
        .request(Method::GET, "/gatekeeper/api/admin/access-review.csv")
        .send()
        .await
        .expect("an answer");
    let header = |name: &str| response.headers()[name].to_str().expect("text").to_owned();
    assert_eq!(header("content-type"), "text/csv; charset=utf-8");
    assert!(header("content-disposition").contains("access-review.csv"));
    assert_eq!(header("x-content-type-options"), "nosniff");
    assert_eq!(header("cache-control"), "no-store");
    let csv = response.text().await.expect("text");
    let lines: Vec<&str> = csv.lines().collect();
    assert_eq!(lines.len(), 4, "a header, a key, a model and zoe: {csv}");
    assert!(lines[0].starts_with("username,display_name,enabled,groups,"));
    for line in &lines[1..3] {
        assert!(
            line.starts_with(r#"'=cmd(),"'+1,""x""",yes,'@team,"#),
            "{line}"
        );
        assert_eq!(line.matches(',').count() - 1, 23, "{line}");
    }
    assert!(lines[1].contains(",key,laptop,SHA512:"), "{}", lines[1]);
    assert!(
        lines[1].contains(",yes,2026-12-01T10:13:20Z,2026-12-02T10:13:20Z,"),
        "{}",
        lines[1]
    );
    assert_eq!(lines[3], format!("zoe,,no,,,user{}", ",".repeat(18)));
    assert!(
        lines[2].ends_with(
            ",openai,group,team,00000000-0000-0000-0000-000000000002,7,unlimited,unlimited,unlimited,unlimited,always,normal,yes"
        ),
        "{}",
        lines[2]
    );
    server.stop().await;
}

#[tokio::test]
async fn usage_reports_look_like_the_fixtures_and_add_up() {
    // Its days start nine hours before those of UTC, the whole year.
    let server = Server::start_with(Timing::default(), |config| {
        "Asia/Tokyo".clone_into(&mut config.timezone);
    })
    .await;
    let admin = server.connect("alice", true).await;
    let bob = server.connect("bob", false).await;
    let own = fixture("my_usage");
    for bucket in own.as_array().expect("buckets") {
        let at = bucket["ts"].as_i64().expect("a time");
        insert(&server, "usage", requests(1, at, bucket)).await;
        insert(&server, "usage", requests(2, at, bucket)).await;
    }
    let from = own[0]["ts"].as_i64().expect("a time");
    let mut counted_tokens = request(1, from, 1);
    counted_tokens["api"] = "count_tokens".into();
    insert(&server, "usage", json!([counted_tokens])).await;
    let hours = format!("from={from}&to={}&bucket=hour", from + 2 * 3_600_000);
    assert_eq!(get(&admin, &format!("me/usage?{hours}")).await, own);
    assert_eq!(get(&bob, &format!("me/usage?{hours}")).await, own);

    // Every grouping adds up to the rows in the range, and only those.
    let range = format!("from={}&to={}&bucket=day", from + 1, from + 3_600_000);
    for group in [
        "",
        "&group_by=user",
        "&group_by=model",
        "&group_by=provider",
    ] {
        let buckets = get(&admin, &format!("admin/usage?{range}{group}")).await;
        let buckets = buckets.as_array().expect("buckets");
        let sum = |field: &str| {
            let values = buckets.iter().map(|b| b[field].as_i64().expect("a number"));
            values.sum::<i64>()
        };
        let first = &own[0];
        // The first request of each user, at exactly `from`, is left out and held all the tokens.
        assert_eq!(
            (sum("requests"), sum("tok_in")),
            (2 * (first["requests"].as_i64().expect("a count") - 1), 0),
            "{group}"
        );
        let keys: Vec<&Value> = buckets.iter().map(|b| &b["key"]).collect();
        let expected: &[Value] = match group {
            "" => &[Value::Null],
            "&group_by=user" => &[json!("alice"), json!("bob")],
            "&group_by=model" => &[json!("model-0"), json!("model-1")],
            _ => &[json!("p")],
        };
        assert_eq!(keys, expected.iter().collect::<Vec<_>>(), "{group}");
    }

    sql(&server, "DELETE FROM usage").await;
    let grouped = shifted(fixture("admin_usage"), &["ts"], -9 * 3_600_000);
    let day = grouped[0]["ts"].as_i64().expect("a time");
    for (user, bucket) in (1..).zip(grouped.as_array().expect("buckets")) {
        insert(&server, "usage", requests(user, day + 5, bucket)).await;
    }
    let days = format!(
        "admin/usage?from={day}&to={}&bucket=day&group_by=user",
        day + 86_400_000
    );
    assert_eq!(get(&admin, &days).await, grouped);
    server.stop().await;
}

#[tokio::test]
async fn hostile_queries_are_refused() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    for path in [
        "me/usage",
        "me/usage?from=0&to=1",
        "me/usage?from=0&to=1&bucket=week",
        "me/usage?from=a&to=1&bucket=hour",
        "me/usage?from=1&to=1&bucket=hour",
        "me/usage?from=0&to=99999999999999&bucket=hour",
        "admin/usage?from=0&to=9223372036854775807&bucket=day",
        "admin/usage?from=0&to=1&bucket=day&group_by=key",
        "admin/audit?limit=-1",
        "admin/audit?before=x",
        "admin/audit?from=x",
        "admin/audit.jsonl?user_id=x",
        "admin/settings?audit_retention_days=30",
        "admin/settings?audit_retention_days=29&usage_retention_days=30",
        "admin/settings?audit_retention_days=30&usage_retention_days=3651",
        "admin/settings?audit_retention_days=1.5&usage_retention_days=30",
    ] {
        let answer = refused(&admin, Method::GET, path, "").await;
        assert_eq!(answer, (400, "invalid_request".to_owned()), "{path}");
    }
    server.stop().await;
}

#[tokio::test]
async fn the_audit_log_is_read_in_pages_and_as_a_download() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    server.audited(Kind::LoginAccepted, 1).await;
    let page = fixture("audit_page");
    let events = page["events"].as_array().expect("events");
    let rows: Vec<Value> = events
        .iter()
        .rev()
        .map(|event| {
            let mut row = event.clone();
            row["detail"] = to_json(&row["detail"]).expect("JSON").into();
            row
        })
        .collect();
    sql(&server, "DELETE FROM audit_event").await;
    insert(&server, "audit_event", rows.into()).await;
    assert_eq!(get(&admin, "admin/audit").await, page);

    let ts = |event: &Value| event["ts"].as_i64().expect("a time");
    let (from, to) = (ts(&events[20]), ts(&events[3]));
    let filters: [(String, Matches); 6] = [
        (String::new(), Box::new(|_| true)),
        (
            "kind=admin.changed".to_owned(),
            Box::new(|e| e["kind"] == "admin.changed"),
        ),
        (
            "severity=warning".to_owned(),
            Box::new(|e| e["severity"] == "warning"),
        ),
        ("user_id=2".to_owned(), Box::new(|e| e["user_id"] == 2)),
        (
            "ip=203.0.113.77".to_owned(),
            Box::new(|e| e["ip"] == "203.0.113.77"),
        ),
        (
            format!("from={from}&to={to}"),
            Box::new(move |e| (from..to).contains(&ts(e))),
        ),
    ];
    for (query, matches) in filters {
        let expected: Vec<&Value> = events.iter().filter(|event| matches(event)).collect();
        assert!(!expected.is_empty(), "{query}");
        let mut paged = Vec::new();
        let mut before = String::new();
        // Page by page, until there is no older one.
        for _ in 0..=events.len() {
            let answer = get(&admin, &format!("admin/audit?limit=3&{query}{before}")).await;
            paged.extend(answer["events"].as_array().expect("events").clone());
            match answer["next_before"].as_i64() {
                Some(id) => before = format!("&before={id}"),
                None => break,
            }
        }
        assert_eq!(paged.iter().collect::<Vec<_>>(), expected, "{query}");

        let response = admin
            .request(
                Method::GET,
                &format!("/gatekeeper/api/admin/audit.jsonl?{query}"),
            )
            .send()
            .await
            .expect("an answer");
        assert!(
            response.headers()["content-disposition"]
                .to_str()
                .expect("text")
                .contains("audit.jsonl")
        );
        let lines = response.text().await.expect("text");
        let lines = lines.lines().map(serde_json::from_str);
        let lines: Vec<Value> = lines.collect::<Result<_, _>>().expect("JSON lines");
        let oldest_first: Vec<Value> = expected
            .iter()
            .rev()
            .map(|&event| {
                let mut line = event.clone();
                line["stream"] = "audit".into();
                line
            })
            .collect();
        assert_eq!(lines, oldest_first, "{query}");
    }
    server.stop().await;
}

#[tokio::test]
async fn settings_change_only_what_they_are_sent() {
    let server = Server::start_with(Timing::default(), |config| {
        config.public_address = "10.20.0.5:2222".parse().expect("valid");
    })
    .await;
    let admin = server.connect("alice", true).await;
    // The purge of the start must be over, or it takes the old entries of this test.
    until("the first purge", async || {
        let done = server.write(|t| {
            let query = "SELECT EXISTS (SELECT 1 FROM setting WHERE key = 'last_purge')";
            Ok(t.query_row(query, [], |row| row.get::<_, bool>(0))?)
        });
        done.await.then_some(())
    })
    .await;
    let address = json!({"public_address": "gate.example.com:2222"});
    let of_service = "service/settings";
    let service = server.connect("service/anna", true).await;
    let invite = async || {
        let created = post(&admin, "admin/users/1/invites", &json!({"is_admin": false})).await;
        let invite = Invite::decode(created["invite"].as_str().expect("text")).expect("valid");
        (invite.host, invite.port)
    };
    let config_address = ("10.20.0.5".to_owned(), 2222);
    assert_eq!(invite().await, config_address);
    let saved = put(&service, of_service, &address).await;
    assert_eq!(saved["public_address"], "gate.example.com:2222");
    assert_eq!(invite().await, ("gate.example.com".to_owned(), 2222));

    let old = api::now() - 400 * 86_400_000;
    sql(&server, "DELETE FROM audit_event").await;
    let entries: Vec<Value> = (1..=37)
        .map(|id| {
            json!({"id": id, "ts": old, "severity": "info", "kind": "login.accepted",
                   "detail": "{}", "count": 1, "hash": ""})
        })
        .collect();
    insert(&server, "audit_event", entries.into()).await;
    insert(
        &server,
        "usage",
        (0..214).map(|n| request(1, old, n)).collect(),
    )
    .await;
    let settings = fixture("settings");
    assert_eq!(get(&admin, "admin/settings").await, settings);

    let preview = "admin/settings?audit_retention_days=3650&usage_retention_days=30";
    let mut expected = settings.clone();
    expected["audit_retention_days"] = 3650.into();
    expected["usage_retention_days"] = 30.into();
    expected["audit_next_purge"] = 0.into();
    assert_eq!(get(&admin, preview).await, expected);
    for body in [
        r#"{"audit_retention_days":29}"#,
        r#"{"usage_retention_days":3651}"#,
        r#"{"usage_retention_days":null}"#,
        r#"{"usage_retention_days":30.5}"#,
        r#"{"public_address":null}"#,
        r#"{"retention":30}"#,
    ] {
        let answer = refused(&admin, Method::PUT, "admin/settings", body).await;
        assert_eq!(answer, (400, "invalid_request".to_owned()), "{body}");
    }
    assert_eq!(get(&admin, "admin/settings").await, settings);

    let shorter = put(
        &admin,
        "admin/settings",
        &json!({"audit_retention_days": 100}),
    )
    .await;
    let mut expected = settings.clone();
    expected["audit_retention_days"] = 100.into();
    assert_eq!(shorter, expected, "what was not sent stays");
    let changes = server.audit(Kind::AdminChanged).await;
    let change = changes.last().expect("an entry");
    assert_eq!(change.severity, "warning");
    assert_eq!(
        detail(change),
        json!({"object": "setting", "old": {"audit_retention_days": 365},
               "new": {"audit_retention_days": 100}})
    );
    let cleared = json!({"public_address": null, "audit_retention_days": 200});
    let cleared = put(&service, of_service, &cleared).await;
    assert_eq!(cleared["public_address"], Value::Null);
    assert_eq!(cleared["audit_retention_days"], 200);
    assert_eq!(get(&admin, "admin/settings").await, shorter, "its own");
    assert_eq!(invite().await, config_address);
    server.stop().await;
}

#[tokio::test]
async fn tokens_are_managed_by_admins_and_by_each_user_for_themselves() {
    let (gateway, upstream, alice) = token_gateway(&["m"]).await;
    let server = &gateway.server;
    let admin = server.connect("root", true).await;
    let bob = server.connect("bob", false).await;
    let ids = [server.user("alice").await, server.user("bob").await];
    let [of_alice, of_bob] = ids.map(|id| format!("admin/users/{id}/tokens"));
    let provider = gateway.provider;
    let own = format!("me/tokens/{provider}");
    let row = |has_access: bool, set_at: &Value| {
        json!([{"provider_id": provider, "provider": "pool", "has_access": has_access,
                "set_at": set_at}])
    };

    let none = row(true, &Value::Null);
    assert_eq!(get(&alice, "me/tokens").await, none);
    assert_eq!(get(&admin, &of_alice).await, none);
    // Of no concern to bob, but an admin may prepare it.
    assert_eq!(get(&bob, "me/tokens").await, json!([]));
    assert_eq!(get(&admin, &of_bob).await, row(false, &Value::Null));

    let admins = format!("{of_alice}/{provider}");
    let mut answers = Vec::new();
    for (sender, path, token) in [
        (&admin, &admins, "sk-1"),
        (&alice, &own, " sk-2 "),
        (&admin, &admins, "sk-3"),
    ] {
        let before = api::now();
        let set = put(sender, path, &json!({"token": token})).await;
        let set_at = &set["set_at"];
        let at = set_at.as_i64().expect("a time");
        assert!((before..=api::now()).contains(&at), "{token}: {at}");
        assert_eq!(json!([set]), row(true, set_at), "{token}");
        assert_eq!(get(&alice, "me/tokens").await, row(true, set_at), "{token}");
        assert_eq!(get(&admin, &of_alice).await, row(true, set_at), "{token}");
        upstream.script(ok());
        let answer = chat(&alice, "m", "").send().await.expect("an answer");
        assert_eq!(answer.status(), 200, "{token}");
        let sent = &upstream.take_seen()[0].headers["authorization"];
        assert_eq!(sent, &format!("Bearer {}", token.trim()));
        answers.push(set);
    }
    delete(&alice, &own).await;
    let missing = refusal(chat(&alice, "m", "")).await;
    assert_eq!(missing, (403, "user_token_required".to_owned()));

    // A user without access may look at, but not replace, what an admin has set.
    let bobs = format!("{of_bob}/{provider}");
    answers.push(put(&admin, &bobs, &json!({"token": "sk-bob"})).await);
    let set_at = &answers[3]["set_at"];
    assert_eq!(get(&bob, "me/tokens").await, row(false, set_at));
    assert_eq!(get(&alice, "me/tokens").await, none);
    let replaced = refused(&bob, Method::PUT, &own, r#"{"token":"sk-4"}"#).await;
    assert_eq!(replaced, (404, "not_found".to_owned()));
    // alice has none, and hers is the only one she can name.
    let gone = refused(&alice, Method::DELETE, &own, "").await;
    assert_eq!(gone, (404, "not_found".to_owned()));
    delete(&admin, &bobs).await;

    let changes = server.audit(Kind::TokenChanged).await;
    let entries: Vec<_> = changes
        .iter()
        .map(|entry| {
            let actor = entry.username.as_deref().unwrap_or_default();
            let target = entry.target.as_deref().unwrap_or_default();
            let new = &detail(entry)["new"]["token"];
            format!("{} {actor} {target} {new}", entry.severity)
        })
        .collect();
    assert_eq!(
        entries,
        [
            r#"warning root alice/pool "set""#,
            r#"info alice alice/pool "changed""#,
            r#"warning root alice/pool "changed""#,
            "info alice alice/pool null",
            r#"warning root bob/pool "set""#,
            "warning root bob/pool null",
        ]
    );
    answers.push(get(&admin, "admin/audit").await);
    answers.push(get(&admin, "admin/providers").await);
    for answer in answers {
        assert!(!answer.to_string().contains("sk-"), "{answer}");
    }
    gateway.stop().await;
}

#[tokio::test]
async fn a_token_that_cannot_be_kept_or_used_is_refused() {
    let (gateway, upstream, alice) = token_gateway(&["m"]).await;
    let server = &gateway.server;
    let admin = server.connect("root", true).await;
    let id = server.user("alice").await;
    let provider = gateway.provider;
    let not_found = (404, "not_found".to_owned());
    let invalid = (400, "invalid_request".to_owned());
    let good = r#"{"token":"sk-1"}"#;
    let own = format!("me/tokens/{provider}");
    let users = format!("admin/users/{id}/tokens/{provider}");
    let long = json!({"token": "x".repeat(8193)}).to_string();
    for (client, method, path, body, expected) in [
        (&admin, Method::GET, "admin/users/99/tokens", "", &not_found),
        (
            &admin,
            Method::PUT,
            &format!("admin/users/99/tokens/{provider}"),
            good,
            &not_found,
        ),
        (
            &admin,
            Method::PUT,
            &format!("admin/users/{id}/tokens/99"),
            good,
            &not_found,
        ),
        (&alice, Method::PUT, "me/tokens/99", good, &not_found),
        (&alice, Method::PUT, "me/tokens/x", good, &not_found),
        (&alice, Method::DELETE, &own, "", &not_found),
        (
            &alice,
            Method::POST,
            &format!("{own}/check"),
            "",
            &not_found,
        ),
        (&admin, Method::DELETE, &users, "", &not_found),
        (
            &admin,
            Method::POST,
            &format!("{users}/check"),
            "",
            &not_found,
        ),
        (&alice, Method::PUT, &own, r#"{"token":" "}"#, &invalid),
        (&alice, Method::PUT, &own, r#"{"token":"a\nb"}"#, &invalid),
        (&alice, Method::PUT, &own, &long, &invalid),
        (&alice, Method::PUT, &own, "{}", &invalid),
        (&admin, Method::PUT, &users, r#"{"token":null}"#, &invalid),
    ] {
        let answer = refused(client, method.clone(), path, body).await;
        assert_eq!(&answer, expected, "{method} {path} {body:.40}");
    }

    // While the switch is off a token can only be removed.
    put(&alice, &own, &json!({"token": "sk-1"})).await;
    require_tokens(server.state(), provider, false).await;
    assert_eq!(get(&alice, "me/tokens").await, json!([]));
    for (client, path) in [(&alice, &own), (&admin, &users)] {
        for (method, path) in [
            (Method::PUT, path),
            (Method::POST, &format!("{path}/check")),
        ] {
            let answer = refused(client, method.clone(), path, good).await;
            assert_eq!(answer, not_found, "{method} {path}");
        }
    }
    delete(&alice, &own).await;
    assert_eq!(server.audit(Kind::TokenChanged).await.len(), 2);
    assert!(upstream.take_seen().is_empty());
    gateway.stop().await;
}

#[tokio::test]
async fn a_user_who_was_shut_out_changes_no_token_before_the_connection_ends() {
    let (gateway, upstream, alice) = token_gateway(&["m"]).await;
    let server = &gateway.server;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let own = format!("me/tokens/{}", gateway.provider);
    for client in [&alice, &bob] {
        put(client, &own, &json!({"token": "sk-1"})).await;
    }
    // As if the change was just committed.
    sql(
        server,
        "UPDATE user SET enabled = 0 WHERE username = 'alice';
         DELETE FROM user_key WHERE user_id = (SELECT id FROM user WHERE username = 'bob')",
    )
    .await;
    // Would be the answer to a check.
    upstream.script_list(status(200).send(r#"{"data":[]}"#));
    for (name, client) in [("alice", &alice), ("bob", &bob)] {
        for (method, path) in [
            (Method::PUT, &own),
            (Method::DELETE, &own),
            (Method::POST, &format!("{own}/check")),
        ] {
            let answer = refused(client, method.clone(), path, r#"{"token":"sk-2"}"#).await;
            assert_eq!(answer, (404, "not_found".to_owned()), "{name} {method}");
        }
    }
    assert!(upstream.take_seen().is_empty());
    assert_eq!(server.audit(Kind::TokenChanged).await.len(), 2, "both set");
    gateway.stop().await;
}

#[tokio::test]
async fn a_user_makes_twenty_changes_a_minute_and_an_admin_any_number() {
    let (gateway, _upstream, alice) = token_gateway(&["m"]).await;
    let server = &gateway.server;
    // The same user with another key and connection.
    let admin = server.connect("alice", true).await;
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let own = format!("me/tokens/{}", gateway.provider);
    let check = format!("{own}/check");
    let token = r#"{"token":"sk-1"}"#;
    for n in 0..20 {
        let (method, path, expected) = match n % 4 {
            0 => (Method::PUT, &own, 200),
            1 => (Method::POST, &check, 200),
            2 => (Method::DELETE, &own, 204),
            // A refused change counts like any other.
            _ => (Method::DELETE, &own, 404),
        };
        let (status, answer) = call(&alice, method, path, Some(token)).await;
        assert_eq!(status, expected, "{n}: {answer}");
    }
    for client in [&alice, &admin] {
        for (method, path) in [
            (Method::PUT, &own),
            (Method::DELETE, &own),
            (Method::POST, &check),
        ] {
            let answer = refused(client, method.clone(), path, token).await;
            assert_eq!(answer, (429, "too_many_changes".to_owned()), "{method}");
        }
        get(client, "me/tokens").await;
    }
    put(&bob, &own, &json!({"token": "sk-1"})).await;
    let id = server.user("alice").await;
    let users = format!("admin/users/{id}/tokens/{}", gateway.provider);
    for _ in 0..21 {
        put(&admin, &users, &json!({"token": "sk-1"})).await;
    }
    gateway.stop().await;
}

#[tokio::test]
async fn a_check_asks_the_enabled_endpoints_that_take_a_token() {
    let (gateway, first, alice) = token_gateway(&["m"]).await;
    let server = &gateway.server;
    let admin = server.connect("root", true).await;
    let (second, off, open) = tokio::join!(Upstream::start(), Upstream::start(), Upstream::start());
    let x_api_key = |new: &mut EndpointUpdate<'_>| new.auth_style = AuthStyle::XApiKey;
    let no_key = |new: &mut EndpointUpdate<'_>| {
        new.auth_style = AuthStyle::None;
        new.api_key = ApiKeyUpdate::Keep;
    };
    let gpu = get(&admin, "admin/providers").await[0]["endpoints"][0]["id"].clone();
    let ids = [
        gpu.as_i64().expect("an id"),
        gateway.endpoint("b", second.address, x_api_key).await,
        gateway
            .endpoint("off", off.address, |new| new.enabled = false)
            .await,
        gateway.endpoint("open", open.address, no_key).await,
    ];
    gateway.model("n", &ids).await;
    let own = format!("me/tokens/{}", gateway.provider);
    put(&alice, &own, &json!({"token": "sk-alice"})).await;

    let list = || status(200).send(r#"{"data":[{"id":"up/m"}]}"#);
    let part = || status(200).send(r#"{"data":[],"has_more":true}"#);
    let hang_up = || Reply::default().disconnect();
    // No list, but the token in the text.
    let echo = |code: u16| status(code).send("sk-alice");
    // Neither may be asked, so these stay.
    off.script_list(list());
    open.script_list(list());
    assert_eq!(fixture("token_check"), json!({"outcome": "accepted"}));
    let of_alice = format!(
        "admin/users/{}/tokens/{}",
        server.user("alice").await,
        gateway.provider
    );
    for (case, one, other, expected) in [
        ("lists", list(), list(), "accepted"),
        ("a list and a hang-up", hang_up(), list(), "accepted"),
        ("a part of a list and a 403", part(), echo(403), "accepted"),
        ("a 401 and a list", echo(401), list(), "refused"),
        ("a list and a 401", list(), echo(401), "refused"),
        ("a 401 and a hang-up", echo(401), hang_up(), "refused"),
        ("a 403 and a hang-up", echo(403), hang_up(), "unknown"),
        ("no list and a 500", echo(200), echo(500), "unknown"),
    ] {
        first.script_list(one);
        second.script_list(other);
        // An admin gets the same answer.
        let (client, path) = if case == "lists" {
            (&admin, &of_alice)
        } else {
            (&alice, &own)
        };
        let outcome = post(client, &format!("{path}/check"), &json!({})).await;
        assert_eq!(outcome, json!({"outcome": expected}), "{case}");
        // Once each, although the first serves two models.
        for (upstream, name, value) in [
            (&first, "authorization", "Bearer sk-alice"),
            (&second, "x-api-key", "sk-alice"),
        ] {
            let seen = upstream.take_seen();
            assert_eq!(seen.len(), 1, "{case}: {name}");
            assert_eq!(seen[0].headers[name], value, "{case}");
        }
    }
    assert!(off.take_seen().is_empty() && open.take_seen().is_empty());

    // With no endpoint left to ask, nothing is known.
    sql(
        server,
        "UPDATE endpoint SET enabled = 0 WHERE auth_style <> 'none'",
    )
    .await;
    gateway.reload().await;
    let outcome = post(&alice, &format!("{own}/check"), &json!({})).await;
    assert_eq!(outcome, json!({"outcome": "unknown"}));
    assert!(first.take_seen().is_empty() && open.take_seen().is_empty());
    gateway.stop().await;
}

#[tokio::test]
async fn all_checks_together_ask_sixteen_endpoints_at_once() {
    let (gateway, upstream, alice) = token_gateway(&["m"]).await;
    // With the one of `token_gateway` eight, so three checks have 24 requests to make.
    let mut endpoints = Vec::new();
    for name in ["b", "c", "d", "e", "f", "g", "h"] {
        endpoints.push(gateway.endpoint(name, upstream.address, |_| {}).await);
    }
    gateway.model("n", &endpoints).await;
    let own = format!("me/tokens/{}", gateway.provider);
    put(&alice, &own, &json!({"token": "sk-alice"})).await;
    let gate = gate();
    // More than the 24 requests of three checks: a list without a reply of its own is not seen.
    for _ in 0..32 {
        upstream.script_list(Reply::default().wait(&gate).head(200, &[]).send("{}"));
    }
    let path = format!("{own}/check");
    let permits = &gateway.server.state().lists_at_once;
    let wait_free = async |n, what| {
        until(what, async || {
            (permits.available_permits() == n).then_some(())
        })
        .await;
    };
    let leaving = [
        send(&alice, "POST", &path, "").await,
        send(&alice, "POST", &path, "").await,
    ];
    wait_free(0, "no permit left").await;
    running(&upstream, 16).await;
    // Their lists are still on the way, and parsed when they arrive.
    for socket in leaving {
        assert_eq!(leave(socket).await, "");
    }
    assert_eq!(permits.available_permits(), 0);

    // One that stays gets its turn; one that leaves while it waits never asks.
    let request = alice.request(Method::POST, &format!("/gatekeeper/api/{path}"));
    let stays = spawn(request.header("x-gatekeeper-csrf", "1"));
    let waits = send(&alice, "POST", &path, "").await;
    // A change of the same user, so that the server has most likely got to the wait with the check.
    put(&alice, &own, &json!({"token": "sk-2"})).await;
    assert_eq!(leave(waits).await, "");
    gate.add_permits(32);
    let answer = stays.await.expect("the request ends");
    assert_eq!(answer, (200, r#"{"outcome":"unknown"}"#.to_owned()));
    wait_free(16, "every permit back").await;
    assert_eq!(upstream.take_seen().len(), 24);

    // Discover and Test share the same sixteen permits.
    let admin = gateway.server.connect("admin", true).await;
    let discover_upstream = Upstream::start().await;
    let left_id = gateway
        .endpoint("da", discover_upstream.address, |_| {})
        .await;
    let stayed_id = gateway
        .endpoint("db", discover_upstream.address, |_| {})
        .await;
    let left_path = format!("admin/endpoints/{left_id}/discover");
    let gate = harness::upstream::gate();
    let reply = || {
        Reply::default()
            .wait(&gate)
            .head(200, &[])
            .send(r#"{"data":[{"id":"kept-after-leave"}]}"#)
    };
    (0..20).for_each(|_| discover_upstream.script_list(reply()));
    let post_api = |path: String| {
        spawn(
            admin
                .request(Method::POST, &format!("/gatekeeper/api/{path}"))
                .header("x-gatekeeper-csrf", "1"),
        )
    };
    let test_stays = post_api(format!("admin/endpoints/{stayed_id}/test"));
    let leaving = join_all((0..15).map(|_| send(&admin, "POST", &left_path, ""))).await;
    wait_free(0, "no permit left for discover and test").await;
    running(&discover_upstream, 16).await;

    let stays = post_api(format!("admin/endpoints/{stayed_id}/discover"));
    let waits = send(&admin, "POST", &left_path, "").await;
    // 1 held by AppState, 16 held by test_stays + leaving, 2 waiting (stays + waits).
    let refs = async |n, what| {
        until(what, async || {
            (Arc::strong_count(permits) == n).then_some(())
        })
        .await;
    };
    refs(1 + 16 + 2, "both discover requests wait for a permit").await;
    assert_eq!(leave(waits).await, "");
    refs(1 + 16 + 1, "waiting discover dropped").await;

    // Leaving while a discovery runs keeps its permit until the models are stored.
    for socket in leaving {
        assert_eq!(leave(socket).await, "");
    }
    assert_eq!(permits.available_permits(), 0);
    gate.add_permits(20);
    assert_eq!(stays.await.expect("discover ends").0, 200);
    assert_eq!(test_stays.await.expect("test ends").0, 200);
    wait_free(16, "every permit back after discover").await;
    assert_eq!(discover_upstream.take_seen().len(), 17);
    // The models of the discoveries whose clients left were stored all the same.
    let providers = get(&admin, "admin/providers").await;
    let endpoint = providers[0]["endpoints"]
        .as_array()
        .expect("endpoints")
        .iter()
        .find(|endpoint| endpoint["id"] == left_id)
        .expect("the discovered endpoint");
    assert_eq!(
        endpoint["discovered"][0]["upstream_name"],
        "kept-after-leave"
    );
    gateway.stop().await;
}

#[tokio::test]
async fn providers_and_the_review_name_users_without_a_token() {
    let server = Server::start().await;
    let admin = server.connect("alice", true).await;
    seed_accounts(&server).await;
    seed_catalog(&server).await;
    set_token(server.state(), 1, 1, "sk-alice").await;
    sql(&server, "UPDATE user_token SET set_at = 1798455600000").await;
    let tokens = fixture("provider_tokens");
    assert_eq!(get(&admin, "admin/users/1/tokens").await, tokens);
    assert_eq!(get(&admin, "me/tokens").await, tokens);
    delete(&admin, "me/tokens/1").await;

    // Group 1 is alice and bob. They get openai, and two models that need no token.
    create_policies(&admin).await;
    create_group_grant(&admin).await;
    let alice = json!({"user_id": 1, "username": "alice"});
    let bob = json!({"user_id": 2, "username": "bob"});
    let missing = async || {
        let providers = get(&admin, "admin/providers").await;
        for other in &providers.as_array().expect("providers")[1..] {
            assert_eq!(other["tokens_missing"], json!([]), "{other}");
        }
        providers[0]["tokens_missing"].clone()
    };
    // The providers of the review's rows of a user whose token is missing, and of the others.
    let reviewed = async |user: usize| {
        let review = get(&admin, "admin/access-review").await;
        let models = review["users"][user]["models"].as_array().expect("models");
        let (without, rest): (Vec<_>, Vec<_>) = models
            .iter()
            .map(|model| (model["token_missing"] == true, model["provider"].clone()))
            .partition(|(is_missing, _)| *is_missing);
        let names = |rows: Vec<(bool, Value)>| {
            let mut names: Vec<_> = rows.iter().filter_map(|row| row.1.as_str()).collect();
            names.sort_unstable();
            names.dedup();
            names.join(" ")
        };
        [names(without), names(rest)]
    };
    assert_eq!(missing().await, json!([alice, bob]));
    set_token(server.state(), 1, 1, "sk-alice").await;
    assert_eq!(missing().await, json!([bob]));
    assert_eq!(reviewed(0).await, ["", "anthropic local openai"]);
    assert_eq!(reviewed(1).await, ["openai", "anthropic local"]);
    let (_, csv) = call(&admin, Method::GET, "admin/access-review.csv", None).await;
    let csv = csv.as_str().expect("text");
    for line in csv.lines().filter(|line| line.contains(",model,")) {
        let is_missing = line.starts_with("bob,") && line.contains(",openai,");
        let end = if is_missing { ",yes" } else { ",no" };
        assert!(line.ends_with(end), "{line}");
    }

    let mut switch = json!({"name": "openai", "per_user_token": false,
                            "tokens_on_new_host": "delete"});
    let off = put(&admin, "admin/providers/1", &switch).await;
    assert_eq!(off["tokens_missing"], json!([]));
    assert_eq!(reviewed(1).await, ["", "anthropic local openai"]);
    switch["per_user_token"] = true.into();
    let on = put(&admin, "admin/providers/1", &switch).await;
    assert_eq!(on["tokens_missing"], json!([bob]));
    // A user who is disabled or past the end date needs none, but the review says what is missing.
    for (enabled, ends_at) in [(false, None), (true, Some(1))] {
        let change = json!({"display_name": "", "enabled": enabled, "ends_at": ends_at,
                            "group_ids": [1]});
        put(&admin, "admin/users/2", &change).await;
        assert_eq!(missing().await, json!([]), "{change}");
    }
    assert_eq!(reviewed(1).await, ["openai", "anthropic local"]);
    server.stop().await;
}
