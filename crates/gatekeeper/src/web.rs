//! The web UI, embedded from `ui/web/dist`.

use std::sync::Arc;

use axum::{
    Extension, Router,
    extract::State,
    response::{Html, IntoResponse, Redirect, Response},
    routing::get,
};
use http::{
    HeaderName, HeaderValue, Method, StatusCode, Uri,
    header::{
        CACHE_CONTROL, CONTENT_SECURITY_POLICY, CONTENT_TYPE, REFERRER_POLICY,
        X_CONTENT_TYPE_OPTIONS,
    },
};
use rust_embed::{Embed, EmbeddedFile};
use tower_http::set_header::SetResponseHeaderLayer;

use crate::{api, error::ApiError, realm::Realm, ssh::Identity, state::AppState};

/// Everything comes from here, and no other page may frame it or be its base or form target.
/// Inline `<style>` elements are allowed because Radix (scroll lock of dialogs, menus, lists) and
/// Sonner (the notices) insert some; inline style attributes are not.
const CONTENT_POLICY: &str = "default-src 'self'; style-src-elem 'self' 'unsafe-inline'; \
    img-src 'self' data:; base-uri 'none'; form-action 'none'; frame-ancestors 'none'";

const ADMIN_KEY_REQUIRED: &str = concat!(
    include_str!("web/refusal_head.html"),
    include_str!("web/admin_key_required.html")
);
const SERVICE_ADMIN_REQUIRED: &str = concat!(
    include_str!("web/refusal_head.html"),
    include_str!("web/service_admin_required.html")
);

#[derive(Embed)]
#[folder = "../../ui/web/dist"]
struct Dist;

pub fn routes() -> Router<Arc<AppState>> {
    let home = || get(async || Redirect::temporary("/gatekeeper/"));
    let routes = Router::new()
        .route("/", home())
        // The pages expect their address to start with `/gatekeeper/`.
        .route("/gatekeeper", home())
        .route("/gatekeeper/", get(page))
        .route("/gatekeeper/{*path}", get(page))
        .route("/gatekeeper/assets/{*path}", get(asset))
        // `/gatekeeper/{*path}` also takes API paths that do not exist, whatever the method.
        .method_not_allowed_fallback(async || ([(CACHE_CONTROL, "no-store")], ApiError::NotFound));
    [
        (CONTENT_SECURITY_POLICY, CONTENT_POLICY),
        (REFERRER_POLICY, "no-referrer"),
        (X_CONTENT_TYPE_OPTIONS, "nosniff"),
    ]
    .into_iter()
    .fold(routes, |routes, (name, value)| {
        routes.layer(header(name, value))
    })
}

fn header(name: HeaderName, value: &'static str) -> SetResponseHeaderLayer<HeaderValue> {
    SetResponseHeaderLayer::overriding(name, HeaderValue::from_static(value))
}

/// The one page of the app, which reads the path itself.
async fn page(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    method: Method,
    uri: Uri,
) -> Response {
    // Refusing the page explains, it does not protect: the page is the same for everyone and holds no
    // data. What protects the data is the check in `api.rs`.
    let refuse = |page| {
        api::note_denied(&state.audit, &identity, &method, uri.path());
        (StatusCode::FORBIDDEN, Html(page)).into_response()
    };
    let mut response = match uri.path().split('/').nth(2) {
        Some("admin") if !identity.is_admin_key => refuse(ADMIN_KEY_REQUIRED),
        Some("service") if state.realm != Realm::Service => refuse(SERVICE_ADMIN_REQUIRED),
        // The API has no such route.
        Some("api") => ApiError::NotFound.into_response(),
        _ => embedded("index.html"),
    };
    // It names the assets of this version, and the refusal depends on the key.
    let no_store = HeaderValue::from_static("no-store");
    response.headers_mut().insert(CACHE_CONTROL, no_store);
    response
}

async fn asset(uri: Uri) -> Response {
    embedded(uri.path().trim_start_matches("/gatekeeper/"))
}

fn embedded(path: &str) -> Response {
    let Some(EmbeddedFile { data, metadata }) = Dist::get(path) else {
        return ApiError::NotFound.into_response();
    };
    // The name of an asset has a hash of its content.
    let cache = "public, max-age=31536000, immutable";
    let headers = [(CONTENT_TYPE, metadata.mimetype()), (CACHE_CONTROL, cache)];
    (headers, data).into_response()
}
