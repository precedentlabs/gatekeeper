//! `POST /join/preview` and `POST /join`: what a code leads to, and redeeming it for the key that
//! authenticated the connection. A join-only connection reaches no other route.

use std::{net::IpAddr, sync::Arc, time::Duration};

use axum::{
    Extension, Json, Router,
    body::Bytes,
    extract::{DefaultBodyLimit, State, rejection::BytesRejection},
    response::{IntoResponse as _, Response},
    routing::post,
};
use gk_proto::{
    invite::code_hash,
    join::{JoinReply, JoinRequest, Preview, PreviewRequest},
    login,
};
use jiff::Timestamp;
use rusqlite::Connection;
use serde::{Serialize, de::DeserializeOwned};
use tokio::time::Instant;
use tracing::Instrument as _;

use crate::{
    attempts::{Attempts, network},
    audit::{Event, Kind, REASON, Severity},
    error::ApiError,
    own_task::in_own_task,
    realm::Realm,
    router,
    ssh::JoinPeer,
    state::AppState,
    store::invites::{self, Failed, Redemption, Refused, Usable},
    tenants::{Served, Tenants},
};

const MAX_BODY: usize = 4 * 1024;

/// Per minute, with a body or a code that is not valid.
const MAX_FAILED: usize = 5;
/// Refused joins per minute with one code that works: the answers tell which usernames exist.
const MAX_REFUSED: usize = 60;

#[derive(Clone)]
struct Joining {
    tenants: Arc<Tenants>,
    /// By [`network`].
    failed: Arc<Attempts<IpAddr>>,
    /// By [`code_hash`].
    refused: Arc<Attempts<[u8; 48]>>,
}

pub fn router(tenants: Arc<Tenants>) -> Router {
    let routes = Router::new()
        .route("/join", post(join))
        .route("/join/preview", post(preview))
        .layer(DefaultBodyLimit::max(MAX_BODY));
    // Until the body is read nothing says for which realm the invite is.
    let service = Arc::clone(&tenants.service.state);
    let minute = Duration::from_mins(1);
    router::guarded(routes, service).with_state(Joining {
        tenants,
        failed: Arc::new(Attempts::new(MAX_FAILED, minute)),
        refused: Arc::new(Attempts::new(MAX_REFUSED, minute)),
    })
}

async fn preview(
    State(joining): State<Joining>,
    Extension(peer): Extension<JoinPeer>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let what = "The body must be {\"tenant\", \"code\"}.";
    let PreviewRequest { tenant, code } = joining.read(&peer, body, what)?;
    let state = Arc::clone(&joining.realm(&peer, &tenant)?.state);
    let asked = Arc::clone(&state);
    let work = async move {
        let of_read = Arc::clone(&asked);
        let found = asked
            .db
            .read(move |conn| find(conn, &of_read, Timestamp::now(), &code_hash(&code)));
        found.await?;
        Ok(Preview {
            organization: match asked.realm {
                Realm::Service => None,
                Realm::Tenant(_) => Some(asked.standing.load().name.as_ref().to_owned()),
            },
        })
    };
    joining.answer(peer, state, work).await
}

async fn join(
    State(joining): State<Joining>,
    Extension(peer): Extension<JoinPeer>,
    body: Result<Bytes, BytesRejection>,
) -> Result<Response, ApiError> {
    let what = "The body must be {\"tenant\", \"code\", \"key_name\", \"person\"}.";
    let request: JoinRequest = joining.read(&peer, body, what)?;
    let state = Arc::clone(&joining.realm(&peer, &request.tenant)?.state);
    let refused = Arc::clone(&joining.refused);
    let work = redeem(Arc::clone(&state), refused, peer.clone(), request);
    joining.answer(peer, state, work).await
}

impl Joining {
    /// The body, unless the source has failed too often. `what` says what it should be.
    fn read<T: DeserializeOwned>(
        &self,
        peer: &JoinPeer,
        body: Result<Bytes, BytesRejection>,
        what: &'static str,
    ) -> Result<T, ApiError> {
        if self.failed.is_full(&network(peer.ip), Instant::now()) {
            return Err(self.refuse(&self.tenants.service.state, peer, rate_limited()));
        }
        let body = body.map_err(|_| ApiError::TooLarge);
        // The parser's own message could quote the code.
        let request = body.and_then(|body| {
            serde_json::from_slice(&body).map_err(|_| ApiError::InvalidRequest(what))
        });
        request.inspect_err(|_| self.count_failed(peer))
    }

    fn realm(&self, peer: &JoinPeer, name: &str) -> Result<Arc<Served>, ApiError> {
        self.tenants.realm(name).ok_or_else(|| {
            let refused = Refused::invalid("unknown_tenant");
            self.refuse(&self.tenants.service.state, peer, refused)
        })
    }

    /// The answer of `work` in the realm of the invite. It runs in a task of its own: the request is
    /// dropped when its client goes away, and nevertheless a wrong code must count and a new user be
    /// in force.
    async fn answer<T: Serialize>(
        self,
        peer: JoinPeer,
        state: Arc<AppState>,
        work: impl Future<Output = Result<T, Failed>> + Send + 'static,
    ) -> Result<Response, ApiError> {
        let place = Arc::clone(&state.joins).acquire_owned().await;
        let place = place.map_err(anyhow::Error::from)?;
        let span = state.span();
        let work = async move {
            let _place = place;
            Ok(match work.await {
                Ok(answer) => Json(answer).into_response(),
                Err(Failed::Error(error)) => error.into_response(),
                Err(Failed::Refused(refused)) => {
                    self.refuse(&state, &peer, *refused).into_response()
                }
            })
        };
        in_own_task(work.instrument(span)).await
    }

    /// Audits the refusal in the log of `state` and returns the answer.
    fn refuse(&self, state: &AppState, peer: &JoinPeer, refused: Refused) -> ApiError {
        let Refused {
            reason,
            target,
            mut detail,
            error,
        } = refused;
        if matches!(error, ApiError::InvalidInvite) {
            self.count_failed(peer);
        }
        detail.insert(REASON.to_owned(), reason.into());
        state.audit.note(&Event {
            kind: Kind::InviteRefused,
            severity: Severity::Warning,
            actor: peer.into(),
            target: target.map(Into::into),
            detail,
        });
        error
    }

    fn count_failed(&self, peer: &JoinPeer) {
        // Of those that came at the same moment, some may be over the limit.
        self.failed.allow(&network(peer.ip), Instant::now());
    }
}

fn rate_limited() -> Refused {
    Refused {
        error: ApiError::JoinRateLimited,
        ..Refused::invalid("rate_limited")
    }
}

/// What the code leads to, unless nobody may be connected to the realm.
fn find(
    conn: &Connection,
    state: &AppState,
    now: Timestamp,
    hash: &[u8; 48],
) -> Result<Usable, Failed> {
    if let Some(refusal) = state.refusal(now) {
        return Err(Refused::invalid(refusal.reason()).into());
    }
    invites::find(conn, now, hash)
}

async fn redeem(
    state: Arc<AppState>,
    refused: Arc<Attempts<[u8; 48]>>,
    peer: JoinPeer,
    request: JoinRequest,
) -> Result<JoinReply, Failed> {
    let is_new = request.person.is_some();
    let joining = Arc::clone(&state);
    let joined = state.db.write(move |transaction| {
        // All of it only now: while this waited for its turn, the tenant may have changed.
        let (now, hash) = (Timestamp::now(), code_hash(&request.code));
        let usable = find(transaction, &joining, now, &hash)?;
        if refused.is_full(&hash, Instant::now()) {
            return Err(rate_limited().into());
        }
        let redemption = Redemption {
            key_name: &request.key_name,
            public_key: &peer.key,
            person: request.person.as_ref(),
            max_users: joining.standing.load().max_users,
        };
        let joined = usable.redeem(transaction, now, (&peer).into(), &redemption);
        joined.inspect_err(|_| {
            refused.allow(&hash, Instant::now());
        })
    });
    let joined = joined.await?;
    // The seat is taken and the key registered, so the client must hear of it.
    if is_new && let Err(error) = state.reload().await {
        error.log("a new user is stored but not in force");
    }
    Ok(JoinReply {
        login: login::format(&state.standing.load().slug, &joined.username),
        is_admin: joined.is_admin,
    })
}

#[cfg(test)]
mod tests {
    use axum::body::Body;
    use futures_util::FutureExt as _;
    use gk_proto::join::Person;
    use http::{Request, StatusCode};
    use http_body_util::BodyExt as _;
    use jiff::ToSpan as _;
    use tokio::{
        task::yield_now,
        time::{sleep, timeout},
    };
    use tower::ServiceExt as _;

    use super::*;
    use crate::{
        realm::Standing,
        server::testing,
        store::{
            seats::{self, NewSeats},
            testing::{ADMIN, add_user, audit, key, write},
        },
    };

    async fn invite(state: &AppState, created_at: Timestamp) -> [u8; 32] {
        let created = crate::store::testing::invite(&state.db, created_at, false).await;
        created.expect("creates").invite.code
    }

    async fn seat_code(state: &AppState) -> [u8; 32] {
        let now = Timestamp::now();
        let new = NewSeats {
            seats: 10,
            expires_at: (now + 1.hour()).as_millisecond(),
            access_ends_at: None,
            group_ids: Vec::new(),
        };
        let created = write(&state.db, move |t| seats::create(t, now, ADMIN, &new));
        created.await.expect("a new code")
    }

    /// Holds the writer of the database until the returned sender is dropped.
    fn hold_writer(state: &AppState) -> std::sync::mpsc::Sender<()> {
        let (release, held) = std::sync::mpsc::channel();
        state.db.write_detached("a test", move |_| {
            // Fails when the sender is dropped.
            let _ = held.recv();
            Ok(())
        });
        release
    }

    fn peer(last: u8) -> JoinPeer {
        JoinPeer::new(key(), [192, 0, 2, last].into())
    }

    async fn post(router: &Router, peer: &JoinPeer, body: String) -> (StatusCode, String) {
        post_to("/join", router, peer, body).await
    }

    async fn post_to(
        path: &str,
        router: &Router,
        peer: &JoinPeer,
        body: String,
    ) -> (StatusCode, String) {
        let request = Request::post(path)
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
            person: None,
        };
        serde_json::to_string(&request).expect("serialises")
    }

    fn seat_body(code: [u8; 32], username: &str, key_name: &str) -> String {
        let request = JoinRequest {
            tenant: "acme".to_owned(),
            code,
            key_name: key_name.to_owned(),
            person: Some(Person {
                first_name: "Carol".to_owned(),
                last_name: "Jones".to_owned(),
                username: username.to_owned(),
            }),
        };
        serde_json::to_string(&request).expect("serialises")
    }

    fn preview_body(tenant: &str, code: [u8; 32]) -> String {
        let tenant = tenant.to_owned();
        serde_json::to_string(&PreviewRequest { tenant, code }).expect("serialises")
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
    async fn a_join_meets_the_tenant_as_it_is_when_its_turn_comes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = testing::tenants(&dir);
        let router = router(Arc::clone(&tenants));
        let state = &tenants.get("acme").expect("a tenant").state;
        let code = seat_code(state).await;
        for (n, suspended, max_users, expected) in [
            (1, true, None, "invalid_invite"),
            (2, false, Some(0), "quota_reached"),
            (3, false, None, r#""login":"#),
        ] {
            state.standing.store(Arc::new(Standing::service()));
            let writer = hold_writer(state);
            let peer = peer(n);
            let mut joining = Box::pin(post(&router, &peer, seat_body(code, "carol", "laptop")));
            assert!(joining.as_mut().now_or_never().is_none(), "it waits");
            yield_now().await; // its task runs up to the queue of the writer
            state.standing.store(Arc::new(Standing {
                suspended,
                max_users,
                ..Standing::service()
            }));
            drop(writer);
            let answer = joining.await.1;
            assert!(answer.contains(expected), "{answer} instead of {expected}");
        }
    }

    #[tokio::test]
    async fn refused_joins_with_a_code_that_works_are_limited_whatever_the_reason() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = testing::tenants(&dir);
        let router = router(Arc::clone(&tenants));
        let state = &tenants.get("acme").expect("a tenant").state;
        add_user(&state.db, "bob").await;
        let code = seat_code(state).await;
        let peers = [peer(1), peer(2)];
        let join = async |n: usize, username, key_name| {
            post(&router, &peers[n % 2], seat_body(code, username, key_name)).await
        };
        let preview = async |code| {
            let body = preview_body("acme", code);
            post_to("/join/preview", &router, &peers[0], body).await
        };
        // The last one tells that the name is free, and takes no seat.
        let refusals = [
            ("bob", "laptop", "name_taken"),
            ("bob", "\n", "name_taken"),
            ("carol", "\n", "invalid_request"),
        ];
        for n in 1..MAX_REFUSED {
            let (username, key_name, expected) = refusals[n % refusals.len()];
            let answer = join(n, username, key_name).await.1;
            assert!(answer.contains(expected), "{n}: {answer}");
        }
        // Those that are not refused do not count.
        for (n, username) in [(3, "dave"), (4, "erin")] {
            let joined = post(&router, &peer(n), seat_body(code, username, "laptop")).await;
            assert_eq!(joined.0, StatusCode::OK, "{}", joined.1);
            let organization = (StatusCode::OK, r#"{"organization":"Acme"}"#.to_owned());
            assert_eq!(preview(code).await, organization);
        }
        let last = join(0, "bob", "laptop").await.1;
        assert!(last.contains("name_taken"), "{last}");

        let free = join(0, "carol", "laptop").await;
        assert_eq!(free.0, StatusCode::TOO_MANY_REQUESTS, "{}", free.1);
        for (n, (username, key_name, _)) in refusals.into_iter().enumerate() {
            let answer = join(n, username, key_name).await;
            assert_eq!(answer, free, "{username} {key_name:?}");
        }
        assert_eq!(preview(code).await.0, StatusCode::OK, "only looks");
        // Another code works from the same address.
        let other = seat_body(seat_code(state).await, "carol", "laptop");
        assert_eq!(post(&router, &peers[0], other).await.0, StatusCode::OK);
    }

    #[tokio::test]
    async fn a_new_user_who_is_not_in_force_has_joined_and_the_log_says_why() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = testing::tenants(&dir);
        let router = router(Arc::clone(&tenants));
        let state = &tenants.get("acme").expect("a tenant").state;
        let code = seat_code(state).await;
        let damaged = "ALTER TABLE policy RENAME TO gone";
        let damaged = write(&state.db, move |t| Ok(t.execute_batch(damaged)?)).await;
        damaged.expect("valid SQL");
        let (log, _guard) = testing::Log::capture();
        let joined = post(&router, &peer(1), seat_body(code, "carol", "laptop")).await;
        assert_eq!(joined.0, StatusCode::OK, "{}", joined.1);
        let log = log.text();
        assert!(log.contains("stored but not in force"), "{log}");
        assert!(log.contains("no such table: policy"), "{log}");
    }

    /// Hangs up on `count` requests before they are answered.
    async fn hang_up(count: usize, path: &str, router: &Router, peer: &JoinPeer, body: &str) {
        for _ in 0..count {
            let answer = post_to(path, router, peer, body.to_owned()).now_or_never();
            assert!(answer.is_none(), "{path}: it waits for the database");
            yield_now().await; // tokio stops a task that takes many places in one turn
        }
    }

    /// Waits until `peer` has failed too often. `code` works, so a look with it does not count.
    async fn failed_too_often(router: &Router, peer: &JoinPeer, code: [u8; 32]) {
        let since = Instant::now();
        let look = || post_to("/join/preview", router, peer, preview_body("acme", code));
        while look().await.0 != StatusCode::TOO_MANY_REQUESTS {
            assert!(since.elapsed().as_secs() < 10, "nothing was counted");
            sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn a_wrong_code_counts_and_holds_a_place_when_its_client_hangs_up() {
        let dir = tempfile::tempdir().expect("temp dir");
        let tenants = testing::tenants(&dir);
        let router = router(Arc::clone(&tenants));
        let state = &tenants.get("acme").expect("a tenant").state;
        let code = invite(state, Timestamp::now()).await;
        for (n, path, wrong) in [
            (1, "/join", body([0; 32])),
            (2, "/join/preview", preview_body("acme", [0; 32])),
        ] {
            let peer = peer(n);
            let held = (hold_writer(state), state.db.hold_reads());
            hang_up(MAX_FAILED, path, &router, &peer, &wrong).await;
            drop(held);
            failed_too_often(&router, &peer, code).await;
        }

        let (guessing, waiting) = (peer(3), peer(4));
        let service = &tenants.service.state;
        let of_service = preview_body("service", invite(service, Timestamp::now()).await);
        let of_tenant = preview_body("acme", code);
        let look = |body: &String| post_to("/join/preview", &router, &waiting, body.clone());
        let writer = hold_writer(state);
        hang_up(32, "/join", &router, &guessing, &body([0; 32])).await;
        let early = timeout(Duration::from_millis(200), look(&of_tenant)).await;
        assert!(early.is_err(), "every place is taken: {early:?}");
        let elsewhere = timeout(Duration::from_secs(10), look(&of_service)).await;
        let elsewhere = elsewhere.expect("another realm has places of its own");
        assert_eq!(elsewhere.0, StatusCode::OK, "{}", elsewhere.1);
        drop(writer);
        let answer = timeout(Duration::from_secs(10), look(&of_tenant)).await;
        assert_eq!(answer.expect("a free place").0, StatusCode::OK);
    }

    #[tokio::test]
    async fn the_sixth_attempt_after_five_failed_ones_in_a_minute_is_refused() {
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
