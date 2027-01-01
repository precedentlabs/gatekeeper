//! The one HTTP error type and its two shapes: `OpenAI` and Anthropic.

use std::time::Duration;

use axum::{
    Json,
    response::{IntoResponse, Response},
};
use gk_policy::{Denial, GraphError, MonthlyKind};
use http::{HeaderMap, StatusCode, header::RETRY_AFTER};
use serde::Serialize;
use uuid::Uuid;

const MODEL_NOT_FOUND: &str = "The model does not exist or you do not have access to it.";

/// Stands for the text of a global model's upstream.
pub const UPSTREAM_FAILED: &str = "The provider of this model could not serve the request.";

/// Everything `GateKeeper` itself answers with instead of a result. The text is what the caller sees.
#[derive(Debug, thiserror::Error)]
pub enum ApiError {
    #[error("This host name is not allowed.")]
    HostNotAllowed,
    #[error("Requests from this origin are not allowed.")]
    OriginNotAllowed,
    #[error("The header x-gatekeeper-csrf: 1 is missing.")]
    CsrfRequired,
    #[error("{MODEL_NOT_FOUND}")]
    ModelNotFound,
    #[error("{}", denial_message(.0))]
    Denied(Denial),
    #[error(
        "The provider {provider} needs your own token. Set it on the Models page of GateKeeper."
    )]
    UserTokenRequired { provider: Box<str> },
    #[error("This model does not support this API.")]
    UnsupportedApi,
    #[error("This endpoint is not supported.")]
    UnsupportedEndpoint,
    #[error("WebSocket connections are not supported. Use HTTP.")]
    WebSocketRefused,
    #[error("No server for this model is available right now.")]
    NoEndpoint,
    #[error("All servers for this model are busy.")]
    EndpointBusy,
    /// An error of a global model's upstream, whose text could name the service's account.
    #[error("{UPSTREAM_FAILED}")]
    Upstream {
        status: StatusCode,
        /// The upstream's, if it has one. Usage records do not have it.
        code: Option<Box<str>>,
        /// Those of the upstream that the client gets.
        headers: Box<HeaderMap>,
    },
    #[error("{0}")]
    InvalidRequest(&'static str),
    #[error("The request body is too large.")]
    TooLarge,
    #[error("The server is busy. Try again in a moment.")]
    ServerBusy,
    #[error("Too much data was sent in a short time. Try again later.")]
    TooMuchSent { retry_in: Duration },
    #[error("The parameter {0} is not supported.")]
    UnsupportedParameter(&'static str),
    #[error("The previous response was not found.")]
    PreviousResponseNotFound,
    #[error("The invite is not valid.")]
    InvalidInvite,
    #[error("Too many attempts to join. Try again in a minute.")]
    JoinRateLimited,
    #[error("Too many changes. Try again in a minute.")]
    TooManyChanges,
    #[error("This needs an admin key.")]
    AdminKeyRequired,
    #[error("Not found.")]
    NotFound,
    #[error("This name is already taken.")]
    NameTaken,
    #[error("Invalid policy: {0}.")]
    InvalidPolicy(GraphError),
    #[error("The policy was changed by someone else.")]
    PolicyChanged,
    #[error("An enabled user without an end date must keep an admin key.")]
    LastAdminKey,
    #[error("This needs a service admin.")]
    ServiceAdminRequired,
    /// Names the quota: `users` or `own providers`.
    #[error("The organization's quota of {0} is reached.")]
    QuotaReached(&'static str),
    #[error("Suspend the organization before you delete it.")]
    TenantActive,
    #[error("The last organization that works cannot be deleted.")]
    LastTenant,
    #[error("The folder for the new organization already holds data. Check the server log.")]
    TenantFolderInUse,
    #[error("A global model can be published only with all four prices.")]
    PricesMissing,
    #[error("Only ssh-mldsa87-p384 keys are supported.")]
    UnsupportedKeyType,
    #[error("The prices of model {model_id} are not valid.")]
    InvalidPrice { model_id: i64 },
    /// The source is logged, never shown.
    #[error("Internal error.")]
    Internal(#[source] anyhow::Error),
}

impl From<anyhow::Error> for ApiError {
    fn from(error: anyhow::Error) -> Self {
        Self::Internal(error)
    }
}

impl From<rusqlite::Error> for ApiError {
    fn from(error: rusqlite::Error) -> Self {
        Self::Internal(error.into())
    }
}

fn denial_message(denial: &Denial) -> String {
    match denial {
        Denial::NoAccess => MODEL_NOT_FOUND.to_owned(),
        Denial::OutsideWindow { opens: Some(opens) } => format!(
            "This model is closed at this time. It opens at {}.",
            opens.strftime("%Y-%m-%d %H:%M (%Q)")
        ),
        Denial::OutsideWindow { opens: None } => "This model is closed at this time.".to_owned(),
        Denial::Concurrency => "Too many requests for this model are running.".to_owned(),
        Denial::Monthly {
            kind,
            resets,
            by_assignment,
        } => {
            let whose = if *by_assignment {
                "Your organization's"
            } else {
                "The"
            };
            let what = match kind {
                MonthlyKind::Budget => "budget",
                MonthlyKind::TokensIn => "limit of input tokens",
                MonthlyKind::TokensOut => "limit of output tokens",
            };
            let day = resets.strftime("%-d %B %Y");
            format!("{whose} monthly {what} is used up. It starts again on {day}.")
        }
        Denial::Rate { .. } => "Too many requests for this model in the last minute.".to_owned(),
    }
}

/// The shape of an error body.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dialect {
    OpenAi,
    Anthropic,
}

impl Dialect {
    /// The shape that clients of this path understand.
    pub fn of_path(path: &str) -> Self {
        if path.starts_with("/v1/messages") {
            Self::Anthropic
        } else {
            Self::OpenAi
        }
    }
}

#[derive(Serialize)]
struct OpenAiBody<'a> {
    error: OpenAiError<'a>,
}

#[derive(Serialize)]
struct OpenAiError<'a> {
    message: &'a str,
    r#type: &'static str,
    param: (), // always null
    code: &'a str,
    // What the management UI highlights.
    #[serde(skip_serializing_if = "Option::is_none")]
    block_id: Option<Uuid>,
    #[serde(skip_serializing_if = "Option::is_none")]
    model_id: Option<i64>,
}

#[derive(Serialize)]
struct AnthropicBody<'a> {
    r#type: &'static str,
    error: AnthropicError<'a>,
}

#[derive(Serialize)]
struct AnthropicError<'a> {
    r#type: &'static str,
    message: &'a str,
}

impl ApiError {
    /// The HTTP status and the `code` clients and usage records see.
    pub const fn status_and_code(&self) -> (StatusCode, &'static str) {
        match self {
            Self::HostNotAllowed => (StatusCode::FORBIDDEN, "host_not_allowed"),
            Self::OriginNotAllowed => (StatusCode::FORBIDDEN, "origin_not_allowed"),
            Self::CsrfRequired => (StatusCode::FORBIDDEN, "csrf_header_required"),
            Self::ModelNotFound | Self::Denied(Denial::NoAccess) => {
                (StatusCode::NOT_FOUND, "model_not_found")
            }
            Self::Denied(Denial::OutsideWindow { .. }) => {
                (StatusCode::FORBIDDEN, "outside_time_window")
            }
            Self::Denied(Denial::Concurrency) => {
                (StatusCode::TOO_MANY_REQUESTS, "concurrency_limit_exceeded")
            }
            Self::Denied(Denial::Monthly { .. }) => {
                (StatusCode::FORBIDDEN, "monthly_limit_reached")
            }
            Self::Denied(Denial::Rate { .. }) => {
                (StatusCode::TOO_MANY_REQUESTS, "rate_limit_exceeded")
            }
            Self::UserTokenRequired { .. } => (StatusCode::FORBIDDEN, "user_token_required"),
            Self::UnsupportedApi => (StatusCode::BAD_REQUEST, "unsupported_api"),
            Self::UnsupportedEndpoint => (StatusCode::NOT_FOUND, "unsupported_endpoint"),
            Self::WebSocketRefused => (StatusCode::UPGRADE_REQUIRED, "unsupported_endpoint"),
            Self::NoEndpoint => (StatusCode::SERVICE_UNAVAILABLE, "no_endpoint_available"),
            Self::EndpointBusy => (StatusCode::TOO_MANY_REQUESTS, "endpoint_busy"),
            Self::Upstream { status, .. } => (*status, "upstream_error"),
            Self::InvalidRequest(_) => (StatusCode::BAD_REQUEST, "invalid_request"),
            Self::TooLarge => (StatusCode::PAYLOAD_TOO_LARGE, "request_too_large"),
            Self::ServerBusy => (StatusCode::SERVICE_UNAVAILABLE, "server_busy"),
            Self::TooMuchSent { .. } => (StatusCode::TOO_MANY_REQUESTS, "rate_limit_exceeded"),
            Self::UnsupportedParameter(_) => (StatusCode::BAD_REQUEST, "unsupported_parameter"),
            Self::PreviousResponseNotFound => {
                (StatusCode::BAD_REQUEST, "previous_response_not_found")
            }
            Self::InvalidInvite => (StatusCode::BAD_REQUEST, "invalid_invite"),
            Self::JoinRateLimited => (StatusCode::TOO_MANY_REQUESTS, "join_rate_limited"),
            Self::TooManyChanges => (StatusCode::TOO_MANY_REQUESTS, "too_many_changes"),
            Self::AdminKeyRequired => (StatusCode::FORBIDDEN, "admin_key_required"),
            Self::NotFound => (StatusCode::NOT_FOUND, "not_found"),
            Self::NameTaken => (StatusCode::CONFLICT, "name_taken"),
            Self::InvalidPolicy(_) => (StatusCode::BAD_REQUEST, "invalid_policy"),
            Self::PolicyChanged => (StatusCode::CONFLICT, "policy_changed"),
            Self::LastAdminKey => (StatusCode::CONFLICT, "last_admin_key"),
            Self::ServiceAdminRequired => (StatusCode::FORBIDDEN, "service_admin_required"),
            Self::QuotaReached(_) => (StatusCode::CONFLICT, "quota_reached"),
            Self::TenantActive => (StatusCode::CONFLICT, "tenant_active"),
            Self::LastTenant => (StatusCode::CONFLICT, "last_tenant"),
            Self::TenantFolderInUse => (StatusCode::CONFLICT, "tenant_folder_in_use"),
            Self::PricesMissing => (StatusCode::CONFLICT, "prices_missing"),
            Self::UnsupportedKeyType => (StatusCode::BAD_REQUEST, "unsupported_key_type"),
            Self::InvalidPrice { .. } => (StatusCode::BAD_REQUEST, "invalid_price"),
            Self::Internal(_) => (StatusCode::INTERNAL_SERVER_ERROR, "internal_error"),
        }
    }

    /// Seconds after which the same request may succeed.
    fn retry_after(&self) -> Option<u64> {
        match self {
            Self::Denied(Denial::Rate { retry_in }) | Self::TooMuchSent { retry_in } => {
                Some(whole_seconds(*retry_in))
            }
            Self::Denied(Denial::Concurrency) => Some(gk_policy::CONCURRENCY_RETRY.as_secs()),
            Self::NoEndpoint => Some(10),
            Self::EndpointBusy | Self::ServerBusy => Some(5),
            Self::JoinRateLimited | Self::TooManyChanges => Some(60),
            _ => None,
        }
    }

    /// Logs an internal error with its source. [`Self::render`] does it; this is for a task whose
    /// request may be gone, and with it the answer.
    pub fn log(&self, what: &'static str) {
        if let Self::Internal(error) = self {
            tracing::error!(error = format!("{error:#}"), "{what}");
        }
    }

    pub fn render(&self, dialect: Dialect) -> Response {
        self.log("internal error");
        let (status, code) = self.status_and_code();
        let message = &self.to_string();
        let mut response = match dialect {
            Dialect::OpenAi => {
                let (block_id, model_id) = match *self {
                    Self::InvalidPolicy(GraphError { block, .. }) => (block, None),
                    Self::InvalidPrice { model_id } => (None, Some(model_id)),
                    _ => (None, None),
                };
                let code = match self {
                    Self::Upstream {
                        code: Some(code), ..
                    } => code,
                    _ => code,
                };
                let error = OpenAiError {
                    message,
                    r#type: openai_type(status),
                    param: (),
                    code,
                    block_id,
                    model_id,
                };
                (status, Json(OpenAiBody { error })).into_response()
            }
            Dialect::Anthropic => {
                let error = AnthropicError {
                    r#type: anthropic_type(status),
                    message,
                };
                let body = AnthropicBody {
                    r#type: "error",
                    error,
                };
                (status, Json(body)).into_response()
            }
        };
        if let Self::Upstream { headers, .. } = self {
            response.headers_mut().extend((**headers).clone());
        }
        if let Some(seconds) = self.retry_after() {
            response.headers_mut().insert(RETRY_AFTER, seconds.into());
        }
        response
    }
}

impl IntoResponse for ApiError {
    fn into_response(self) -> Response {
        self.render(Dialect::OpenAi)
    }
}

const fn openai_type(status: StatusCode) -> &'static str {
    match status.as_u16() {
        429 => "rate_limit_error",
        500.. => "server_error",
        _ => "invalid_request_error",
    }
}

const fn anthropic_type(status: StatusCode) -> &'static str {
    match status.as_u16() {
        401 => "authentication_error",
        402 => "billing_error",
        403 => "permission_error",
        404 => "not_found_error",
        413 => "request_too_large",
        429 => "rate_limit_error",
        529 => "overloaded_error",
        500.. => "api_error",
        _ => "invalid_request_error",
    }
}

/// Rounded up and never 0, so that a client that waits this long is not refused again.
fn whole_seconds(wait: Duration) -> u64 {
    (wait.as_secs() + u64::from(wait.subsec_nanos() > 0)).max(1)
}

#[cfg(test)]
mod tests {
    use axum::body::Bytes;
    use gk_policy::GraphRule;
    use http::HeaderValue;
    use http_body_util::BodyExt as _;

    use super::*;

    const HOUR: Duration = Duration::from_secs(3600);

    async fn answer(error: &ApiError, dialect: Dialect) -> (StatusCode, HeaderMap, Bytes) {
        let (head, body) = error.render(dialect).into_parts();
        let body = body.collect().await.expect("an in-memory body").to_bytes();
        (head.status, head.headers, body)
    }

    /// `<status> <code> <OpenAI type> <Anthropic type> <retry-after>` of the rendered answers.
    async fn summary(error: &ApiError) -> String {
        let (status, headers, openai) = answer(error, Dialect::OpenAi).await;
        let (same_status, same_headers, anthropic) = answer(error, Dialect::Anthropic).await;
        assert_eq!(status, same_status);
        assert_eq!(headers.get(RETRY_AFTER), same_headers.get(RETRY_AFTER));
        let retry_after = headers.get(RETRY_AFTER);
        let retry_after = retry_after.map_or("-", |value| value.to_str().expect("a number"));
        let openai: serde_json::Value = serde_json::from_slice(&openai).expect("JSON");
        let anthropic: serde_json::Value = serde_json::from_slice(&anthropic).expect("JSON");
        assert_eq!(openai["error"]["message"], anthropic["error"]["message"]);
        let text = |value: &serde_json::Value| value.as_str().expect("a string").to_owned();
        [
            status.as_str(),
            &text(&openai["error"]["code"]),
            &text(&openai["error"]["type"]),
            &text(&anthropic["error"]["type"]),
            retry_after,
        ]
        .join(" ")
    }

    fn rate(retry_in: Duration) -> ApiError {
        ApiError::Denied(Denial::Rate { retry_in })
    }

    fn too_much(retry_in: Duration) -> ApiError {
        ApiError::TooMuchSent { retry_in }
    }

    fn used_up(kind: MonthlyKind, by_assignment: bool) -> ApiError {
        let resets = "2027-02-01T00:00[Europe/Berlin]";
        ApiError::Denied(Denial::Monthly {
            kind,
            resets: resets.parse().expect("a valid time"),
            by_assignment,
        })
    }

    fn of_upstream(status: u16, code: Option<&str>, retry_after: Option<&'static str>) -> ApiError {
        let headers = retry_after.into_iter();
        let headers = headers.map(|wait| (RETRY_AFTER, HeaderValue::from_static(wait)));
        ApiError::Upstream {
            status: StatusCode::from_u16(status).expect("a status"),
            code: code.map(Into::into),
            headers: Box::new(headers.collect()),
        }
    }

    fn broken_link() -> ApiError {
        ApiError::InvalidPolicy(GraphError {
            block: Some(Uuid::from_u128(5)),
            rule: GraphRule::Link,
        })
    }

    const BAD_PRICE: ApiError = ApiError::InvalidPrice { model_id: 3 };

    #[tokio::test]
    async fn proxy_errors_have_their_status_code_types_and_wait() {
        use ApiError as E;
        let closed = E::Denied(Denial::OutsideWindow { opens: None });
        for (error, expected) in [
            (
                E::UserTokenRequired {
                    provider: "p".into(),
                },
                "403 user_token_required invalid_request_error permission_error -",
            ),
            (
                E::ModelNotFound,
                "404 model_not_found invalid_request_error not_found_error -",
            ),
            (
                E::Denied(Denial::NoAccess),
                "404 model_not_found invalid_request_error not_found_error -",
            ),
            (
                closed,
                "403 outside_time_window invalid_request_error permission_error -",
            ),
            (
                used_up(MonthlyKind::Budget, false),
                "403 monthly_limit_reached invalid_request_error permission_error -",
            ),
            (
                rate(HOUR),
                "429 rate_limit_exceeded rate_limit_error rate_limit_error 3600",
            ),
            (
                E::Denied(Denial::Concurrency),
                "429 concurrency_limit_exceeded rate_limit_error rate_limit_error 2",
            ),
            (
                E::UnsupportedApi,
                "400 unsupported_api invalid_request_error invalid_request_error -",
            ),
            (
                E::UnsupportedEndpoint,
                "404 unsupported_endpoint invalid_request_error not_found_error -",
            ),
            (
                E::WebSocketRefused,
                "426 unsupported_endpoint invalid_request_error invalid_request_error -",
            ),
            (
                E::NoEndpoint,
                "503 no_endpoint_available server_error api_error 10",
            ),
            (
                E::EndpointBusy,
                "429 endpoint_busy rate_limit_error rate_limit_error 5",
            ),
            (
                E::InvalidRequest("Bad."),
                "400 invalid_request invalid_request_error invalid_request_error -",
            ),
            (
                E::TooLarge,
                "413 request_too_large invalid_request_error request_too_large -",
            ),
            (E::ServerBusy, "503 server_busy server_error api_error 5"),
            (
                E::UnsupportedParameter("n"),
                "400 unsupported_parameter invalid_request_error invalid_request_error -",
            ),
            (
                E::PreviousResponseNotFound,
                "400 previous_response_not_found invalid_request_error invalid_request_error -",
            ),
            (
                of_upstream(429, Some("insufficient_quota"), Some("0.5")),
                "429 insufficient_quota rate_limit_error rate_limit_error 0.5",
            ),
            (
                of_upstream(401, None, None),
                "401 upstream_error invalid_request_error authentication_error -",
            ),
            (
                of_upstream(402, None, None),
                "402 upstream_error invalid_request_error billing_error -",
            ),
            (
                of_upstream(529, None, None),
                "529 upstream_error server_error overloaded_error -",
            ),
        ] {
            assert_eq!(summary(&error).await, expected);
        }
        for (wait, secs) in [(Duration::from_millis(12_001), 13), (Duration::ZERO, 1)] {
            let expected =
                format!("429 rate_limit_exceeded rate_limit_error rate_limit_error {secs}");
            assert_eq!(summary(&rate(wait)).await, expected);
            assert_eq!(summary(&too_much(wait)).await, expected);
        }
    }

    #[tokio::test]
    async fn guard_and_management_errors_have_their_status_code_and_types() {
        use ApiError as E;
        let internal = E::Internal(anyhow::anyhow!("detail"));
        for (error, expected) in [
            (
                E::HostNotAllowed,
                "403 host_not_allowed invalid_request_error permission_error -",
            ),
            (
                E::OriginNotAllowed,
                "403 origin_not_allowed invalid_request_error permission_error -",
            ),
            (
                E::CsrfRequired,
                "403 csrf_header_required invalid_request_error permission_error -",
            ),
            (
                E::InvalidInvite,
                "400 invalid_invite invalid_request_error invalid_request_error -",
            ),
            (
                E::JoinRateLimited,
                "429 join_rate_limited rate_limit_error rate_limit_error 60",
            ),
            (
                E::TooManyChanges,
                "429 too_many_changes rate_limit_error rate_limit_error 60",
            ),
            (
                E::AdminKeyRequired,
                "403 admin_key_required invalid_request_error permission_error -",
            ),
            (
                E::NotFound,
                "404 not_found invalid_request_error not_found_error -",
            ),
            (
                E::NameTaken,
                "409 name_taken invalid_request_error invalid_request_error -",
            ),
            (
                broken_link(),
                "400 invalid_policy invalid_request_error invalid_request_error -",
            ),
            (
                E::PolicyChanged,
                "409 policy_changed invalid_request_error invalid_request_error -",
            ),
            (
                E::LastAdminKey,
                "409 last_admin_key invalid_request_error invalid_request_error -",
            ),
            (
                E::UnsupportedKeyType,
                "400 unsupported_key_type invalid_request_error invalid_request_error -",
            ),
            (
                BAD_PRICE,
                "400 invalid_price invalid_request_error invalid_request_error -",
            ),
            (
                E::ServiceAdminRequired,
                "403 service_admin_required invalid_request_error permission_error -",
            ),
            (
                E::QuotaReached("users"),
                "409 quota_reached invalid_request_error invalid_request_error -",
            ),
            (
                E::TenantActive,
                "409 tenant_active invalid_request_error invalid_request_error -",
            ),
            (
                E::LastTenant,
                "409 last_tenant invalid_request_error invalid_request_error -",
            ),
            (
                E::TenantFolderInUse,
                "409 tenant_folder_in_use invalid_request_error invalid_request_error -",
            ),
            (
                E::PricesMissing,
                "409 prices_missing invalid_request_error invalid_request_error -",
            ),
            (internal, "500 internal_error server_error api_error -"),
        ] {
            assert_eq!(summary(&error).await, expected);
        }
    }

    #[tokio::test]
    async fn bodies_have_the_documented_shape() {
        let internal = ApiError::Internal(anyhow::anyhow!("detail that only the log may see"));
        for (error, dialect, expected) in [
            (
                &internal,
                Dialect::OpenAi,
                r#"{"error":{"message":"Internal error.","type":"server_error","param":null,"code":"internal_error"}}"#,
            ),
            (
                &internal,
                Dialect::Anthropic,
                r#"{"type":"error","error":{"type":"api_error","message":"Internal error."}}"#,
            ),
            (
                &broken_link(),
                Dialect::OpenAi,
                r#"{"error":{"message":"Invalid policy: a link must go from a user or group to a provider, or from a provider to a model.","type":"invalid_request_error","param":null,"code":"invalid_policy","block_id":"00000000-0000-0000-0000-000000000005"}}"#,
            ),
            (
                &BAD_PRICE,
                Dialect::OpenAi,
                r#"{"error":{"message":"The prices of model 3 are not valid.","type":"invalid_request_error","param":null,"code":"invalid_price","model_id":3}}"#,
            ),
            (
                &ApiError::ServiceAdminRequired,
                Dialect::Anthropic,
                r#"{"type":"error","error":{"type":"permission_error","message":"This needs a service admin."}}"#,
            ),
            (
                &ApiError::QuotaReached("own providers"),
                Dialect::OpenAi,
                r#"{"error":{"message":"The organization's quota of own providers is reached.","type":"invalid_request_error","param":null,"code":"quota_reached"}}"#,
            ),
            (
                &ApiError::ServerBusy,
                Dialect::OpenAi,
                r#"{"error":{"message":"The server is busy. Try again in a moment.","type":"server_error","param":null,"code":"server_busy"}}"#,
            ),
            (
                &too_much(Duration::from_secs(2)),
                Dialect::OpenAi,
                r#"{"error":{"message":"Too much data was sent in a short time. Try again later.","type":"rate_limit_error","param":null,"code":"rate_limit_exceeded"}}"#,
            ),
        ] {
            assert_eq!(answer(error, dialect).await.2, expected);
        }
    }

    #[tokio::test]
    async fn no_access_looks_exactly_like_an_unknown_model() {
        for dialect in [Dialect::OpenAi, Dialect::Anthropic] {
            assert_eq!(
                answer(&ApiError::Denied(Denial::NoAccess), dialect).await,
                answer(&ApiError::ModelNotFound, dialect).await,
                "{dialect:?}"
            );
        }
    }

    #[test]
    fn a_used_up_month_names_the_limit_and_when_it_starts_again() {
        use MonthlyKind::{Budget, TokensIn, TokensOut};
        for (kind, by_assignment, expected) in [
            (Budget, false, "The monthly budget"),
            (TokensIn, false, "The monthly limit of input tokens"),
            (TokensOut, false, "The monthly limit of output tokens"),
            (Budget, true, "Your organization's monthly budget"),
            (
                TokensIn,
                true,
                "Your organization's monthly limit of input tokens",
            ),
        ] {
            assert_eq!(
                used_up(kind, by_assignment).to_string(),
                format!("{expected} is used up. It starts again on 1 February 2027.")
            );
        }
    }

    #[test]
    fn a_closed_model_names_its_next_opening() {
        let opens = "2027-01-04T08:00[Europe/Berlin]"
            .parse()
            .expect("a valid time");
        let message = ApiError::Denied(Denial::OutsideWindow { opens: Some(opens) }).to_string();
        assert!(
            message.contains("2027-01-04 08:00 (Europe/Berlin)"),
            "{message}"
        );
    }
}
