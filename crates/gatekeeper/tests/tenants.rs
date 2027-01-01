//! Tenants that a service admin creates, changes and deletes while the server runs, through real
//! tunnels.

use std::sync::Arc;

use gatekeeper::{audit::Kind, files::database_path, realm::Realm, ssh::Timing};
use gk_client::tunnel::TunnelState;
use gk_policy::BlockSettings;
use harness::{
    Server, audit, detail,
    gateway::{Gateway, chat, ok, text},
    globals::provider_named,
    management::{call, delete, fixture, get, next_limits, post, put, refused},
    new_key, pass, until,
    upstream::Upstream,
    within, write,
};
use http::Method;
use jiff::{Timestamp, ToSpan as _};
use life::{
    SECOND, TENANTS, all_closed, change, folder, hold_reads, last_reason, listed, new_tenant,
    removed, rows, suspend, users_and_entries, with_forgotten,
};
use serde_json::{Value, json};

#[cfg(test)]
pub mod harness;

#[cfg(test)]
pub mod life {
    use std::{
        path::{Path, PathBuf},
        sync::{Arc, mpsc},
        time::Duration,
    };

    use gatekeeper::{
        audit::Kind,
        config::Config,
        files::{self, database_path},
        realm::Realm,
        state::AppState,
    };
    use rusqlite::Connection;
    use serde_json::{Value, json};
    use tokio::sync::oneshot;

    use super::harness::{
        Client, Server, audit, detail,
        management::{get, put, with_fields},
        until, within, write,
    };

    pub const SECOND: Duration = Duration::from_secs(1);
    pub const TENANTS: &str = "service/tenants";

    /// What a tenant called `slug` is created with.
    pub fn new_tenant(slug: &str) -> Value {
        json!({
            "slug": slug, "name": slug, "company": "", "contact": "", "email": "", "note": "",
            "ends_at": null, "max_users": "unlimited", "max_connections": "unlimited",
            "max_providers": "unlimited", "public_only": true,
        })
    }

    /// The tenant as the list shows it.
    pub async fn listed(anna: &Client, slug: &str) -> Value {
        let list = get(anna, TENANTS).await;
        let mut list = list.as_array().expect("a list").iter();
        let tenant = list.find(|tenant| tenant["slug"] == slug);
        tenant.expect("a tenant").clone()
    }

    /// Changes some fields of a tenant.
    pub async fn change(anna: &Client, slug: &str, fields: &Value) -> Value {
        let tenant = with_fields(listed(anna, slug).await, fields);
        put(anna, &format!("{TENANTS}/{slug}"), &tenant).await
    }

    pub async fn suspend(anna: &Client, slug: &str, suspended: bool) -> Value {
        let path = format!("{TENANTS}/{slug}/suspended");
        put(anna, &path, &json!({ "suspended": suspended })).await
    }

    /// Takes the places of all reads of a realm until the senders are dropped.
    pub async fn hold_reads(state: &Arc<AppState>) -> Vec<mpsc::Sender<()>> {
        let mut holding = Vec::new();
        for _ in 0..16 {
            let (release, held) = mpsc::channel();
            let (started, is_started) = oneshot::channel();
            let hold = move |_: &Connection| {
                let _ = started.send(());
                // Fails when the sender is dropped.
                let _ = held.recv();
                Ok::<_, rusqlite::Error>(())
            };
            let state = Arc::clone(state);
            tokio::spawn(async move { state.db.read(hold).await });
            is_started.await.expect("a free place");
            holding.push(release);
        }
        holding
    }

    pub async fn removed(folder: &Path) {
        let is_gone = async || (!folder.exists()).then_some(());
        until("the removal of the folder", is_gone).await;
    }

    pub async fn all_closed(state: &AppState) {
        let closed = until("closed connections", async || {
            (state.conns.count() == 0).then_some(())
        });
        within(SECOND, "the end of all connections", closed).await;
    }

    /// The reason of the last entry of this kind.
    pub async fn last_reason(state: &AppState, kind: Kind) -> Value {
        let last = audit(state, kind).await.pop();
        detail(&last.expect("an entry"))["reason"].clone()
    }

    pub fn folder(config: &Config, id: i64) -> PathBuf {
        let mut path = database_path(config, Realm::Tenant(id));
        path.pop();
        path
    }

    /// A server with the folder of tenant 2, which its service does not know, so the next tenant gets
    /// the same id. `fill` adds to the tenant's database; `overwrite` replaces `tenant.db` with the
    /// given bytes.
    pub async fn with_forgotten(
        fill: Option<&'static str>,
        overwrite: Option<&'static [u8]>,
    ) -> Server {
        let server = Server::start().await;
        let config = server.state().shared.config.clone();
        let [service, tenant] =
            [Realm::Service, Realm::Tenant(2)].map(|realm| database_path(&config, realm));
        let [backup, replacement] = ["bak", "replace"].map(|name| service.with_extension(name));
        if let Some(bytes) = overwrite {
            tokio::fs::write(&replacement, bytes)
                .await
                .expect("writable");
        }
        let copy = |from: &Path, to: &Path| std::fs::copy(from, to).map(drop).expect("copies");
        let server = server.restart(|_| copy(&service, &backup)).await;
        let forgotten = server.tenant("b").await;
        if let Some(fill) = fill {
            write(&forgotten, |t| Ok(t.execute(fill, [])?)).await;
        }
        drop(forgotten);
        let forget = |_: &Config| {
            copy(&backup, &service);
            if overwrite.is_some() {
                copy(&replacement, &tenant);
            }
        };
        server.restart(forget).await
    }

    /// How many users and audit entries the database of a tenant that is not served has.
    pub async fn users_and_entries(config: &Config, id: i64) -> (i64, i64) {
        let db = files::database(config, Realm::Tenant(id)).expect("opens");
        let count = "SELECT (SELECT count(*) FROM user), (SELECT count(*) FROM audit_event)";
        let counts =
            db.read(move |conn| conn.query_row(count, [], |row| Ok((row.get(0)?, row.get(1)?))));
        counts.await.expect("a valid query")
    }

    /// `<slug> <name> <contact fields> <whether it is deleted>` of every row, also of deleted tenants.
    pub async fn rows(server: &Server) -> Vec<String> {
        write(&server.realm("service"), |t| {
            let mut rows = t.prepare(
                "SELECT concat_ws(' ', slug, name, company || contact || email || note, \
                 deleted_at IS NOT NULL) FROM tenant ORDER BY id",
            )?;
            let rows = rows.query_map([], |row| row.get(0))?;
            Ok(rows.collect::<rusqlite::Result<_>>()?)
        })
        .await
    }
}

#[tokio::test]
async fn a_new_tenant_is_served_at_once_and_every_change_is_in_the_log_of_the_service() {
    let server = Server::start().await;
    let anna = server.connect("service/anna", true).await;
    let mut expected = fixture("tenants")[1].clone();
    expected["users"] = 0.into();
    let mut new = expected.clone();
    new["name"] = " Globex ".into();
    let created = post(&anna, TENANTS, &new).await;
    expected["created_at"] = created["created_at"].clone();
    let suspended = expected.clone();
    expected["suspended"] = false.into();
    expected["status"] = "active".into();
    assert_eq!(created, expected);
    server.connect("globex/bob", false).await;
    assert_eq!(listed(&anna, "globex").await["users"], 1);

    let answer = suspend(&anna, "globex", true).await;
    assert_eq!(
        (&answer["status"], &answer["users"]),
        (&json!("suspended"), &json!(1))
    );
    // Of a form that was opened before the suspension.
    let changed = json!({"suspended": false, "name": "New", "email": "new@globex.example"});
    let answer = change(&anna, "globex", &changed).await;
    assert_eq!(
        (&answer["note"], &answer["status"]),
        (&suspended["note"], &suspended["status"])
    );
    let entries = audit(&server.realm("service"), Kind::AdminChanged).await;
    let entries: Vec<_> = entries
        .iter()
        .filter(|entry| entry.target.as_deref() == Some("globex"))
        .map(|entry| {
            assert_eq!(entry.username.as_deref(), Some("service/anna"));
            detail(entry)
        })
        .collect();
    let changed = "changed";
    assert_eq!(
        entries,
        [
            json!({"object": "tenant", "old": null, "new": {"name": "Globex", "company": changed,
                "contact": changed, "email": changed, "note": changed, "ends_at": null,
                "max_users": 25, "max_connections": 40, "max_providers": 0, "public_only": true}}),
            json!({"object": "tenant", "old": {"suspended": false}, "new": {"suspended": true}}),
            json!({"object": "tenant", "old": {"name": "Globex"},
                "new": {"name": "New", "email": "changed"}}),
        ]
    );
    server.stop().await;
}

#[tokio::test]
async fn a_change_that_is_not_valid_changes_nothing() {
    let server = Server::start().await;
    let anna = server.connect("service/anna", true).await;
    let before = get(&anna, TENANTS).await;
    for (field, value, expected) in [
        ("slug", json!("a"), (409, "name_taken")),
        ("slug", json!("service"), (400, "invalid_request")),
        ("name", json!(" "), (400, "invalid_request")),
        ("company", json!("a\nb"), (400, "invalid_request")),
        ("contact", json!("x".repeat(201)), (400, "invalid_request")),
        ("note", json!("x".repeat(2001)), (400, "invalid_request")),
        ("note", json!("a\u{202e}b"), (400, "invalid_request")),
        ("ends_at", json!(i64::MAX), (400, "invalid_request")),
        ("max_users", json!(-1), (400, "invalid_request")),
    ] {
        let mut new = new_tenant("b");
        new[field] = value.clone();
        let answer = refused(&anna, Method::POST, TENANTS, &new.to_string()).await;
        assert_eq!(
            answer,
            (expected.0, expected.1.to_owned()),
            "{field}: {value}"
        );
    }
    let mut incomplete = before[0].clone();
    let fields = incomplete.as_object_mut().expect("a tenant");
    fields.remove("ends_at");
    let complete = before[0].to_string();
    let (invalid, missing) = ((400, "invalid_request"), (404, "not_found"));
    for (method, path, body, expected) in [
        (Method::PUT, "a", &*incomplete.to_string(), invalid),
        (Method::PUT, "a/suspended", "{}", invalid),
        (Method::PUT, "ghost", &complete, missing),
        (Method::PUT, "ghost/suspended", &complete, missing),
        (Method::DELETE, "ghost", "", missing),
    ] {
        let answer = refused(&anna, method.clone(), &format!("{TENANTS}/{path}"), body).await;
        let expected = (expected.0, expected.1.to_owned());
        assert_eq!(answer, expected, "{method} {path}");
    }
    assert_eq!(get(&anna, TENANTS).await, before);
    // The first tenant was not created by hand, and nothing above took its id.
    let mut with_lines = new_tenant("b");
    with_lines["note"] = "one\ntwo".into();
    let created = post(&anna, TENANTS, &with_lines).await;
    assert_eq!(
        (&created["id"], &created["note"]),
        (&json!(2), &json!("one\ntwo"))
    );
    server.stop().await;
}

#[tokio::test]
async fn a_suspended_or_ended_tenant_has_no_connections_until_it_is_resumed() {
    let server = Server::start().await;
    let anna = server.connect("service/anna", true).await;
    let b = server.tenant("b").await;
    let other = server.connect("a/alice", false).await;
    let key = new_key();
    server.add_key("b/bob", &key, false).await;
    let end = Timestamp::now() + 1.hour();
    let ended = Timestamp::now() - 1.hour();
    let set = async |suspended, ends_at: Timestamp| {
        suspend(&anna, "b", suspended).await;
        change(&anna, "b", &json!({"ends_at": ends_at.as_millisecond()})).await
    };
    for (suspended, ends_at, reason) in [
        (true, end, "tenant_suspended"),
        (false, ended, "tenant_ended"),
    ] {
        let bob = server.client("b/bob", Arc::clone(&key));
        let mut limits = bob.tunnel.limits();
        assert_eq!(next_limits(&mut limits).await, json!([]));
        let answer = set(suspended, ends_at).await;
        assert_eq!(answer["status"], reason.trim_start_matches("tenant_"));
        all_closed(&b).await;
        // The client tries again and hears that it may not.
        bob.failed().await;
        assert_eq!(next_limits(&mut limits).await, Value::Null);
        assert_eq!(last_reason(&b, Kind::ConnectionClosed).await, reason);
        assert_eq!(last_reason(&b, Kind::LoginRefused).await, reason);
        set(false, end).await;
    }

    // The end comes while bob is connected. The loop of the server passes the time in.
    let bob = server.client("b/bob", key);
    bob.connected().await;
    server
        .running()
        .tenants()
        .close_ended(end - 1.millisecond());
    assert_eq!(get(&bob, "me").await["username"], "bob");
    server.running().tenants().close_ended(end);
    all_closed(&b).await;
    assert_eq!(get(&other, "me").await["username"], "alice");
    server.stop().await;
}

#[tokio::test]
async fn a_change_of_a_tenant_is_in_force_although_the_service_cannot_reload() {
    let server = Server::start().await;
    let config = server.state().shared.config.clone();
    let anna = server.connect("service/anna", true).await;
    let b = server.tenant("b").await;
    let _bob = server.connect("b/bob", false).await;
    write(&server.realm("service"), |t| {
        let damaged = "INSERT INTO setting (key, value) VALUES ('public_address', '{')";
        Ok(t.execute(damaged, [])?)
    })
    .await;
    let fails = async |method: Method, path: &str, body: Value| {
        let path = format!("{TENANTS}{path}");
        let answer = refused(&anna, method, &path, &body.to_string()).await;
        assert_eq!(answer, (500, "internal_error".to_owned()), "{path}");
    };
    fails(Method::PUT, "/b/suspended", json!({"suspended": true})).await;
    all_closed(&b).await;
    fails(Method::DELETE, "/b", Value::Null).await;
    assert!(server.running().tenants().get("b").is_none());
    removed(&folder(&config, 2)).await;
    fails(Method::POST, "", new_tenant("c")).await;
    server.connect("c/carol", false).await;
    server.stop().await;
}

#[tokio::test]
async fn no_busy_realm_holds_up_a_suspension() {
    let server = Server::start().await;
    let anna = server.connect("service/anna", true).await;
    let b = server.tenant("b").await;
    let c = server.tenant("c").await;
    let _carol = server.connect("c/carol", false).await;
    let held = hold_reads(&b).await;
    let others = async {
        // The answer about b still waits for the count of its users.
        let is_suspended = async || b.standing.load().suspended.then_some(());
        until("the suspension of b", is_suspended).await;
        let suspended = suspend(&anna, "c", true);
        tokio::join!(suspended, all_closed(&c), get(&anna, TENANTS))
    };
    let answers = Box::pin(async { tokio::join!(suspend(&anna, "b", true), others) });
    // Each answer waits 2 seconds for b to reload, and 2 for the count of its users.
    let (busy, (suspended, (), list)) = within(7 * SECOND, "the answers", answers).await;
    assert_eq!(suspended["status"], "suspended");
    for b in [&busy, &list[1]] {
        let shown = ["status", "users", "providers"].map(|field| &b[field]);
        assert_eq!(shown, [&json!("suspended"), &Value::Null, &Value::Null]);
    }
    // A test of an endpoint changes nothing, so it does not wait for b.
    let test = refused(&anna, Method::POST, "service/endpoints/99/test", "");
    let test = within(SECOND, "the test of an endpoint", test).await;
    assert_eq!(test, (404, "not_found".to_owned()));
    drop(held);

    suspend(&anna, "c", false).await;
    let _carol = server.connect("c/carol", false).await;
    let held = hold_reads(&server.realm("service")).await;
    tokio::join!(suspend(&anna, "c", true), async {
        all_closed(&c).await;
        drop(held);
    });
    server.stop().await;
}

#[tokio::test]
async fn a_deletion_goes_on_until_the_log_is_exported_also_after_a_restart() {
    let server = Server::start_with(Timing::default(), |config| {
        // This folder is missing.
        config.audit_file = Some("later/audit.jsonl".into());
    })
    .await;
    let config = server.state().shared.config.clone();
    let anna = server.connect("service/anna", true).await;
    server.tenant("b").await;
    server.connect("b/bob", false).await;
    suspend(&anna, "b", true).await;
    let b = format!("{TENANTS}/b");
    let time = async {
        let is_closed = async || server.running().tenants().get("b").is_none().then_some(());
        until("the end of b", is_closed).await;
        for _ in 0..15 {
            pass(SECOND).await;
            tokio::time::sleep(SECOND / 50).await;
        }
    };
    tokio::select! {
        () = delete(&anna, &b) => {}
        () = time => panic!("the answer waits for the export"),
    }
    let folder = folder(&config, 2);
    let file = config.audit_file.as_ref().expect("on");
    let server = server
        .restart(|_| {
            assert!(folder.exists(), "its log is in no file yet");
            std::fs::create_dir(file.parent().expect("a folder")).expect("a new folder");
        })
        .await;
    removed(&folder).await;
    let exported = tokio::fs::read_to_string(file).await;
    let exported = exported.expect("the export file");
    let is_login = |line: &str| line.contains(r#""tenant":"b""#) && line.contains("login.accepted");
    assert!(exported.lines().any(is_login), "{exported}");
    server.stop().await;
}

#[tokio::test]
async fn a_deleted_tenant_leaves_its_name_its_exported_log_and_nothing_else() {
    let server = Server::start().await;
    let config = server.state().shared.config.clone();
    let anna = server.connect("service/anna", true).await;
    let mut new = new_tenant("b");
    for field in ["company", "contact", "email", "note"] {
        new[field] = "PERSONAL".into();
    }
    post(&anna, TENANTS, &new).await;
    let bob = server.connect("b/bob", false).await;
    let b = format!("{TENANTS}/b");
    let refuse = async |path: &str| refused(&anna, Method::DELETE, path, "").await;
    assert_eq!(refuse(&b).await, (409, "tenant_active".to_owned()));
    suspend(&anna, "b", true).await;
    delete(&anna, &b).await;
    bob.failed().await;
    let entry = audit(&server.realm("service"), Kind::AdminChanged).await;
    let entry = entry.last().expect("an entry");
    let who = (entry.username.as_deref(), entry.target.as_deref());
    assert_eq!(who, (Some("service/anna"), Some("b")));
    let deleted = json!({"object": "tenant", "old": {"name": "b"}, "new": null});
    assert_eq!(detail(entry), deleted);
    assert!(!folder(&config, 2).exists());
    assert_eq!(refuse(&b).await, (404, "not_found".to_owned()));
    let gone = refused(&anna, Method::GET, &format!("{b}/admin/users"), "").await;
    assert_eq!(gone, (404, "not_found".to_owned()));
    let exported = tokio::fs::read_to_string(config.audit_file.as_ref().expect("on"));
    let exported = exported.await.expect("the export file");
    let closed = |line: &str| {
        line.contains(r#""tenant":"b""#) && line.contains(r#""reason":"tenant_suspended""#)
    };
    assert!(exported.lines().any(closed), "{exported}");
    assert!(!exported.contains("PERSONAL"), "{exported}");

    // The slug is free, and the new tenant has nothing of the old one.
    post(&anna, TENANTS, &new_tenant("b")).await;
    assert_eq!(listed(&anna, "b").await["id"], 3);
    assert_eq!(get(&anna, &format!("{b}/admin/users")).await, json!([]));
    assert_eq!(rows(&server).await, ["a Tenant a  0", "b b  1", "b b  0"]);

    // What is left of a deletion is removed by the next start, also without a database.
    let left = folder(&config, 2);
    let server = server
        .restart(|_| std::fs::create_dir(&left).expect("a new folder"))
        .await;
    removed(&left).await;
    assert!(folder(&config, 3).exists());
    let anna = server.connect("service/anna", true).await;
    suspend(&anna, "a", true).await;
    suspend(&anna, "b", true).await;
    delete(&anna, &b).await;
    let last = refused(&anna, Method::DELETE, &format!("{TENANTS}/a"), "").await;
    assert_eq!(last, (409, "last_tenant".to_owned()));
    server.stop().await;
}

#[tokio::test]
async fn a_new_tenant_replaces_what_is_left_of_an_unfinished_one_but_no_data() {
    let user = "INSERT INTO user (username, display_name, enabled, created_at) \
                VALUES ('bob', '', 1, 0)";
    let entry = "INSERT INTO audit_event (id, ts, severity, kind, detail, count, hash) \
                 VALUES (1, 1800000000000, 'info', 'admin.changed', '{}', 1, '')";
    let damaged: &[u8] = b"not a sqlite database";
    for (case, fill, overwrite, expected) in [
        ("users", Some(user), None, Some(Some((1, 0)))),
        ("audit entries", Some(entry), None, Some(Some((0, 1)))),
        ("unreadable database", None, Some(damaged), Some(None)),
        ("no rows", None, None, None),
        (
            "a schema of another version",
            Some("PRAGMA user_version = 2"),
            None,
            None,
        ),
        ("an empty file", None, Some(b"".as_slice()), None),
    ] {
        let server = Box::pin(with_forgotten(fill, overwrite)).await;
        let config = server.state().shared.config.clone();
        let anna = server.connect("service/anna", true).await;
        let new = new_tenant("b").to_string();
        let (status, answer) = call(&anna, Method::POST, TENANTS, Some(&new)).await;
        let Some(expected) = expected else {
            assert_eq!((status, &answer["id"]), (200, &json!(2)), "{case}");
            server.connect("b/bob", false).await;
            server.stop().await;
            continue;
        };
        assert_eq!(
            (status, answer["error"]["code"].as_str()),
            (409, Some("tenant_folder_in_use")),
            "{case}: {answer}"
        );
        let message = answer["error"]["message"].as_str().unwrap_or_default();
        assert!(
            !message.contains(&folder(&config, 2).display().to_string()),
            "{case}: path leaked into response: {message}"
        );
        assert_eq!(rows(&server).await, ["a Tenant a  0"], "{case}");
        if let Some(counts) = expected {
            assert_eq!(users_and_entries(&config, 2).await, counts, "{case}");
        } else {
            let bytes = tokio::fs::read(database_path(&config, Realm::Tenant(2)))
                .await
                .expect("still there");
            assert_eq!(bytes, damaged, "{case}");
        }
        server.stop().await;
    }
}

#[tokio::test]
async fn a_tenant_without_a_usable_database_is_listed_and_can_be_deleted() {
    let server = Server::start().await;
    server.tenant("b").await;
    server.user("b/bob").await;
    let key = new_key();
    server.add_key("b/bob", &key, false).await;
    let config = server.state().shared.config.clone();
    let database = database_path(&config, Realm::Tenant(2));
    let server = server
        .restart(|_| std::fs::rename(&database, database.with_extension("bak")).expect("moves"))
        .await;
    let anna = server.connect("service/anna", true).await;
    server.connect("a/alice", false).await;
    let b = listed(&anna, "b").await;
    let counts = (&b["users"], &b["connections"], &b["providers"]);
    assert_eq!(b["status"], "unavailable");
    assert_eq!(counts, (&Value::Null, &json!(0), &Value::Null));
    server.client("b/bob", key).failed().await;
    let service = server.realm("service");
    assert_eq!(
        last_reason(&service, Kind::LoginRefused).await,
        "unknown_tenant"
    );
    // Without a the server could not start again.
    suspend(&anna, "a", true).await;
    let last = refused(&anna, Method::DELETE, &format!("{TENANTS}/a"), "").await;
    assert_eq!(last, (409, "last_tenant".to_owned()));
    let b = suspend(&anna, "b", true).await;
    assert_eq!(
        (&b["suspended"], &b["status"]),
        (&json!(true), &json!("unavailable"))
    );
    delete(&anna, &format!("{TENANTS}/b")).await;
    assert!(!folder(&config, 2).exists());
    server.stop().await;
}

#[tokio::test]
async fn a_quota_stops_what_is_new_and_removes_nothing() {
    let server = Server::start().await;
    let anna = server.connect("service/anna", true).await;
    let alice = server.connect("a/alice", true).await;
    let user = |name: &str| json!({"username": name, "display_name": "", "ends_at": null, "group_ids": []});
    post(&alice, "admin/providers", &provider_named("zero")).await;
    let (created, full) = ((200, None), (409, Some("quota_reached")));
    for (quota, path, new) in [
        ("max_users", "admin/users", &user as &dyn Fn(&str) -> Value),
        ("max_providers", "admin/providers", &provider_named),
    ] {
        // One is there.
        for (max, name, expected) in [
            (json!(1), "one", full),
            (json!(2), "one", created),
            (json!(2), "two", full),
            (json!(0), "two", full),
            (json!("unlimited"), "two", created),
            (json!(0), "three", full),
        ] {
            change(&anna, "a", &json!({ quota: max })).await;
            let body = new(name).to_string();
            let (status, answer) = call(&alice, Method::POST, path, Some(&body)).await;
            let code = answer["error"]["code"].as_str();
            assert_eq!((status, code), expected, "{quota} {max}: {answer}");
        }
        let left = get(&alice, path).await;
        assert_eq!(left.as_array().map(Vec::len), Some(3), "{quota}");
    }
    change(&anna, "a", &json!({"max_users": "unlimited"})).await;

    let bob = server.connect("a/bob", false).await;
    let answer = change(&anna, "a", &json!({"max_connections": 1})).await;
    assert_eq!(answer["connections"], 2);
    get(&bob, "me").await;
    let key = new_key();
    server.add_key("a/carol", &key, false).await;
    let carol = server.client("a/carol", key);
    let is_settled = |state: &TunnelState| *state != TunnelState::Connecting;
    let state = carol.reached("refused", is_settled).await;
    assert!(
        matches!(state, TunnelState::Reconnecting { .. }),
        "{state:?}"
    );
    let reason = last_reason(server.state(), Kind::LoginRefused).await;
    assert_eq!(reason, "tenant_connections");
    change(&anna, "a", &json!({"max_connections": 3})).await;
    carol.connected().await;
    server.stop().await;
}

#[tokio::test]
async fn with_public_addresses_only_nothing_connects_to_an_internal_one() {
    let gateway = Gateway::start().await;
    let server = &gateway.server;
    let upstream = Upstream::start().await;
    let alice = server.connect("a/alice", true).await;
    let mut endpoints = Vec::new();
    for (n, (model, host)) in [("literal", "127.0.0.1"), ("name", "localhost")]
        .into_iter()
        .enumerate()
    {
        let id = gateway.endpoint(model, upstream.address, |_| {}).await;
        let mut endpoint = get(&alice, "admin/providers").await[0]["endpoints"][n].take();
        endpoint["base_url"] = format!("http://{host}:{}/v1", upstream.address.port()).into();
        endpoint["api_key"] = "sk-own".into();
        put(&alice, &format!("admin/endpoints/{id}"), &endpoint).await;
        gateway.model(model, &[id]).await;
        endpoints.push((model, id));
    }
    let bob = gateway.user("bob", BlockSettings::default()).await;
    let anna = server.connect("service/anna", true).await;
    upstream.script(ok());
    upstream.script(ok());
    for (public_only, chatted, discovered) in [(false, 200, 200), (true, 503, 400)] {
        change(&anna, "a", &json!({ "public_only": public_only })).await;
        for &(model, id) in &endpoints {
            let case = format!("{model}, public only: {public_only}");
            let (status, answer) = text(chat(&bob, model, "")).await;
            assert_eq!(status, chatted, "{case}: {answer}");
            assert_eq!(
                upstream.take_seen().len(),
                usize::from(!public_only),
                "{case}"
            );

            let path = format!("admin/endpoints/{id}");
            let test = post(&alice, &format!("{path}/test"), &json!({})).await;
            let expected = (&json!(!public_only), &json!(public_only));
            assert_eq!(
                (&test["reachable"], &test["not_public"]),
                expected,
                "{case}"
            );
            let discover = format!("{path}/discover");
            let (status, answer) = call(&alice, Method::POST, &discover, Some("{}")).await;
            assert_eq!(status, discovered, "{case}: {answer}");
        }
    }
    gateway.stop().await;
}
