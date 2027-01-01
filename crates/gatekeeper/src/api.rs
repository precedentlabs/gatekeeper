//! The management API under `/gatekeeper/api`; `ui/shared/src/api.ts` with its golden fixtures is
//! the wire contract.
//!
//! Every audited change goes through [`Commit`]. Every body, query string and path is read by an
//! extractor of [`extract`], so that what these refuse has the shape of all other errors.

mod access_review;
mod assigned;
mod audit;
mod commit;
mod csv;
mod extract;
mod groups;
mod limits;
mod me;
mod models;
mod policies;
mod prices;
mod providers;
mod seats;
mod service;
mod settings;
mod tokens;
mod usage;
mod users;

use std::sync::Arc;

use axum::{
    BoxError, Router,
    body::Body,
    extract::{Request, State},
    middleware::{self, Next},
    response::{IntoResponse, Response},
    routing::any,
};
use bytes::Bytes;
use foldhash::HashMap;
use futures_util::stream;
use http::{
    HeaderValue, Method,
    header::{CACHE_CONTROL, CONTENT_DISPOSITION, CONTENT_TYPE, X_CONTENT_TYPE_OPTIONS},
};
use serde_json::Map;
use tokio::task::yield_now;
use tower_http::set_header::SetResponseHeaderLayer;

use self::{
    commit::{Commit, Cut, Own, Right},
    extract::{Caller, Ids, JsonBody, QueryString},
};
use crate::{
    audit::{Audit, Event, Kind, Severity},
    catalog::{self, Catalog},
    discovery::user_lists,
    error::ApiError,
    realm::Realm,
    ssh::Identity,
    state::{AppState, Snapshot},
};

/// A tenant has its admin routes under `/admin`, the service its own under `/service`.
pub fn routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    let routes = match state.realm {
        Realm::Service => Router::new()
            .nest("/gatekeeper/api", me::account_routes())
            .nest("/gatekeeper/api/service", service::routes()),
        Realm::Tenant(_) => Router::new()
            .nest("/gatekeeper/api", me::routes())
            .nest("/gatekeeper/api/admin", admin_routes(state))
            .nest("/gatekeeper/api/service", service::refused_routes()),
    };
    routes
        .layer(SetResponseHeaderLayer::overriding(
            X_CONTENT_TYPE_OPTIONS,
            HeaderValue::from_static("nosniff"),
        ))
        // Who has access and from where is not for the browser's disk.
        .layer(SetResponseHeaderLayer::overriding(
            CACHE_CONTROL,
            HeaderValue::from_static("no-store"),
        ))
}

/// Each of them needs an admin key.
fn admin_routes(state: &Arc<AppState>) -> Router<Arc<AppState>> {
    Router::new()
        .merge(access_review::routes())
        .merge(assigned::routes())
        .merge(audit::routes())
        .merge(groups::routes())
        .merge(models::routes())
        .merge(policies::routes())
        .merge(prices::routes())
        .merge(providers::routes())
        .merge(seats::routes())
        .merge(settings::routes())
        .merge(tokens::routes())
        .merge(usage::routes())
        .merge(users::routes())
        // So that the check also covers paths that do not exist, except `/admin/` itself. A fallback
        // would lose them to the web UI, which answers every path below `/gatekeeper/`.
        .route("/{*path}", any(async || ApiError::NotFound))
        .layer(middleware::from_fn_with_state(
            Arc::clone(state),
            require_admin_key,
        ))
}

async fn require_admin_key(
    State(state): State<Arc<AppState>>,
    caller: Caller,
    request: Request,
    next: Next,
) -> Response {
    if caller.identity.is_admin_key {
        return next.run(request).await;
    }
    caller.note_denied(&state.audit);
    ApiError::AdminKeyRequired.into_response()
}

/// Records that a key asked for something that only an admin or service admin may.
pub(crate) fn note_denied(audit: &Audit, identity: &Identity, method: &Method, path: &str) {
    audit.note(&Event {
        kind: Kind::AdminDenied,
        severity: Severity::Warning,
        actor: identity.into(),
        target: None,
        detail: Map::from_iter([
            ("method".to_owned(), method.as_str().into()),
            ("path".to_owned(), path.into()),
        ]),
    });
}

/// An answer that a browser saves as a file.
fn attachment(content_type: &'static str, disposition: &str, body: impl IntoResponse) -> Response {
    let headers = [
        (CONTENT_TYPE, content_type),
        (CONTENT_DISPOSITION, disposition),
    ];
    (headers, body).into_response()
}

/// The bytes of [`pieces`] that are sent together. Each time costs a write, a flush of the
/// compression and a packet of the tunnel.
const PIECE: usize = 16 << 10;

/// A response body whose `parts` are worked out as the client reads, letting other tasks run after
/// each. They are sent once they come to [`PIECE`] bytes.
pub(crate) fn pieces<E: Into<BoxError> + Send + 'static>(
    parts: impl Iterator<Item = Result<Bytes, E>> + Send + 'static,
) -> Body {
    Body::from_stream(stream::unfold(parts.fuse(), async |mut parts| {
        let mut piece = Vec::new();
        while piece.len() < PIECE
            && let Some(part) = parts.next()
        {
            match part {
                Ok(part) => piece.extend_from_slice(&part),
                Err(error) => return Some((Err(error), parts)),
            }
            yield_now().await;
        }
        (!piece.is_empty()).then(|| (Ok(Bytes::from(piece)), parts))
    }))
}

/// A JSON answer written out with [`pieces`].
fn json_pieces(
    parts: impl Iterator<Item = Result<Bytes, serde_json::Error>> + Send + 'static,
) -> Response {
    ([(CONTENT_TYPE, "application/json")], pieces(parts)).into_response()
}

/// The models that the user has a path to and is shown, in ascending id order.
pub(crate) async fn shown_models(
    state: &Arc<AppState>,
    live: &Snapshot,
    user: i64,
) -> Vec<Arc<catalog::Model>> {
    // It may take seconds, so it comes before the look at the clock and the counters.
    let shown = user_lists::shown(state, live, user).await;
    let published = by_id(&live.catalog);
    let models = live.policy.models(user).filter_map(|id| {
        let model = published.get(&id)?;
        shown.shows(model).then(|| Arc::clone(model))
    });
    models.collect()
}

/// The published models by their id.
fn by_id(catalog: &Catalog) -> HashMap<i64, Arc<catalog::Model>> {
    let models = catalog.models();
    models.map(|m| (m.id, Arc::clone(m))).collect()
}

#[cfg(test)]
mod tests {
    use futures_util::{FutureExt as _, StreamExt as _};
    use gk_policy::{Engine, Limit, PolicySet, Target};
    use tower::ServiceExt as _;

    use super::{commit::tests::identity, *};
    use crate::{
        catalog as cat,
        server::testing::state,
        store::{
            groups::{self, NewGroup},
            testing,
        },
    };

    /// How often other tasks could run while `body` was written out, and the sizes of its pieces.
    fn read(body: Body) -> (usize, Vec<usize>) {
        let mut body = body.into_data_stream();
        let (mut breaks, mut sizes) = (0, Vec::new());
        loop {
            match body.next().now_or_never() {
                None => breaks += 1,
                Some(Some(piece)) => sizes.push(piece.expect("ok").len()),
                Some(None) => return (breaks, sizes),
            }
        }
    }

    /// Puts `models` models into force, each with a path for `user` through each of 200 groups.
    fn grant(state: &AppState, user: i64, models: i64) {
        let mut targets = vec![Target::Provider { provider_id: 1 }];
        targets.extend((1..=200).map(|group_id| Target::Group { group_id }));
        let links: Vec<_> = (1..=200).map(|i| (i, 0)).collect();
        let mut pol = testing::policy("many", &targets, &links);
        pol.blocks[0].settings.all_models = true;
        for (g, b) in (1_u32..).zip(&mut pol.blocks[1..]) {
            b.settings.rpm = Some(Limit::Max(g.try_into().expect("above 0")));
        }
        let set = PolicySet {
            policies: vec![pol],
            group_members: (1..=200).map(|g| (g, vec![user])).collect(),
            published: (1..=models).map(|m| (m, 1)).collect(),
        };
        let catalog = (1..=models)
            .map(|id| {
                let mut m = cat::testing::model(Arc::from([]));
                (m.id, m.public_name) = (id, format!("m-{id:03}").into());
                m
            })
            .collect();
        state.live.store(Arc::new(Snapshot {
            policy: Engine::compile(&set),
            catalog,
            tokens: HashMap::default(),
            warn_percent: 80,
            block_names: HashMap::default(),
            mirrored: Vec::new(),
        }));
    }

    async fn get(state: &Arc<AppState>, user: i64, uri: &str) -> Body {
        let app = routes(state).merge(crate::skill::routes());
        let app = app.with_state(Arc::clone(state));
        let req = Request::get(uri).header("host", "127.0.0.1:8080");
        let req = req.extension(identity(user, 1)).body(Body::empty());
        let res = app.oneshot(req.expect("req")).await.expect("res");
        assert_eq!(res.status(), 200, "{uri}");
        res.into_body()
    }

    #[tokio::test]
    async fn listings_let_others_run_after_each_part_and_hold_little_and_no_place() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let user = testing::add_user(&state.db, "alice").await;
        grant(&state, user, 200);
        // (address, models or paths)
        for (uri, parts) in [
            ("/gatekeeper/api/me/models", 200),
            ("/gatekeeper/api/admin/access-review", 40_000),
            ("/gatekeeper/api/admin/access-review.csv", 40_000),
            ("/gatekeeper/skill.md", 200),
        ] {
            let body = get(&state, user, uri).await;
            assert_eq!(state.reports.available_permits(), 4, "{uri}");
            let (breaks, mut sizes) = read(body);
            assert!(breaks >= parts, "{uri}: {breaks} breaks for {parts} parts");
            let (total, largest) = (sizes.iter().sum::<usize>(), sizes.iter().max());
            assert!(
                largest.is_some_and(|max| max * 20 < total),
                "{uri}: {sizes:?}"
            );
            sizes.pop();
            assert!(sizes.iter().all(|&len| len >= PIECE), "{uri}: {sizes:?}");
        }
    }

    /// Each row repeats all groups of its user, so rows that are made together would take the
    /// square of them.
    #[tokio::test]
    async fn the_csv_of_a_user_in_many_groups_is_written_row_by_row() {
        let dir = tempfile::tempdir().expect("temp dir");
        let state = state(&dir);
        let user = testing::add_user(&state.db, "alice").await;
        for name in ["laptop", "phone", "desk"] {
            let key = (testing::key(), false);
            let added = testing::add_key(&state.db, user, name, key).await;
            added.expect("a new key");
        }
        let groups = (1..=200).map(|n| NewGroup {
            name: format!("{n:060}"),
            user_ids: vec![user],
        });
        let groups: Vec<_> = groups.collect();
        let added = testing::write(&state.db, move |t| {
            let mut groups = groups.iter();
            groups.try_for_each(|g| groups::create(t, testing::NOW, testing::ADMIN, g).map(drop))
        });
        added.await.expect("new groups");
        grant(&state, user, 1);
        let body = get(&state, user, "/gatekeeper/api/admin/access-review.csv").await;
        let (breaks, sizes) = read(body);
        assert!(breaks >= 203, "{breaks} breaks for 3 keys and 200 paths");
        let row = 200 * 62 + 1000;
        assert!(sizes.iter().all(|&len| len < PIECE + row), "{sizes:?}");
        assert!(sizes.iter().sum::<usize>() > 203 * 200 * 62, "{sizes:?}");
    }
}
