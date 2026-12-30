//! The extractors of the management API: who asks, and what a request carries in its body, query
//! string and path.

use std::future::ready;

use axum::{
    Extension,
    body::Bytes,
    extract::{
        FromRequest, FromRequestParts, NestedPath, Path, Query, Request, rejection::BytesRejection,
    },
    response::{IntoResponse, Response},
};
use http::{Method, StatusCode, request::Parts};
use serde::de::DeserializeOwned;
use serde_json::error::Category;

use super::note_denied;
use crate::{audit::Audit, error::ApiError, ssh::Identity};

/// Who asks for what.
pub(super) struct Caller {
    pub(super) identity: Identity,
    pub(super) method: Method,
    pub(super) path: String,
}

impl<S: Send + Sync> FromRequestParts<S> for Caller {
    type Rejection = Response;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Response> {
        let identity = Extension::from_request_parts(parts, state).await;
        let Extension(identity) = identity.map_err(IntoResponse::into_response)?;
        let nested = NestedPath::from_request_parts(parts, state).await;
        let nested = nested.map_err(IntoResponse::into_response)?;
        Ok(Self {
            identity,
            method: parts.method.clone(),
            // The request's own path has lost the prefix it is nested under.
            path: [nested.as_str(), parts.uri.path()].concat(),
        })
    }
}

impl Caller {
    pub(super) fn note_denied(&self, audit: &Audit) {
        note_denied(audit, &self.identity, &self.method, &self.path);
    }
}

/// A JSON body. A refusal never quotes it, because it may hold an API key or token.
pub(super) struct JsonBody<T>(pub(super) T);

impl<T: DeserializeOwned, S: Send + Sync> FromRequest<S> for JsonBody<T> {
    type Rejection = ApiError;

    async fn from_request(request: Request, state: &S) -> Result<Self, ApiError> {
        let body = Bytes::from_request(request, state).await;
        let body = body.map_err(|rejection: BytesRejection| {
            if rejection.status() == StatusCode::PAYLOAD_TOO_LARGE {
                ApiError::TooLarge
            } else {
                ApiError::InvalidRequest("The request body could not be read.")
            }
        })?;
        serde_json::from_slice(&body).map(Self).map_err(|error| {
            ApiError::InvalidRequest(match error.classify() {
                Category::Data => "A field of the request is missing or has a value of no use.",
                Category::Io | Category::Syntax | Category::Eof => {
                    "The request body is not valid JSON."
                }
            })
        })
    }
}

pub(super) struct QueryString<T>(pub(super) T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for QueryString<T> {
    type Rejection = ApiError;

    fn from_request_parts(
        parts: &mut Parts,
        _state: &S,
    ) -> impl Future<Output = Result<Self, ApiError>> + Send {
        let query = Query::try_from_uri(&parts.uri);
        ready(query.map(|Query(query)| Self(query)).map_err(|_| {
            ApiError::InvalidRequest("A query parameter is missing or has a value of no use.")
        }))
    }
}

/// The ids in a path. A path with something else in their place names nothing.
pub(super) struct Ids<T>(pub(super) T);

impl<T: DeserializeOwned + Send, S: Send + Sync> FromRequestParts<S> for Ids<T> {
    type Rejection = ApiError;

    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, ApiError> {
        let path = Path::from_request_parts(parts, state).await;
        path.map(|Path(ids)| Self(ids))
            .map_err(|_| ApiError::NotFound)
    }
}
