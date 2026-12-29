//! The embedded web UI through real tunnels: which path answers with what, and the headers that keep
//! other pages out.

use browser::{HASHED, PAGE, header, open};
use gatekeeper::audit::Kind;
use harness::{Server, detail, refusal};
use http::Method;
use serde_json::json;

#[cfg(test)]
pub mod harness;

#[cfg(test)]
pub mod browser {
    use http::Method;
    use reqwest::Response;

    use super::harness::Client;

    pub const PAGE: &str = "text/html";
    pub const HASHED: &str = "public, max-age=31536000, immutable";

    pub fn header<'a>(response: &'a Response, name: &str) -> &'a str {
        let value = response.headers().get(name);
        value.map_or("", |value| value.to_str().expect("text"))
    }

    /// Opens a path as a browser does, checks what every answer has, and returns the status, the path
    /// after redirects, the content type, `cache-control` and the body.
    pub async fn open(client: &Client, path: &str) -> (u16, String, String, String, String) {
        let response = client.request(Method::GET, path).send().await;
        let response = response.expect("an answer");
        let policy = header(&response, "content-security-policy");
        for part in [
            "default-src 'self'",
            "frame-ancestors 'none'",
            "base-uri 'none'",
        ] {
            assert!(policy.contains(part), "{path}: {policy}");
        }
        let scripts = policy.split(';').find(|part| part.contains("script-src"));
        assert_eq!(scripts, None, "{path}: scripts are under default-src");
        assert_eq!(
            header(&response, "x-content-type-options"),
            "nosniff",
            "{path}"
        );
        assert_eq!(
            header(&response, "referrer-policy"),
            "no-referrer",
            "{path}"
        );
        let content_type = header(&response, "content-type");
        let content_type = content_type
            .split(';')
            .next()
            .unwrap_or_default()
            .to_owned();
        let cache = header(&response, "cache-control").to_owned();
        let (status, end) = (response.status().as_u16(), response.url().path().to_owned());
        let body = response.text().await.expect("a complete body");
        (status, end, content_type, cache, body)
    }
}

#[tokio::test]
async fn every_path_of_the_app_answers_with_its_page_and_admin_pages_need_an_admin_key() {
    let server = Server::start().await;
    let everyday = server.connect("bob", false).await;
    let admin = server.connect("alice", true).await;
    let (.., app) = open(&everyday, "/gatekeeper/").await;
    assert!(app.contains(r#"<div id="root">"#), "{app}");

    for (path, end) in [
        ("/", "/gatekeeper/"),
        ("/gatekeeper", "/gatekeeper/"),
        ("/gatekeeper/models", "/gatekeeper/models"),
        ("/gatekeeper/no/such/page", "/gatekeeper/no/such/page"),
        ("/gatekeeper/administer", "/gatekeeper/administer"),
    ] {
        for client in [&everyday, &admin] {
            let expected = (200, end.into(), PAGE.into(), "no-store".into(), app.clone());
            assert_eq!(open(client, path).await, expected, "{path}");
        }
    }
    let paths = [
        ("/gatekeeper/admin", "needs an admin key"),
        ("/gatekeeper/admin/", "needs an admin key"),
        ("/gatekeeper/admin/policies/1?x=1", "needs an admin key"),
        ("/gatekeeper/service", "needs a service admin"),
        ("/gatekeeper/service/tenants", "needs a service admin"),
    ];
    let service = server.connect("service/anna", true).await;
    for (path, reason) in paths {
        let of_service = reason.contains("service");
        for (client, is_served) in [(&everyday, false), (&admin, !of_service), (&service, true)] {
            let (status, _, content_type, cache, body) = open(client, path).await;
            assert_eq!((&*content_type, &*cache), (PAGE, "no-store"), "{path}");
            assert_eq!(status, if is_served { 200 } else { 403 }, "{path}");
            assert_eq!(body == app, is_served, "{path}: {body}");
            assert_eq!(body.contains(reason), !is_served, "{path}: {body}");
        }
    }
    let denied = server.audited(Kind::AdminDenied, 2).await;
    for (denied, name, path) in [
        (&denied[0], "bob", "/gatekeeper/admin"),
        (&denied[1], "alice", "/gatekeeper/service"),
    ] {
        assert_eq!(denied.username.as_deref(), Some(name));
        assert_eq!(detail(denied), json!({ "method": "GET", "path": path }));
    }
    server.stop().await;
}

#[tokio::test]
async fn assets_are_kept_for_good_and_unknown_ones_are_no_page() {
    let server = Server::start().await;
    let client = server.connect("bob", false).await;
    let (.., app) = open(&client, "/gatekeeper/").await;
    let assets: Vec<&str> = app
        .split('"')
        .filter(|text| text.starts_with("/gatekeeper/assets/"))
        .collect();
    for (end, expected) in [(".js", "text/javascript"), (".css", "text/css")] {
        let asset = assets.iter().find(|asset| asset.ends_with(end));
        let asset = asset.unwrap_or_else(|| panic!("no {end} in {app}"));
        let (status, _, content_type, cache, body) = open(&client, asset).await;
        let answer = (status, &*content_type, &*cache);
        assert_eq!(answer, (200, expected, HASHED), "{asset}");
        assert!(!body.is_empty(), "{asset}");
    }
    // A page here would be run as a script, or kept as one.
    for path in ["assets/index-0.js", "assets/..%2Findex.html", "assets/%FF"] {
        let path = format!("/gatekeeper/{path}");
        let (status, _, content_type, cache, _) = open(&client, &path).await;
        let answer = (status, &*content_type, &*cache);
        assert_eq!(answer, (404, "application/json", ""), "{path}");
    }
    // The app must not hide an API route that does not exist.
    for path in [
        "/gatekeeper/api/none",
        "/gatekeeper/api/",
        "/gatekeeper/api/admin/",
        "/gatekeeper/api",
    ] {
        for method in [Method::GET, Method::POST] {
            let request = client.request(method.clone(), path);
            let request = request.header("x-gatekeeper-csrf", "1");
            let again = request.try_clone().expect("no body").send().await;
            let cache = header(&again.expect("an answer"), "cache-control").to_owned();
            assert_eq!(cache, "no-store", "{method} {path}");
            let expected = (404, "not_found".to_owned());
            assert_eq!(refusal(request).await, expected, "{method} {path}");
        }
    }
    server.stop().await;
}

#[tokio::test]
async fn the_guard_stands_in_front_of_the_app() {
    let server = Server::start().await;
    let client = server.connect("bob", false).await;
    let app = client.request(Method::GET, "/gatekeeper/").send().await;
    let app = app.expect("an answer").text().await.expect("a page");
    let asset = app
        .split('"')
        .find(|text| text.starts_with("/gatekeeper/assets/"));
    for path in ["/", "/gatekeeper/", asset.expect("an asset")] {
        for (header, value, code) in [
            ("host", "evil.example", "host_not_allowed"),
            ("origin", "http://evil.example", "origin_not_allowed"),
        ] {
            let request = client.request(Method::GET, path).header(header, value);
            let expected = (403, code.to_owned());
            assert_eq!(refusal(request).await, expected, "{path} {header}");
        }
    }
    server.stop().await;
}
