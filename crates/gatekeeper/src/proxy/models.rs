//! `GET /v1/models`: what the user has a path to and [`user_lists::Shown`] shows, also outside the
//! time windows.

use std::sync::Arc;

use axum::{
    Extension, Json,
    extract::{Path, State, rejection::PathRejection},
    response::{IntoResponse as _, Response},
};
use serde::Serialize;

use super::find_model;
use crate::{
    catalog::Model, discovery::user_lists, error::ApiError, ssh::Identity, state::AppState,
};

#[derive(Serialize)]
struct List<'a> {
    object: &'static str,
    data: Vec<Listed<'a>>,
}

#[derive(Serialize)]
struct Listed<'a> {
    id: &'a str,
    object: &'static str,
    /// Not known.
    created: u32,
    owned_by: &'a str,
    display_name: &'a str,
    description: &'a str,
}

impl<'a> Listed<'a> {
    fn new(model: &'a Model) -> Self {
        Self {
            id: &model.public_name,
            object: "model",
            created: 0,
            owned_by: &model.provider,
            display_name: &model.display_name,
            description: &model.description,
        }
    }
}

pub(super) async fn list(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
) -> Response {
    let live = state.live.load_full();
    let user = identity.user_id;
    let shown = user_lists::shown(&state, &live, user).await;
    let mut data: Vec<_> = live
        .catalog
        .models()
        .filter(|model| live.policy.can_use(user, model.id) && shown.shows(model))
        .map(|model| Listed::new(model))
        .collect();
    data.sort_unstable_by_key(|model| model.id);
    Json(List {
        object: "list",
        data,
    })
    .into_response()
}

pub(super) async fn get(
    State(state): State<Arc<AppState>>,
    Extension(identity): Extension<Identity>,
    name: Result<Path<String>, PathRejection>,
) -> Result<Response, ApiError> {
    let Path(name) = name.map_err(|_| ApiError::ModelNotFound)?; // it is not UTF-8
    let live = state.live.load();
    let (model, _) = find_model(&state, &live, &identity, &name)?;
    Ok(Json(Listed::new(&model)).into_response())
}
