//! Service admins through real tunnels: what they reach in the service and in every tenant, that a
//! tenant reaches none of it, and that a removed one changes nothing any more.

use std::sync::Arc;

use gatekeeper::{
    audit::{Actor, Kind},
    state::AppState,
    store::keys,
};
use harness::{
    Server, audit, detail,
    gateway::{Gateway, list, running},
    holding,
    management::{ADMIN_ROUTES, call, delete, get, post, put, refused},
    new_key, until,
    upstream::{Upstream, gate},
    write,
};
use http::Method;
use jiff::Timestamp;
use serde_json::{Value, json};

#[cfg(test)]
pub mod harness;

const IN_A: &str = "service/tenants/a/admin";

/// The number of entries in the log of a realm, and the names of its groups.
async fn contents(state: &AppState) -> (i64, Vec<String>) {
    write(state, |t| {
        let entries = t.query_row("SELECT count(*) FROM audit_event", [], |row| row.get(0))?;
        let mut groups = t.prepare("SELECT name FROM grp ORDER BY id")?;
        let groups = groups.query_map([], |row| row.get(0))?;
        Ok((entries, groups.collect::<rusqlite::Result<_>>()?))
    })
    .await
}

#[tokio::test]
async fn every_admin_route_of_a_tenant_answers_a_service_admin_as_its_own_admin() {
    let server = Server::start().await;
    let b = server.tenant("b").await;
    let alice = server.connect("a/alice", true).await;
    let anna = server.connect("service/anna", true).await;
    for (realm, name) in [(server.state(), "only-in-a"), (&b, "only-in-b")] {
        let new = json!({"name": name, "user_ids": []});
        let base = format!(
            "service/tenants/{}/admin",
            realm.tenant().expect("a tenant")
        );
        post(&anna, &format!("{base}/groups"), &new).await;
    }
    let before = contents(&b).await;
    assert_eq!(before.1, ["only-in-b"]);

    // It names the moment it was made at.
    let timeless = |mut answer: (u16, Value)| {
        if let Some(answer) = answer.1.as_object_mut() {
            answer.remove("generated_at");
        }
        answer
    };
    let unknown = [(Method::GET, "nothing"), (Method::PATCH, "users")];
    for (method, path) in ADMIN_ROUTES.into_iter().chain(unknown) {
        // What is still queued for the log would be in one of the two answers only.
        contents(server.state()).await;
        let own = call(&alice, method.clone(), &format!("admin/{path}"), Some("{}")).await;
        let of_service = call(&anna, method.clone(), &format!("{IN_A}/{path}"), Some("{}")).await;
        let text = of_service.1.to_string();
        assert!(!text.contains("only-in-b"), "{method} {path}: {text}");
        assert_eq!(timeless(of_service), timeless(own), "{method} {path}");
    }
    assert_eq!(contents(&b).await, before);
    let missing = refused(&anna, Method::GET, "service/tenants/ghost/admin/users", "").await;
    assert_eq!(missing, (404, "not_found".to_owned()));
    server.stop().await;
}

#[tokio::test]
async fn a_service_admin_acts_in_a_tenant_under_their_own_name() {
    let server = Server::start().await;
    let b = server.tenant("b").await;
    server.add_key("a/alice", &new_key(), true).await;
    server.add_key("a/alice", &new_key(), false).await;
    let bob = server.user("a/bob").await;
    let key = server.add_key("a/bob", &new_key(), false).await;
    assert_ne!(bob, key, "swapped ids must not pass");
    let anna = server.connect("service/anna", true).await;
    assert_eq!(server.user("service/anna").await, 1, "the id of a's alice");

    let path = format!("{IN_A}/users/{bob}/keys/{key}");
    let renamed = put(&anna, &path, &json!({"name": "desk", "is_admin": false})).await;
    assert_eq!(
        (&renamed["id"], &renamed["name"]),
        (&json!(key), &json!("desk"))
    );
    let changed = server
        .audit(Kind::AdminChanged)
        .await
        .pop()
        .expect("audited");
    assert_eq!(changed.target.as_deref(), Some("bob/laptop"));
    assert_eq!(
        (changed.username.as_deref(), changed.user_id),
        (Some("service/anna"), None)
    );

    // The query arrives too. Each connection opens a tenant once.
    let opened = get(&anna, &format!("{IN_A}/audit?kind=admin.opened")).await;
    let [entry] = &opened["events"].as_array().expect("events")[..] else {
        panic!("{opened}")
    };
    assert_eq!(entry["username"], "service/anna");
    assert_eq!(entry["conn_id"], json!(changed.conn_id));
    get(&anna, "service/tenants/b/admin/users").await;
    get(&anna, "service/tenants/b/admin/users").await;
    let again = server.connect("service/anna", true).await;
    get(&again, &format!("{IN_A}/users")).await;
    for (state, count) in [(server.state(), 2), (&b, 1), (&server.realm("service"), 0)] {
        let opened = audit(state, Kind::AdminOpened).await;
        assert_eq!(opened.len(), count, "{:?}", state.realm);
    }
    server.stop().await;
}

#[tokio::test]
async fn the_service_manages_what_is_its_own() {
    let server = Server::start().await;
    let anna = server.connect("service/anna", true).await;
    let service = server.realm("service");
    let me = get(&anna, "me").await;
    assert_eq!(
        (&me["role"], &me["username"], &me["organization"]),
        (&json!("service"), &json!("anna"), &Value::Null)
    );
    let keys = get(&anna, "me/keys").await;
    assert_eq!(keys[0]["id"], me["key_id"]);

    let provider = |per_user_token: bool| {
        let on_new_host = per_user_token.then_some("delete");
        json!({"name": "global", "per_user_token": per_user_token, "tokens_on_new_host": on_new_host})
    };
    let created = post(&anna, "service/providers", &provider(false)).await;
    let own = format!("service/providers/{}", created["id"]);
    let with_tokens = provider(true).to_string();
    for (method, path) in [(Method::POST, "service/providers"), (Method::PUT, &*own)] {
        let answer = refused(&anna, method.clone(), path, &with_tokens).await;
        assert_eq!(answer, (400, "invalid_request".to_owned()), "{method}");
    }
    let entry = audit(&service, Kind::AdminChanged).await.pop();
    let entry = entry.expect("audited");
    assert_eq!(entry.username.as_deref(), Some("service/anna"));
    assert_eq!(entry.target.as_deref(), Some("global"));
    for path in ["users", "models", "audit", "settings"] {
        get(&anna, &format!("service/{path}")).await;
    }
    // No model is there to be priced.
    assert_eq!(put(&anna, "service/prices", &json!([])).await, json!([]));
    assert_eq!(get(&anna, &format!("{IN_A}/providers")).await, json!([]));

    // Neither models nor anything of a tenant.
    for path in [
        "me/models",
        "me/tokens",
        "me/usage?from=0&to=1&bucket=day",
        "admin/users",
        "service/policies",
        "service/users/1/tokens",
    ] {
        let answer = refused(&anna, Method::GET, path, "").await;
        assert_eq!(answer, (404, "not_found".to_owned()), "{path}");
    }
    let models = harness::refusal(anna.request(Method::GET, "/v1/models")).await;
    assert_eq!(models, (404, "not_found".to_owned()));

    let keys = format!("service/users/{}/keys", me["user_id"]);
    let own_key = format!("{keys}/{}", me["key_id"]);
    let answer = refused(&anna, Method::DELETE, &own_key, "").await;
    assert_eq!(answer, (409, "last_admin_key".to_owned()));

    let invites = format!("service/users/{}/invites", me["user_id"]);
    let public_key = new_key().public_key().to_openssh().expect("text");
    let pasted = json!({"name": "desk", "public_key": public_key});
    for (method, path, mut body) in [
        (Method::POST, keys, pasted),
        (Method::PUT, own_key, json!({"name": "renamed"})),
        (Method::POST, invites, json!({})),
    ] {
        body["is_admin"] = false.into();
        let everyday = call(&anna, method.clone(), &path, Some(&body.to_string())).await;
        let message = &everyday.1["error"]["message"];
        let expected = (400, &json!("A service admin has only admin keys."));
        assert_eq!((everyday.0, message), expected, "{method} {path}");
        body["is_admin"] = true.into();
        let admin = call(&anna, method.clone(), &path, Some(&body.to_string())).await;
        assert_eq!(admin.0, 200, "{method} {path}: {}", admin.1);
    }
    server.stop().await;
}

#[tokio::test]
async fn a_tenant_reaches_nothing_of_the_service() {
    let server = Server::start().await;
    let b = server.tenant("b").await;
    let before = contents(&b).await;
    let admin = server.connect("a/alice", true).await;
    let everyday = server.connect("a/bob", false).await;
    for client in [&admin, &everyday] {
        for (method, path) in [
            (Method::GET, "service/users"),
            (Method::PUT, "service/settings"),
            (Method::GET, "service/nothing"),
            (Method::GET, "service/tenants/a/admin/users"),
            (Method::POST, "service/tenants/b/admin/groups"),
        ] {
            let answer = refused(client, method.clone(), path, "{}").await;
            let expected = (403, "service_admin_required".to_owned());
            assert_eq!(answer, expected, "{method} {path}");
        }
    }
    let denied = &server.audited(Kind::AdminDenied, 1).await[0];
    assert_eq!(denied.username.as_deref(), Some("alice"));
    let expected = json!({"method": "GET", "path": "/gatekeeper/api/service/users"});
    assert_eq!(detail(denied), expected);
    assert_eq!(contents(&b).await, before);
    server.stop().await;
}

/// The key as a path of the service's API.
async fn key_of(server: &Server, name: &str) -> String {
    let user = server.user(&format!("service/{name}")).await;
    let service = server.realm("service");
    let key = write(&service, move |t| Ok(keys::list(t, user)?[0].id));
    format!("service/users/{user}/keys/{}", key.await)
}

#[tokio::test]
async fn a_change_that_waits_in_a_tenant_while_its_key_is_removed_is_refused() {
    let server = Server::start().await;
    let root = Arc::new(server.connect("service/root", true).await);
    let service = server.realm("service");
    let a = Arc::clone(server.state());
    let rights = &service.shared.rights;
    let add_group = |client: &harness::Client| {
        let request = client
            .request(Method::POST, &format!("/gatekeeper/api/{IN_A}/groups"))
            .header("x-gatekeeper-csrf", "1")
            .body(json!({"name": "late", "user_ids": []}).to_string());
        // The connection may end before the answer.
        tokio::spawn(request.send())
    };
    // A change in a tenant takes the lock along into the queue of the tenant's writer.
    let queued = async || {
        until("a queued change", async || {
            (Arc::strong_count(rights) > 1).then_some(())
        })
        .await;
    };

    // It waits for the tenant's writer. The removal does not.
    let early = server.connect("service/early", true).await;
    let key = key_of(&server, "early").await;
    let writer = holding(&a);
    let change = add_group(&early);
    queued().await;
    delete(&root, &key).await;
    drop(writer);
    let _ = change.await;
    let denied = &server.audited(Kind::AdminDenied, 1).await[0];
    assert_eq!(denied.username.as_deref(), Some("service/early"));

    // Its turn comes while the removal waits for the service's writer.
    let late = server.connect("service/late", true).await;
    let key = key_of(&server, "late").await;
    let writer = holding(&service);
    let removal = tokio::spawn({
        let root = Arc::clone(&root);
        async move { delete(&root, &key).await }
    });
    until("a removal that runs", async || {
        rights.try_read().is_err().then_some(())
    })
    .await;
    let change = add_group(&late);
    queued().await;
    drop(writer);
    removal.await.expect("removed");
    let _ = change.await;
    let denied = &server.audited(Kind::AdminDenied, 2).await[1];
    assert_eq!(denied.username.as_deref(), Some("service/late"));
    assert_eq!(contents(&a).await.1, [""; 0]);
    server.stop().await;
}

#[tokio::test]
async fn a_removed_service_admin_sends_out_no_api_key_and_stores_no_models() {
    let gateway = Gateway::start().await;
    let server = &gateway.server;
    let upstream = Upstream::start().await;
    let endpoint = gateway.endpoint("gpu", upstream.address, |_| {}).await;
    let [discover, test] =
        ["discover", "test"].map(|what| format!("{IN_A}/endpoints/{endpoint}/{what}"));
    let alice = server.connect("a/alice", true).await;
    server.connect("service/root", true).await;
    let anna = server.connect("service/anna", true).await;
    let key_id = get(&anna, "me").await["key_id"].as_i64().expect("an id");
    let expected = (403, "admin_key_required".to_owned());

    // Losing the right while waiting for a list permit sends no request to the endpoint.
    let service = server.realm("service");
    let permits = Arc::clone(&server.state().lists_at_once);
    let set_admin = |admin: bool| {
        write(&service, move |t| {
            Ok(t.execute(
                "UPDATE user_key SET is_admin = ?1 WHERE id = ?2",
                (admin, key_id),
            )?)
        })
    };
    let check_refs = async |count: usize, what: &'static str| {
        until(what, async || {
            (Arc::strong_count(&service.shared.rights) == count).then_some(())
        })
        .await;
    };
    upstream.script_list(list(&["waited"]));
    for path in [&discover, &test] {
        let all = Arc::clone(&permits)
            .acquire_many_owned(16)
            .await
            .expect("open");
        let hold = service.shared.rights.write().await;
        let revoke = async {
            check_refs(2, "first check").await;
            drop(hold);
            check_refs(1, "first check done").await;
            set_admin(false).await;
            drop(all);
        };
        let (answer, ()) = tokio::join!(refused(&anna, Method::POST, path, ""), revoke);
        assert_eq!(answer, expected, "{path}");
        assert_eq!(upstream.take_seen().len(), 0, "{path}");
        set_admin(true).await;
    }
    post(&anna, &test, &json!({})).await;
    assert_eq!(upstream.take_seen().len(), 1);

    // The key goes while the endpoint answers, and without the connection, which the API would end.
    let gate = gate();
    upstream.script_list(list(&["late"]).wait(&gate));
    let removal = async {
        running(&upstream, 1).await;
        write(&server.realm("service"), move |t| {
            keys::delete(t, Timestamp::now(), Actor::default(), key_id)
        })
        .await;
        gate.add_permits(1);
    };
    let (late, ()) = tokio::join!(refused(&anna, Method::POST, &discover, ""), removal);
    assert_eq!(late, expected, "while it is asked");
    assert_eq!(upstream.take_seen().len(), 1);

    for path in [discover, test] {
        upstream.script_list(list(&["later"]));
        let answer = refused(&anna, Method::POST, &path, "").await;
        assert_eq!(answer, expected, "{path}");
        assert_eq!(upstream.take_seen().len(), 0, "{path}");
    }
    let providers = get(&alice, "admin/providers").await;
    assert_eq!(providers[0]["endpoints"][0]["discovered"], json!([]));
    gateway.stop().await;
}
