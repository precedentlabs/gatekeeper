//! Calls of the management API.

use gk_client::limits::LimitsWatch;
use http::Method;
use serde_json::{Value, json};

use super::{Client, in_time};

/// Every admin route, with ids that exist in no database.
pub const ADMIN_ROUTES: [(Method, &str); 46] = [
    (Method::GET, "users"),
    (Method::POST, "users"),
    (Method::PUT, "users/99"),
    (Method::DELETE, "users/99"),
    (Method::GET, "users/99/keys"),
    (Method::POST, "users/99/keys"),
    (Method::PUT, "users/99/keys/99"),
    (Method::DELETE, "users/99/keys/99"),
    (Method::POST, "users/99/invites"),
    (Method::GET, "users/99/tokens"),
    (Method::PUT, "users/99/tokens/99"),
    (Method::DELETE, "users/99/tokens/99"),
    (Method::POST, "users/99/tokens/99/check"),
    (Method::GET, "groups"),
    (Method::POST, "groups"),
    (Method::PUT, "groups/99"),
    (Method::DELETE, "groups/99"),
    (Method::GET, "providers"),
    (Method::POST, "providers"),
    (Method::PUT, "providers/99"),
    (Method::DELETE, "providers/99"),
    (Method::GET, "seat-invites"),
    (Method::POST, "seat-invites"),
    (Method::POST, "seat-invites/99/close"),
    (Method::POST, "endpoints"),
    (Method::PUT, "endpoints/99"),
    (Method::DELETE, "endpoints/99"),
    (Method::POST, "endpoints/99/test"),
    (Method::POST, "endpoints/99/discover"),
    (Method::GET, "assigned-providers"),
    (Method::GET, "models"),
    (Method::POST, "models"),
    (Method::PUT, "models/99"),
    (Method::DELETE, "models/99"),
    (Method::PUT, "prices"),
    (Method::GET, "policies"),
    (Method::POST, "policies"),
    (Method::PUT, "policies/0c7b7a52-5d0f-4f0e-9a51-3f1f5f3a0000"),
    (
        Method::DELETE,
        "policies/0c7b7a52-5d0f-4f0e-9a51-3f1f5f3a0000",
    ),
    (Method::GET, "usage?from=0&to=1&bucket=day"),
    (Method::GET, "audit"),
    (Method::GET, "audit.jsonl"),
    (Method::GET, "access-review"),
    (Method::GET, "access-review.csv"),
    (Method::GET, "settings"),
    (Method::PUT, "settings"),
];

/// The object with some of its fields changed.
pub fn with_fields(mut object: Value, changes: &Value) -> Value {
    for (name, value) in changes.as_object().expect("an object") {
        object[name] = value.clone();
    }
    object
}

/// A change of a user without a display name and groups.
pub fn user_change(enabled: bool, ends_at: Option<i64>) -> Value {
    json!({"display_name": "", "enabled": enabled, "ends_at": ends_at, "group_ids": []})
}

/// `ui/shared/fixtures/<name>.json`.
#[expect(clippy::disallowed_methods, reason = "a small file, in a test")]
pub fn fixture(name: &str) -> Value {
    let folder = concat!(env!("CARGO_MANIFEST_DIR"), "/../../ui/shared/fixtures");
    let json = std::fs::read(format!("{folder}/{name}.json")).expect(name);
    serde_json::from_slice(&json).expect(name)
}

/// The status and body; a body that is not JSON is a string.
pub async fn call(client: &Client, method: Method, path: &str, body: Option<&str>) -> (u16, Value) {
    let path = format!("/gatekeeper/api/{path}");
    let mut request = client
        .request(method, &path)
        .header("x-gatekeeper-csrf", "1");
    if let Some(body) = body {
        request = request
            .header("content-type", "application/json")
            .body(body.to_owned());
    }
    let response = in_time(&path, request.send()).await.expect("an answer");
    let status = response.status().as_u16();
    let body = response.bytes().await.expect("a complete body");
    let body = if body.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&body).into_owned()))
    };
    (status, body)
}

async fn ok(client: &Client, method: Method, path: &str, body: Option<&Value>) -> Value {
    let what = format!("{method} {path}");
    let body = body.map(Value::to_string);
    let (status, answer) = call(client, method, path, body.as_deref()).await;
    assert_eq!(status, 200, "{what}: {answer}");
    answer
}

pub async fn get(client: &Client, path: &str) -> Value {
    ok(client, Method::GET, path, None).await
}

/// The next monthly limits that the desktop app is told of; `null` when the tunnel is over.
pub async fn next_limits(limits: &mut LimitsWatch) -> Value {
    json!(in_time("the monthly limits", limits.next()).await)
}

pub async fn post(client: &Client, path: &str, body: &Value) -> Value {
    ok(client, Method::POST, path, Some(body)).await
}

pub async fn put(client: &Client, path: &str, body: &Value) -> Value {
    ok(client, Method::PUT, path, Some(body)).await
}

pub async fn delete(client: &Client, path: &str) {
    let (status, answer) = call(client, Method::DELETE, path, None).await;
    assert_eq!((status, &answer), (204, &Value::Null), "DELETE {path}");
}

/// The status and error code of a refused call.
pub async fn refused(client: &Client, method: Method, path: &str, body: &str) -> (u16, String) {
    let (status, answer) = call(client, method, path, Some(body)).await;
    let code = answer["error"]["code"].as_str().unwrap_or_default();
    (status, code.to_owned())
}
