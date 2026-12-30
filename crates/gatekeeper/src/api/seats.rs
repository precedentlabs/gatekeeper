//! `/admin/seat-invites`.

use std::sync::Arc;

use axum::{
    Json, Router,
    extract::State,
    routing::{get, post},
};
use gk_proto::invite::{Invite, InviteFor};
use rusqlite::Transaction;

use super::{Commit, Ids, JsonBody, users::InviteCreated};
use crate::{
    audit::Actor,
    error::ApiError,
    state::AppState,
    store::seats::{self, NewSeats, SeatInvite},
};

pub(super) fn routes() -> Router<Arc<AppState>> {
    Router::new()
        .route("/seat-invites", get(list).post(create))
        .route("/seat-invites/{id}/close", post(close))
}

async fn list(State(state): State<Arc<AppState>>) -> Result<Json<Vec<SeatInvite>>, ApiError> {
    Ok(Json(state.db.read(seats::list).await?))
}

async fn create(
    commit: Commit,
    JsonBody(new): JsonBody<NewSeats>,
) -> Result<Json<InviteCreated>, ApiError> {
    let state = Arc::clone(&commit.state);
    let created = commit.run(move |t, now, actor| {
        let code = seats::create(t, now, actor, &new)?;
        let address = state.shared.public_address.load();
        let invite = Invite {
            host: address.host.clone(),
            port: address.port,
            fingerprint: state.shared.host_fingerprint,
            tenant: state.standing.load().slug.as_ref().to_owned(),
            code,
            kind: InviteFor::Seat,
        };
        Ok(InviteCreated {
            invite: invite.encode(),
            expires_at: new.expires_at,
        })
    });
    created.await.map(Json)
}

async fn close(commit: Commit, Ids(id): Ids<i64>) -> Result<Json<SeatInvite>, ApiError> {
    let write = move |t: &Transaction<'_>, now, actor: Actor<'_>| {
        seats::close(t, now, actor, id).map(|()| id)
    };
    commit.save(write, seats::get).await
}
