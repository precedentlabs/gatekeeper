//! `POST /join`: redeems an invite for the key that authenticated the connection. It is the only
//! route a join-only connection reaches.

use std::{net::IpAddr, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State, rejection::BytesRejection},
    response::{IntoResponse as _, Response},
    routing::post,
};
use gk_proto::{
    join::{JoinReply, JoinRequest},
    login,
};
use jiff::Timestamp;
use serde_json::Map;
use tokio::time::Instant;
use tracing::Instrument as _;

use crate::{
    attempts::{Attempts, network},
    audit::{Event, Kind, REASON, Severity},
    error::ApiError,
    router,
    ssh::JoinPeer,
    state::AppState,
    store::invites::{self, Redeemed, Redemption},
    tenants::Tenants,
};

const MAX_BODY: usize = 4 * 1024;

#[derive(Clone)]
struct Joining {
    tenants: Arc<Tenants>,
    /// By [`network`].
    attempts: Arc<Attempts<IpAddr>>,
}

pub fn router(tenants: Arc<Tenants>) -> Router {
    let routes = Router::new()
        .route("/join", post(join))
        .layer(DefaultBodyLimit::max(MAX_BODY));
    // Until the body is read nothing says for which realm the invite is.
    let service = Arc::clone(&tenants.service.state);
    router::guarded(routes, service).with_state(Joining {
        tenants,
        attempts: Arc::new(Attempts::new(5, Duration::from_mins(1))),
    })
}

async fn join(
    State(joining): State<Joining>,
    Extension(peer): Extension<JoinPeer>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let service = &joining.tenants.service.state;
    if !joining.attempts.allow(&network(peer.ip), Instant::now()) {
        refused(service, &peer, "rate_limited", None);
        return Err(ApiError::JoinRateLimited);
    }
    let body = body.map_err(|_| ApiError::TooLarge)?;
    // The parser's own message could quote the code.
    let request: JoinRequest = serde_json::from_slice(&body).map_err(|_| {
        ApiError::InvalidRequest("The body must be {\"tenant\", \"code\", \"key_name\"}.")
    })?;
    let Some(realm) = joining.tenants.realm(&request.tenant) else {
        refused(service, &peer, "unknown_tenant", None);
        return Err(ApiError::InvalidInvite);
    };
    // With the answer, which logs an internal error.
    let answer = async { redeem(&realm.state, peer, request).await.into_response() };
    Ok(answer.instrument(realm.state.span()).await)
}

async fn redeem(
    state: &AppState,
    peer: JoinPeer,
    request: JoinRequest,
) -> Result<Json<JoinReply>, ApiError> {
    if let Some(refusal) = state.refusal(Timestamp::now()) {
        refused(state, &peer, refusal.reason(), None);
        return Err(ApiError::InvalidInvite);
    }
    let redeemed = state.db.write({
        let peer = peer.clone();
        move |transaction| {
            let redemption = Redemption {
                code: &request.code,
                key_name: &request.key_name,
                public_key: &peer.key,
            };
            invites::redeem(transaction, Timestamp::now(), (&peer).into(), &redemption)
        }
    });
    match redeemed.await? {
        Redeemed::Joined { username, is_admin } => Ok(Json(JoinReply {
            login: login::format(&state.standing.load().slug, &username),
            is_admin,
        })),
        Redeemed::Refused { reason, invite } => {
            refused(state, &peer, reason, invite);
            Err(ApiError::InvalidInvite)
        }
    }
}

fn refused(
    state: &AppState,
    peer: &JoinPeer,
    reason: &'static str,
    invite: Option<(String, bool)>,
) {
    let mut detail = Map::from_iter([(REASON.to_owned(), reason.into())]);
    let target = invite.map(|(username, is_admin)| {
        detail.insert("is_admin".to_owned(), is_admin.into());
        username.into()
    });
    state.audit.note(&Event {
        kind: Kind::InviteRefused,
        severity: Severity::Warning,
        actor: peer.into(),
        target,
        detail,
    });
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use http::{Request, StatusCode};
    use http_body_util::BodyExt as _;
    use jiff::ToSpan as _;
    use tower::ServiceExt as _;

    use super::*;
    use crate::{
        realm::Standing,
        server::testing,
        store::testing::{audit, key},
    };

    async fn invite(state: &AppState, created_at: Timestamp) -> [u8; 32] {
        let created = crate::store::testing::invite(&state.db, created_at, false).await;
        created.expect("creates").invite.code
    }

    fn peer(last: u8) -> JoinPeer {
        JoinPeer::new(key(), [192, 0, 2, last].into())
    }

    async fn post(router: &Router, peer: &JoinPeer, body: String) -> (StatusCode, String) {
        let request = Request::post("/join")
            .header("host", "localhost")
            .extension(peer.clone())
            .body(Body::from(body))
            .expect("a valid request");
        let response = router.clone().oneshot(request).await.expect("infallible");
        let status = response.status();
        let body = response.into_body().collect().await.expect("a short body");
        let body = String::from_utf8(body.to_bytes().to_vec()).expect("JSON");
        (status, body)
    }

    fn body(code: [u8; 32]) -> String {
        body_for("acme", code)
    }

    fn body_for(tenant: &str, code: [u8; 32]) -> String {
        let request = JoinRequest {
            tenant: tenant.to_owned(),
            code,
            key_name: "laptop".to_owned(),
        };
        serde_json::to_string(&request).expect("serialises")
    }

    #[tokio::test]
    async fn an_invite_registers_the_key_of_the_connection_once() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = testing::tenants(&dir);
        let router = router(Arc::clone(&tenants));
        let state = &tenants.get("acme").expect("a tenant").state;
        let code = invite(state, Timestamp::now()).await;
        let (first, second) = (peer(1), peer(2));
        let answers = tokio::join!(
            post(&router, &first, body(code)),
            post(&router, &second, body(code))
        );
        let joined = r#"{"login":"acme/bob","is_admin":false}"#.to_owned();
        let (winner, refused) = match answers {
            ((StatusCode::OK, reply), refused) if reply == joined => (first, refused),
            (refused, (StatusCode::OK, reply)) if reply == joined => (second, refused),
            answers => panic!("{answers:?}"),
        };
        let unknown = post(&router, &peer(3), body([0; 32])).await;
        assert_eq!(refused, unknown, "the answers must not tell them apart");
        assert_eq!(unknown.0, StatusCode::BAD_REQUEST);
        assert!(unknown.1.contains("invalid_invite"), "{}", unknown.1);

        let code = invite(state, Timestamp::now() - 96.hours()).await;
        let expired = post(&router, &peer(4), body(code)).await;
        assert_eq!(expired, unknown, "expired");

        // The code is good, but not there. The attempt is in the log of the realm that is asked.
        let code = invite(state, Timestamp::now()).await;
        for (n, tenant) in [(5, "service"), (6, "other"), (7, "")] {
            let elsewhere = post(&router, &peer(n), body_for(tenant, code)).await;
            assert_eq!(elsewhere, unknown, "{tenant:?}");
        }
        let entries = audit(&tenants.service.state.db).await.into_iter();
        let entries: Vec<_> = entries.filter(|entry| entry.contains("refused")).collect();
        let expected = ["unknown", "unknown_tenant", "unknown_tenant"]
            .map(|reason| format!(r#"warning invite.refused - {{"reason":"{reason}"}}"#));
        assert_eq!(entries, expected);

        let owner = state
            .db
            .read(move |conn| crate::store::keys::owner(conn, &winner.key_fingerprint))
            .await
            .expect("a valid query");
        assert_eq!(owner.expect("registered").username, "bob");
    }

    #[tokio::test]
    async fn an_invite_of_a_tenant_that_refuses_logins_is_not_valid() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = testing::tenants(&dir);
        let router = router(Arc::clone(&tenants));
        let state = &tenants.get("acme").expect("a tenant").state;
        let code = invite(state, Timestamp::now()).await;
        let end = |hours: i64| Some((Timestamp::now() + hours.hours()).as_millisecond());
        for (n, suspended, ends_at, expected) in [
            (1, true, None, StatusCode::BAD_REQUEST),
            (2, false, end(-1), StatusCode::BAD_REQUEST),
            (3, false, end(1), StatusCode::OK),
        ] {
            state.standing.store(Arc::new(Standing {
                suspended,
                ends_at,
                ..Standing::service()
            }));
            let answer = post(&router, &peer(n), body(code)).await;
            assert_eq!(answer.0, expected, "{n}: {}", answer.1);
        }
        let entries = audit(&state.db).await.into_iter();
        let entries: Vec<_> = entries.filter(|entry| entry.contains("refused")).collect();
        let expected = ["tenant_suspended", "tenant_ended"]
            .map(|reason| format!(r#"warning invite.refused - {{"reason":"{reason}"}}"#));
        assert_eq!(entries, expected);
    }

    #[tokio::test]
    async fn the_sixth_attempt_in_a_minute_is_refused() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = testing::tenants(&dir);
        let router = router(Arc::clone(&tenants));
        let state = &tenants.get("acme").expect("a tenant").state;
        let code = invite(state, Timestamp::now()).await;
        let mut peer = peer(1);
        for (body, code) in [
            (String::new(), "invalid_request"),
            ("{}".to_owned(), "invalid_request"),
            (" ".repeat(MAX_BODY + 1), "request_too_large"),
            (body([0; 32]), "invalid_invite"),
            (body([1; 32]), "invalid_invite"),
            (body(code), "join_rate_limited"),
        ] {
            let answer = post(&router, &peer, body).await.1;
            assert!(answer.contains(code), "{answer} instead of {code}");
        }
        for (ip, expected) in [
            ("2001:db8::1", StatusCode::BAD_REQUEST),
            ("2001:db8::2", StatusCode::BAD_REQUEST),
            ("2001:db8::3", StatusCode::BAD_REQUEST),
            ("2001:db8::4", StatusCode::BAD_REQUEST),
            ("2001:db8::5", StatusCode::BAD_REQUEST),
            ("2001:db8::6", StatusCode::TOO_MANY_REQUESTS),
            ("2001:db8:0:1::1", StatusCode::BAD_REQUEST),
        ] {
            peer.ip = ip.parse().expect("an IP");
            let status = post(&router, &peer, body([0; 32])).await.0;
            assert_eq!(status, expected, "{ip}");
        }
        peer.ip = [192, 0, 2, 9].into();
        assert_eq!(post(&router, &peer, body(code)).await.0, StatusCode::OK);
    }
}
