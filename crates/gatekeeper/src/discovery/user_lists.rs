//! What the endpoints of a provider list for a user's own token.

use std::{sync::Arc, time::Duration};

use foldhash::HashMap;
use futures_util::{StreamExt as _, stream};
use http::StatusCode;
use serde::Serialize;

use super::{Failure, Found, PARALLEL, list, log};
use crate::{
    catalog::{AuthStyle, Credential, Endpoint, UserToken},
    error::ApiError,
    state::{AppState, Snapshot},
};

/// Someone waits for the answer.
const TIMEOUT: Duration = Duration::from_secs(5);

/// What a provider says to a token.
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Accepted,
    Refused,
    Unknown,
}

/// Asks every endpoint that would get the user's token with a request for a published model of the
/// provider, now. `NotFound` without a usable token.
pub async fn check(
    state: &Arc<AppState>,
    live: &Snapshot,
    user_id: i64,
    provider_id: i64,
) -> Result<Outcome, ApiError> {
    let token = live.tokens.get(&(user_id, provider_id));
    let token = token.ok_or(ApiError::NotFound)?;
    let models = live.catalog.models();
    // One endpoint may serve many of the models.
    let requests: HashMap<i64, _> = models
        .filter(|model| model.provider_id == provider_id)
        .flat_map(|model| &model.routes)
        .map(|route| &route.endpoint)
        .filter(|endpoint| endpoint.enabled && takes_token(endpoint))
        .map(|endpoint| (endpoint.id, fetch(state, endpoint, token)))
        .collect();
    let answers: Vec<_> = stream::iter(requests.into_values())
        .buffer_unordered(PARALLEL)
        // The names are not needed, and another endpoint may take seconds more.
        .map(|answer| answer.map(drop))
        .collect()
        .await;
    let is_refused = |answer: &Result<_, _>| matches!(answer, Err(Some(StatusCode::UNAUTHORIZED)));
    Ok(if answers.iter().any(is_refused) {
        Outcome::Refused
    } else if answers.iter().any(Result::is_ok) {
        Outcome::Accepted
    } else {
        // Also after a 403: a restricted key may be allowed to do anything but list models.
        Outcome::Unknown
    })
}

fn takes_token(endpoint: &Endpoint) -> bool {
    matches!(endpoint.credential, Credential::PerUser(style) if style != AuthStyle::None)
}

/// The models that the endpoint lists for the token, or the status with which it refused. Why there
/// is no list is logged.
///
/// The caller waits for a permit, so a client that left while waiting sends no token later. A task
/// then asks and holds the permit until the list is parsed, which goes on although nobody waits for
/// it. It is detached when the caller goes away and ends by itself, after [`TIMEOUT`] and the parse
/// at the latest.
async fn fetch(
    state: &Arc<AppState>,
    endpoint: &Arc<Endpoint>,
    token: &Arc<UserToken>,
) -> Result<Found, Option<StatusCode>> {
    // It is never closed. The time for the answer starts with the permit.
    let permit = Arc::clone(&state.user_lists_at_once).acquire_owned().await;
    let (state, endpoint) = (Arc::clone(state), Arc::clone(endpoint));
    let token = Arc::clone(token);
    let task = tokio::spawn(async move {
        let _permit = permit;
        let found = list(&state, &endpoint, Some(&token), TIMEOUT).await;
        found.map_err(|failure| {
            let status = match failure {
                Failure::Refused(status) => Some(status),
                Failure::NoAnswer(_) | Failure::NotAList => None,
            };
            log(&endpoint, Some(&token), failure);
            status
        })
    });
    // The task fails only by a panic, and then there is no list.
    task.await.unwrap_or(Err(None))
}

#[cfg(test)]
mod tests {
    use std::{net::Ipv4Addr, sync::Arc};

    use tempfile::TempDir;
    use tokio::{net::TcpListener, time::Instant};

    use super::{
        super::tests::{Log, Upstream, add},
        *,
    };
    use crate::{
        server::testing::state,
        store::{
            providers::{self, OnNewHost},
            testing::{ADMIN, add_model, add_user, require_tokens, set_token},
        },
    };

    /// A user with the token `sk-alice` for a provider whose one endpoint is at `base_url`.
    struct Asking {
        state: Arc<AppState>,
        user: i64,
        provider: i64,
        _dir: TempDir,
    }

    impl Asking {
        async fn new(base_url: &str) -> Self {
            let dir = tempfile::tempdir().expect("temp dir");
            let state = state(&dir);
            let db = &state.db;
            let gpu = add(&state, base_url, |_| {}).await;
            let endpoint = db.read(move |conn| providers::endpoint(conn, gpu)).await;
            let provider = endpoint.expect("stored").provider_id;
            add_model(db, provider, "qwen", &[gpu]).await;
            let user = add_user(db, "alice").await;
            require_tokens(db, provider, OnNewHost::Delete).await;
            let set = set_token(db, &state.cipher, ADMIN, (user, provider), "sk-alice");
            set.await.expect("the switch is on");
            state.reload().await.expect("reloads");
            Self {
                state,
                user,
                provider,
                _dir: dir,
            }
        }

        async fn check(&self) -> Outcome {
            let live = self.state.live.load_full();
            let outcome = check(&self.state, &live, self.user, self.provider).await;
            outcome.expect("a token")
        }
    }

    #[tokio::test]
    async fn a_failed_check_logs_ids_and_nothing_of_the_answer() {
        let (log, _logging) = Log::capture();
        let (upstream, base_url) = Upstream::start().await;
        let alice = Asking::new(&base_url).await;
        for (status, expected) in [(401, Outcome::Refused), (200, Outcome::Unknown)] {
            upstream.says(status, "SECRET sk-alice");
            assert_eq!(alice.check().await, expected, "{status}");
        }
        let log = log.text();
        assert_eq!(log.lines().count(), 2, "{log}");
        assert!(log.contains("endpoint=1 user_token=1 status=401"), "{log}");
        assert!(!log.contains("SECRET") && !log.contains("sk-"), "{log}");
    }

    #[tokio::test]
    async fn an_endpoint_that_is_silent_for_five_seconds_says_nothing() {
        // A line first logged on a thread that nobody captures can stay off for the others.
        let (_log, _logging) = Log::capture();
        // It takes the connection and never reads from it.
        let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await;
        let silent = silent.expect("a free port");
        let address = silent.local_addr().expect("bound");
        let alice = Asking::new(&format!("http://{address}/v1")).await;
        tokio::time::pause();
        let start = Instant::now();
        assert_eq!(alice.check().await, Outcome::Unknown);
        let took = start.elapsed();
        assert_eq!(took.as_secs(), 5, "{took:?}");
    }
}
