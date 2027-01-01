//! Errors of a global model's upstream, without their text: it can name the account that tenants share
//! and tell how much of its limits is used. What an error is called stays, for clients and the log.

use std::{borrow::Cow, time::Duration};

use http::{
    StatusCode,
    header::{CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE},
};
use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::value::{RawValue, to_raw_value};
use tokio::time::timeout;

use super::headers;
use crate::error::{ApiError, UPSTREAM_FAILED};

/// How much of an answer is read to find what its error is called.
const MAX_READ: usize = 64 << 10;
/// How long it may take to arrive after its head.
const MAX_READ_TIME: Duration = Duration::from_secs(5);
/// Longer ones are taken for a text.
const MAX_NAME: usize = 64;
const TYPE: &str = "type";
const CODE: &str = "code";
const OBJECT: &str = "object";
const ERROR: &str = "error";
const RESPONSE: &str = "response";
const CHOICES: &str = "choices";
const MESSAGE: &str = "message";
/// Every event that tells of an error has this, and few others.
const QUOTED_ERROR: &str = r#""error""#;

type Fields<'a> = IndexMap<String, &'a RawValue>;

/// What an upstream calls an error, as far as these are plain names or numbers.
#[derive(Default, Deserialize, Serialize)]
pub struct Names<'a> {
    #[serde(borrow, skip_serializing_if = "Option::is_none")]
    r#type: Option<&'a RawValue>,
    #[serde(borrow, skip_serializing_if = "Option::is_none")]
    code: Option<&'a RawValue>,
}

/// An error in an event, as the client gets it.
#[derive(Serialize)]
struct Retold<'a> {
    #[serde(flatten)]
    names: &'a Names<'a>,
    message: &'static str,
}

impl<'a> Names<'a> {
    /// `error` is JSON.
    fn of(error: &'a str) -> Self {
        let Self { r#type, code } = serde_json::from_str(error).unwrap_or_default();
        Self {
            r#type: r#type.filter(|name| is_name(name)),
            code: code.filter(|name| is_name(name)),
        }
    }

    fn of_answer(body: &'a [u8]) -> Self {
        let json = std::str::from_utf8(body).unwrap_or_default();
        let answer: Fields<'a> = serde_json::from_str(json).unwrap_or_default();
        // Old versions of vLLM have the fields of the error at the top level.
        Self::of(answer.get(ERROR).map_or(json, |error| error.get()))
    }

    pub fn log(&self, endpoint: Option<i64>, status: Option<StatusCode>) {
        let status = status.map(|status| status.as_u16());
        let [kind, code] = [self.r#type, self.code].map(|name| name.map(unquoted));
        tracing::warn!(
            endpoint,
            global = true,
            status,
            kind,
            code,
            "an upstream told of an error"
        );
    }
}

fn unquoted(name: &RawValue) -> &str {
    name.get().trim_matches('"')
}

fn is_name(value: &RawValue) -> bool {
    let name = unquoted(value);
    let is_plain = |byte: u8| byte.is_ascii_alphanumeric() || b"_-.".contains(&byte);
    (1..=MAX_NAME).contains(&name.len()) && name.bytes().all(is_plain)
}

/// Whether an answer with this status can be about the account instead of the request.
pub fn is_hidden(status: StatusCode) -> bool {
    matches!(status.as_u16(), 401..=404 | 429) || status.is_server_error()
}

/// The error to answer with instead of `answer`, which is an error that [`is_hidden`].
pub async fn read(mut answer: reqwest::Response, endpoint: Option<i64>) -> ApiError {
    let status = answer.status();
    let mut body = Vec::new();
    let arrive = async {
        while body.len() < MAX_READ
            && let Ok(Some(chunk)) = answer.chunk().await
        {
            body.extend_from_slice(&chunk);
        }
    };
    // An answer that breaks off or stalls is still this error, only without a name.
    _ = timeout(MAX_READ_TIME, arrive).await;
    let names = Names::of_answer(&body);
    names.log(endpoint, Some(status));
    let mut headers = headers::to_client(answer.headers(), true);
    for of_the_body in [CONTENT_TYPE, CONTENT_LENGTH, CONTENT_ENCODING] {
        headers.remove(of_the_body);
    }
    ApiError::Upstream {
        status,
        code: names.code.map(|code| unquoted(code).into()),
        headers: Box::new(headers),
    }
}

/// The data for the client if that of an `event`, or a whole answer, tells of an error, and what the
/// error is called.
///
/// The rest stays, without the `message`, `detail` and `user_id` beside an error at the top level.
pub fn retell(event: &[u8]) -> Option<(Names<'_>, Vec<u8>)> {
    let json = std::str::from_utf8(event).ok()?;
    if !json.contains(QUOTED_ERROR) {
        return None;
    }
    let fields: Fields<'_> = serde_json::from_str(json).ok()?;
    let (top_names, own_error) = retell_error(&fields).unzip();
    let (resp_names, own_response) = fields
        .get(RESPONSE)
        .and_then(|it| retell_object(it))
        .unzip();
    let (choice_names, own_choices) = fields
        .get(CHOICES)
        .and_then(|it| retell_choices(it))
        .unzip();
    if let Some(names) = top_names.or(resp_names).or(choice_names) {
        let mut fields: Fields<'_> = fields;
        if own_error.is_some() {
            fields.retain(|field, _| !matches!(&**field, MESSAGE | "detail" | "user_id"));
        }
        for (field, own) in [
            (ERROR, &own_error),
            (RESPONSE, &own_response),
            (CHOICES, &own_choices),
        ] {
            if let Some(own) = own {
                fields.insert(field.to_owned(), own);
            }
        }
        return Some((names, serde_json::to_vec(&fields).ok()?));
    }
    let is_error = |field: &str| fields.get(field).is_some_and(|it| it.get() == QUOTED_ERROR);
    if !is_error(TYPE) && !is_error(OBJECT) {
        return None;
    }
    // The event itself is the error.
    let own = to_raw_value(UPSTREAM_FAILED).ok()?;
    let told = fields.iter().filter_map(|(field, value)| {
        let value = match &**field {
            MESSAGE => &*own,
            TYPE | CODE | OBJECT | "sequence_number" if is_name(value) => value,
            TYPE | CODE | OBJECT | "sequence_number" | "param" => RawValue::NULL,
            _ => return None,
        };
        Some((field, value))
    });
    let told: IndexMap<_, _> = told.collect();
    Some((Names::of(json), serde_json::to_vec(&told).ok()?))
}

fn retell_error<'a>(fields: &Fields<'a>) -> Option<(Names<'a>, Box<RawValue>)> {
    let found = Names::of(error_in(fields)?);
    let own = retold(&found)?;
    Some((found, own))
}

fn retell_object<'a>(raw: &'a RawValue) -> Option<(Names<'a>, Box<RawValue>)> {
    let fields: Fields<'a> = serde_json::from_str(raw.get()).ok()?;
    let (found, own) = retell_error(&fields)?;
    let mut fields: Fields<'_> = fields;
    fields.insert(ERROR.to_owned(), &own);
    Some((found, to_raw_value(&fields).ok()?))
}

fn retell_choices<'a>(raw: &'a RawValue) -> Option<(Names<'a>, Box<RawValue>)> {
    let choices: Vec<&'a RawValue> = serde_json::from_str(raw.get()).ok()?;
    let mut names = None;
    let mut out = Vec::with_capacity(choices.len());
    for choice in choices {
        if let Some((found, own)) = retell_object(choice) {
            out.push(Cow::Owned(own));
            names.get_or_insert(found);
        } else {
            out.push(Cow::Borrowed(choice));
        }
    }
    Some((names?, to_raw_value(&out).ok()?))
}

/// The error among these fields; many events have one that is `null`.
fn error_in<'a>(fields: &Fields<'a>) -> Option<&'a str> {
    let error = fields.get(ERROR)?.get();
    (error.starts_with(['{', '"', '[']) && !matches!(error, r#""""# | "{}" | "[]")).then_some(error)
}

fn retold(names: &Names<'_>) -> Option<Box<RawValue>> {
    let message = UPSTREAM_FAILED;
    to_raw_value(&Retold { names, message }).ok()
}

#[cfg(test)]
mod tests {
    use futures_util::{StreamExt as _, stream};

    use super::*;
    use crate::server::testing::Log;

    const SECRET: &str = "Rate limit reached in organization org-AAA: Limit 30000, Used 22999";

    /// The event for the client; also logs the error.
    fn told(case: &str, event: &str) -> String {
        let (names, data) = retell(event.as_bytes()).unwrap_or_else(|| panic!("{case}: kept"));
        names.log(Some(7), Some(StatusCode::OK));
        String::from_utf8(data).expect("UTF-8")
    }

    #[test]
    fn an_event_that_is_an_error_keeps_only_what_is_known() {
        let own = UPSTREAM_FAILED;
        for (case, event, expected) in [
            (
                "responses",
                format!(
                    r#"{{"type":"error","code":"server_error","message":"{SECRET}","param":null,"sequence_number":1}}"#
                ),
                format!(
                    r#"{{"type":"error","code":"server_error","message":"{own}","param":null,"sequence_number":1}}"#
                ),
            ),
            (
                "old vLLM",
                format!(
                    r#"{{"object":"error","message":"{SECRET}","type":"InternalServerError","code":500}}"#
                ),
                format!(
                    r#"{{"object":"error","message":"{own}","type":"InternalServerError","code":500}}"#
                ),
            ),
            (
                "a text as the code of the event",
                format!(r#"{{"type":"error","code":"{SECRET}","message":"{SECRET}"}}"#),
                format!(r#"{{"type":"error","code":null,"message":"{own}"}}"#),
            ),
            (
                "a text as the type of the event",
                format!(
                    r#"{{"object":"error","message":"m","type":"{SECRET}","param":"{SECRET}","code":429}}"#
                ),
                format!(
                    r#"{{"object":"error","message":"{own}","type":null,"param":null,"code":429}}"#
                ),
            ),
            (
                "texts elsewhere in the event",
                format!(
                    r#"{{"type":"error","message":"m","detail":"{SECRET}","object":"{SECRET}","sequence_number":"{SECRET}"}}"#
                ),
                format!(
                    r#"{{"type":"error","message":"{own}","object":null,"sequence_number":null}}"#
                ),
            ),
        ] {
            assert_eq!(told(case, &event), expected, "{case}");
        }
    }

    #[test]
    fn an_error_in_an_event_loses_its_text_and_nothing_else() {
        let (log, _guard) = Log::capture();
        let long64 = "x".repeat(64);
        let long65 = "x".repeat(65);
        for (case, event, expected) in [
            (
                "chat",
                r#"{"id":"c","error":{"message":"$S","type":"tokens","param":null,"code":"rate_limit_exceeded","metadata":{"raw":"$S"}},"choices":[]}"#,
                r#"{"id":"c","error":{"type":"tokens","code":"rate_limit_exceeded","message":"$O"},"choices":[]}"#,
            ),
            (
                "failed response",
                r#"{"type":"response.failed","response":{"id":"r","error":{"code":"rate_limit_exceeded","message":"$S"},"usage":null},"sequence_number":3}"#,
                r#"{"type":"response.failed","response":{"id":"r","error":{"code":"rate_limit_exceeded","message":"$O"},"usage":null},"sequence_number":3}"#,
            ),
            (
                "messages",
                r#"{"type":"error","error":{"type":"overloaded_error","message":"$S"}}"#,
                r#"{"type":"error","error":{"type":"overloaded_error","message":"$O"}}"#,
            ),
            (
                "only a text",
                r#"{"error":"$S"}"#,
                r#"{"error":{"message":"$O"}}"#,
            ),
            (
                "texts instead of names",
                r#"{"error":{"code":"$S","type":{"a":"b"}}}"#,
                r#"{"error":{"message":"$O"}}"#,
            ),
            (
                "a long name",
                r#"{"error":{"code":"$65","type":"$64"}}"#,
                r#"{"error":{"type":"$64","message":"$O"}}"#,
            ),
            (
                "failed answer",
                r#"{"id":"r","object":"response","status":"failed","error":{"code":"server_error","message":"$S"},"output":[]}"#,
                r#"{"id":"r","object":"response","status":"failed","error":{"code":"server_error","message":"$O"},"output":[]}"#,
            ),
            (
                "choice error",
                r#"{"id":"c","choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":"error","error":{"code":429,"message":"$S","metadata":{"raw":"$S"}}}]}"#,
                r#"{"id":"c","choices":[{"index":0,"delta":{"content":"hi"},"finish_reason":"error","error":{"code":429,"message":"$O"}}]}"#,
            ),
            (
                "two choices with errors and one without",
                r#"{"id":"c","choices":[{"index":0,"error":{"code":429,"message":"$S"}},{"index":1,  "error":null,"message":{"content":"ok"}},{"index":2,"error":{"type":"server_error","code":500,"message":"$S"}}]}"#,
                r#"{"id":"c","choices":[{"index":0,"error":{"code":429,"message":"$O"}},{"index":1,  "error":null,"message":{"content":"ok"}},{"index":2,"error":{"type":"server_error","code":500,"message":"$O"}}]}"#,
            ),
            (
                "top-level and choice errors together",
                r#"{"id":"c","error":{"code":502,"message":"$S"},"choices":[{"index":0,"error":{"code":429,"message":"$S"}}]}"#,
                r#"{"id":"c","error":{"code":502,"message":"$O"},"choices":[{"index":0,"error":{"code":429,"message":"$O"}}]}"#,
            ),
            (
                "openrouter envelope with user_id",
                r#"{"error":{"message":"$S","code":429,"metadata":{"raw":"$S"}},"user_id":"user_SECRET"}"#,
                r#"{"error":{"code":429,"message":"$O"}}"#,
            ),
            (
                "sibling message and detail beside top-level error",
                r#"{"error":"Too Many Requests","message":"$S","detail":"$S"}"#,
                r#"{"error":{"message":"$O"}}"#,
            ),
            (
                "sibling message beside typed error",
                r#"{"type":"error","error":{"type":"x","message":"m"},"message":"$S"}"#,
                r#"{"type":"error","error":{"type":"x","message":"$O"}}"#,
            ),
            (
                "error as array",
                r#"{"error":["$S"]}"#,
                r#"{"error":{"message":"$O"}}"#,
            ),
        ] {
            let expand = |text: &str| {
                text.replace("$S", SECRET)
                    .replace("$O", UPSTREAM_FAILED)
                    .replace("$65", &long65)
                    .replace("$64", &long64)
            };
            assert_eq!(told(case, &expand(event)), expand(expected), "{case}");
        }
        let log = log.text();
        assert!(!log.contains("org-AAA"), "{log}");
        let first = log.lines().next().expect("a line");
        for field in ["endpoint=7", "status=200", "tokens", "rate_limit_exceeded"] {
            assert!(first.contains(field), "{field}: {first}");
        }
    }

    /// The code that is found if the body of an error is `sent` and then nothing more comes.
    async fn code_before_silence(sent: &'static str) -> Option<Box<str>> {
        let sent = stream::iter([Ok::<_, std::io::Error>(sent)]);
        let body = reqwest::Body::wrap_stream(sent.chain(stream::pending()));
        let mut answer = http::Response::new(body);
        *answer.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        let read = timeout(Duration::from_secs(6), read(answer.into(), None));
        match read.await.expect("it does not wait for the rest") {
            ApiError::Upstream { status, code, .. } => {
                assert_eq!(status, StatusCode::TOO_MANY_REQUESTS);
                code
            }
            error => panic!("{error}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_error_whose_body_stalls_is_told_with_what_has_arrived() {
        let whole = r#"{"error":{"code":"tpm"}}"#;
        for (sent, code) in [(whole, Some("tpm")), (&whole[..9], None)] {
            assert_eq!(code_before_silence(sent).await.as_deref(), code, "{sent}");
        }
    }

    #[test]
    fn other_events_are_left_alone() {
        for event in [
            r#"{"type":"response.completed","response":{"id":"r","error":null}}"#,
            r#"{"choices":[{"delta":{"content":"{\"error\":\"x\"}"}}]}"#,
            r#"{"choices":[{"delta":{"content":"a"},"finish_reason":"error"}],"error":null}"#,
            r#"{"error":"","choices":[{"message":{"content":"fine"}}]}"#,
            r#"{"error":{},"choices":[{"message":{"content":"fine"}}]}"#,
            r#"{"error":[],"choices":[{"message":{"content":"fine"}}]}"#,
            r#"{"choices":[{"error":"","message":{"content":"fine"}}]}"#,
            "[DONE]",
            r#""error""#,
        ] {
            assert!(retell(event.as_bytes()).is_none(), "{event}");
        }
    }
}
