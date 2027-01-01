//! Errors of a global model's upstream, without their text: it can name the account that tenants share
//! and tell how much of its limits is used. What an error is called stays, for clients and the log.

use std::{
    borrow::{Borrow, Cow},
    ops::ControlFlow,
    time::Duration,
};

use http::{
    StatusCode,
    header::{CONTENT_ENCODING, CONTENT_LENGTH, CONTENT_TYPE},
};
use indexmap::{IndexMap, map::Entry};
use memchr::memmem;
use serde::{
    Deserialize, Deserializer, Serialize,
    de::{MapAccess, Visitor},
};
use serde_json::value::{RawValue, to_raw_value};
use tokio::time::timeout;

use super::{headers, json};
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

#[derive(Eq, Hash, PartialEq, Deserialize, Serialize)]
#[serde(transparent)]
struct Field<'a>(#[serde(borrow)] Cow<'a, str>);

impl Borrow<str> for Field<'_> {
    fn borrow(&self) -> &str {
        &self.0
    }
}

type Fields<'a> = IndexMap<Field<'a>, &'a RawValue>;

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
        let answer = parse_fields(json, false).unwrap_or_default();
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

/// Whether `bytes` can hold an `"error"` key or value, including a `\u`-escaped one.
fn might_have_error(bytes: &[u8]) -> bool {
    memmem::find(bytes, QUOTED_ERROR.as_bytes()).is_some() || memmem::find(bytes, br"\u").is_some()
}

fn classify_quoted_error(bytes: &[u8]) -> Option<bool> {
    if bytes == QUOTED_ERROR.as_bytes() {
        Some(true)
    } else if bytes.starts_with(b"\"") && memmem::find(bytes, br"\u").is_some() {
        None
    } else {
        Some(false)
    }
}

fn is_quoted_error(raw: &RawValue) -> bool {
    let text = raw.get();
    classify_quoted_error(text.as_bytes())
        .unwrap_or_else(|| serde_json::from_str::<String>(text).is_ok_and(|value| value == ERROR))
}

fn is_envelope_field(field: &str) -> bool {
    matches!(
        field,
        ERROR
            | RESPONSE
            | CHOICES
            | TYPE
            | OBJECT
            | "id"
            | "status"
            | "model"
            | "created"
            | "sequence_number"
            | "index"
            | "finish_reason"
            | "stop_reason"
            | "usage"
            | "output"
    )
}

fn is_error_bytes(bytes: &[u8]) -> bool {
    !matches!(bytes, b"null" | b"false" | br#""""# | b"{}" | b"[]")
}

fn is_error_value(raw: &RawValue) -> bool {
    is_error_bytes(raw.get().as_bytes())
}

/// Zero-allocation single-pass verifier using [`super::json`]. Returns `true` only when `bytes` is
/// a valid top-level JSON object that carries no error at the top level, under `response`, or
/// inside `choices[]`. Any escaped key, error candidate, a value nested past [`json::MAX_SKIP_DEPTH`], or
/// malformed syntax returns `false` so [`retell`] falls back to `serde_json`.
fn has_no_error_fast(bytes: &[u8]) -> bool {
    let mut pos = 0;
    if scan_object_no_error(bytes, &mut pos, true).is_none() {
        return false;
    }
    json::skip_ws(bytes, &mut pos);
    pos == bytes.len()
}

fn scan_object_no_error(bytes: &[u8], pos: &mut usize, check_nested: bool) -> Option<()> {
    json::scan_delimited(bytes, pos, b'{', b'}', |pos| {
        let key = json::scan_plain_key(bytes, pos)?;
        match key {
            b"error" => {
                let start = *pos;
                json::skip_value(bytes, pos, json::MAX_SKIP_DEPTH)?;
                if is_error_bytes(bytes.get(start..*pos)?) {
                    return None;
                }
            }
            b"type" | b"object" if check_nested => {
                let start = *pos;
                json::skip_value(bytes, pos, json::MAX_SKIP_DEPTH)?;
                let value = bytes.get(start..*pos)?;
                if classify_quoted_error(value) != Some(false) {
                    return None;
                }
            }
            b"response" if check_nested && bytes.get(*pos) == Some(&b'{') => {
                scan_object_no_error(bytes, pos, false)?;
            }
            b"choices" if check_nested && bytes.get(*pos) == Some(&b'[') => {
                scan_choices_no_error(bytes, pos)?;
            }
            _ => json::skip_value(bytes, pos, json::MAX_SKIP_DEPTH)?,
        }
        Some(ControlFlow::Continue(()))
    })
}

fn scan_choices_no_error(bytes: &[u8], pos: &mut usize) -> Option<()> {
    json::scan_delimited(bytes, pos, b'[', b']', |pos| {
        if bytes.get(*pos) == Some(&b'{') {
            scan_object_no_error(bytes, pos, false)?;
        } else {
            json::skip_value(bytes, pos, json::MAX_SKIP_DEPTH)?;
        }
        Some(ControlFlow::Continue(()))
    })
}

fn error_field_bit(field: &str) -> u8 {
    match field {
        ERROR => 1 << 0,
        TYPE => 1 << 1,
        OBJECT => 1 << 2,
        RESPONSE => 1 << 3,
        CHOICES => 1 << 4,
        _ => 0,
    }
}

fn is_error_field(field: &str, value: &RawValue) -> bool {
    match field {
        ERROR => is_error_value(value),
        TYPE | OBJECT => is_quoted_error(value),
        RESPONSE => retell_object(value, false).is_some(),
        CHOICES => retell_choices(value).is_some(),
        _ => false,
    }
}

fn merge_field<'a>(
    fields: &mut Fields<'a>,
    confirmed: &mut u8,
    key: Field<'a>,
    value: &'a RawValue,
    check_nested: bool,
) {
    let mut slot = match fields.entry(key) {
        Entry::Vacant(slot) => {
            slot.insert(value);
            return;
        }
        Entry::Occupied(slot) => slot,
    };
    let name = &slot.key().0;
    let bit = if check_nested {
        error_field_bit(name)
    } else {
        u8::from(name == ERROR)
    };
    if bit == 0 {
        slot.insert(value);
        return;
    }
    if *confirmed & bit == 0 && is_error_field(name, slot.get()) {
        *confirmed |= bit;
    }
    if *confirmed & bit != 0 {
        return;
    }
    if is_error_field(name, value) {
        *confirmed |= bit;
    }
    slot.insert(value);
}

struct FieldsVisitor {
    check_nested: bool,
}

impl<'de> Visitor<'de> for FieldsVisitor {
    type Value = Fields<'de>;

    fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("a JSON object")
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
        let mut fields = Fields::new();
        let mut confirmed = 0u8;
        while let Some((key, value)) = map.next_entry::<Field<'de>, &'de RawValue>()? {
            merge_field(&mut fields, &mut confirmed, key, value, self.check_nested);
        }
        Ok(fields)
    }
}

/// Parses a JSON object without letting a benign duplicate key shadow an error-bearing one.
/// Only the top-level pass checks nested `response`/`choices` duplicates so parsing stays linear.
fn parse_fields(json: &str, check_nested: bool) -> Option<Fields<'_>> {
    let mut de = serde_json::Deserializer::from_str(json);
    de.deserialize_map(FieldsVisitor { check_nested })
        .ok()
        .filter(|_| de.end().is_ok())
}

fn scrub_fields<'a>(
    mut fields: Fields<'a>,
    in_choice: bool,
    own_error: Option<&'a RawValue>,
    own_response: Option<&'a RawValue>,
    own_choices: Option<&'a RawValue>,
) -> Fields<'a> {
    fields.retain(|field, value| {
        let name = &*field.0;
        is_envelope_field(name)
            || (in_choice && matches!(name, MESSAGE | "delta") && value.get().starts_with('{'))
    });
    for (field, own) in [
        (ERROR, own_error),
        (RESPONSE, own_response),
        (CHOICES, own_choices),
    ] {
        if let Some(own) = own {
            fields.insert(Field(Cow::Borrowed(field)), own);
        }
    }
    fields
}

/// The data for the client if that of an `event`, or a whole answer, tells of an error, and what the
/// error is called.
///
/// When an object carries an `error`, only its safe protocol envelope fields stay (plus object
/// `delta`/`message` inside `choices[]`).
pub fn retell(event: &[u8]) -> Option<(Names<'_>, Vec<u8>)> {
    if !might_have_error(event) || has_no_error_fast(event) {
        return None;
    }
    retell_serde(event)
}

fn retell_serde(event: &[u8]) -> Option<(Names<'_>, Vec<u8>)> {
    let json = std::str::from_utf8(event).ok()?;
    let fields = parse_fields(json, true)?;
    let (top_names, own_error) = retell_error(&fields).unzip();
    let (resp_names, own_response) = fields
        .get(RESPONSE)
        .and_then(|it| retell_object(it, false))
        .unzip();
    let (choice_names, own_choices) = fields
        .get(CHOICES)
        .and_then(|it| retell_choices(it))
        .unzip();
    if let Some(names) = top_names.or(resp_names).or(choice_names) {
        let fields = scrub_fields(
            fields,
            false,
            own_error.as_deref(),
            own_response.as_deref(),
            own_choices.as_deref(),
        );
        return Some((names, serde_json::to_vec(&fields).ok()?));
    }
    let is_error = |field: &str| fields.get(field).copied().is_some_and(is_quoted_error);
    if !is_error(TYPE) && !is_error(OBJECT) {
        return None;
    }
    // The event itself is the error.
    let own = to_raw_value(UPSTREAM_FAILED).ok()?;
    let told = fields.iter().filter_map(|(field, value)| {
        let value = match &*field.0 {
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

fn retell_object(raw: &RawValue, in_choice: bool) -> Option<(Names<'_>, Box<RawValue>)> {
    if !might_have_error(raw.get().as_bytes()) {
        return None;
    }
    let fields = parse_fields(raw.get(), false)?;
    let (found, own) = retell_error(&fields)?;
    let fields = scrub_fields(fields, in_choice, Some(&own), None, None);
    Some((found, to_raw_value(&fields).ok()?))
}

fn retell_choices<'a>(raw: &'a RawValue) -> Option<(Names<'a>, Box<RawValue>)> {
    if !might_have_error(raw.get().as_bytes()) {
        return None;
    }
    let choices: Vec<&'a RawValue> = serde_json::from_str(raw.get()).ok()?;
    let mut names = None;
    let mut out = Vec::with_capacity(choices.len());
    for choice in choices {
        if let Some((found, own)) = retell_object(choice, true) {
            out.push(Cow::Owned(own));
            names.get_or_insert(found);
        } else {
            out.push(Cow::Borrowed(choice));
        }
    }
    Some((names?, to_raw_value(&out).ok()?))
}

/// The error among these fields; many events have one that is empty, `null` or `false`.
fn error_in<'a>(fields: &Fields<'a>) -> Option<&'a str> {
    let error = *fields.get(ERROR)?;
    is_error_value(error).then_some(error.get())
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

    fn assert_retell_cases(cases: &[(&str, &str, &str)]) {
        let long64 = "x".repeat(64);
        let long65 = "x".repeat(65);
        for &(case, event, expected) in cases {
            let expand = |text: &str| {
                text.replace("$S", SECRET)
                    .replace("$O", UPSTREAM_FAILED)
                    .replace("$65", &long65)
                    .replace("$64", &long64)
            };
            assert_eq!(told(case, &expand(event)), expand(expected), "{case}");
        }
    }

    #[test]
    fn an_error_in_an_event_loses_its_text_and_nothing_else() {
        let (log, _guard) = Log::capture();
        assert_retell_cases(&[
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
        ]);
        let log = log.text();
        assert!(!log.contains("org-AAA"), "{log}");
        let first = log.lines().next().expect("a line");
        for field in ["endpoint=7", "status=200", "tokens", "rate_limit_exceeded"] {
            assert!(first.contains(field), "{field}: {first}");
        }
    }

    #[test]
    fn escaped_duplicate_and_nested_errors_lose_their_text() {
        assert_retell_cases(&[
            (
                "error as number or bool",
                r#"{"id":"c","error":429,"message":"$S","organization":"org-1"}"#,
                r#"{"id":"c","error":{"message":"$O"}}"#,
            ),
            (
                "error as true",
                r#"{"error":true,"message":"$S"}"#,
                r#"{"error":{"message":"$O"}}"#,
            ),
            (
                "unicode escaped top-level error",
                r#"{"id":"c","\u0065rror":{"code":429,"message":"$S"},"organization":"org-1","metadata":{"k":"$S"},"extra":"$S"}"#,
                r#"{"id":"c","error":{"code":429,"message":"$O"}}"#,
            ),
            (
                "unicode escaped nested response error with siblings",
                r#"{"type":"response.failed","response":{"id":"r","\u0065rror":{"code":"server_error","message":"$S"},"detail":"$S","user_id":"user_SECRET","message":"$S","organization":"org-1","delta":{"content":"$S"},"instructions":"$S"},"sequence_number":3}"#,
                r#"{"type":"response.failed","response":{"id":"r","error":{"code":"server_error","message":"$O"}},"sequence_number":3}"#,
            ),
            (
                "unicode escaped nested choice error strips string message and extras",
                r#"{"id":"c","choices":[{"index":0,"\u0065rror":{"code":429,"message":"$S"},"detail":"$S","user_id":"user_SECRET","message":"$S","delta":"$S","organization":"org-1"}]}"#,
                r#"{"id":"c","choices":[{"index":0,"error":{"code":429,"message":"$O"}}]}"#,
            ),
            (
                "top-level error strips object message and delta",
                r#"{"type":"error","id":"r","object":"response","status":"failed","model":"m","created":1,"sequence_number":2,"index":0,"finish_reason":"error","stop_reason":null,"usage":null,"output":[],"error":{"code":500,"message":"$S"},"message":{"role":"assistant","content":"$S"},"delta":{"content":"$S"},"instructions":"$S","organization":"org-1","extra":"$S","metadata":{"raw":"$S"}}"#,
                r#"{"type":"error","id":"r","object":"response","status":"failed","model":"m","created":1,"sequence_number":2,"index":0,"finish_reason":"error","stop_reason":null,"usage":null,"output":[],"error":{"code":500,"message":"$O"}}"#,
            ),
            (
                "unicode escaped event type",
                r#"{"type":"\u0065rror","message":"$S","detail":"$S"}"#,
                r#"{"type":null,"message":"$O"}"#,
            ),
            (
                "top-level non-envelope siblings beside choice error",
                r#"{"id":"c","choices":[{"index":0,"error":{"code":429,"message":"$S"}}],"detail":"$S","user_id":"user_SECRET","organization":"org-AAA"}"#,
                r#"{"id":"c","choices":[{"index":0,"error":{"code":429,"message":"$O"}}]}"#,
            ),
            (
                "top-level non-envelope siblings beside response error",
                r#"{"type":"response.failed","response":{"id":"r","error":{"code":"server_error","message":"$S"}},"detail":"$S","instructions":"$S","organization":"org-AAA","sequence_number":3}"#,
                r#"{"type":"response.failed","response":{"id":"r","error":{"code":"server_error","message":"$O"}},"sequence_number":3}"#,
            ),
            (
                "duplicate unicode escaped error shadowed by null",
                r#"{"\u0065rror":{"code":429,"message":"$S"},"error":null}"#,
                r#"{"error":{"code":429,"message":"$O"}}"#,
            ),
            (
                "duplicate error shadowed by false",
                r#"{"error":{"code":429,"message":"$S"},"error":false}"#,
                r#"{"error":{"code":429,"message":"$O"}}"#,
            ),
            (
                "duplicate response shadowed by benign object",
                r#"{"type":"response.failed","response":{"id":"r","error":{"code":500,"message":"$S"}},"response":{"id":"r"}}"#,
                r#"{"type":"response.failed","response":{"id":"r","error":{"code":500,"message":"$O"}}}"#,
            ),
            (
                "duplicate choices shadowed by empty array",
                r#"{"id":"c","choices":[{"index":0,"error":{"code":429,"message":"$S"}}],"choices":[]}"#,
                r#"{"id":"c","choices":[{"index":0,"error":{"code":429,"message":"$O"}}]}"#,
            ),
            (
                "duplicate unicode escaped event type shadowed by message",
                r#"{"type":"\u0065rror","message":"$S","type":"message"}"#,
                r#"{"type":null,"message":"$O"}"#,
            ),
            (
                "duplicate null then error keeps error",
                r#"{"error":null,"\u0065rror":{"code":429,"message":"$S"}}"#,
                r#"{"error":{"code":429,"message":"$O"}}"#,
            ),
            (
                "duplicate message then escaped error type keeps error",
                r#"{"type":"message","type":"\u0065rror","message":"$S"}"#,
                r#"{"type":null,"message":"$O"}"#,
            ),
            (
                "duplicate nested error inside choice shadowed by null",
                r#"{"id":"c","choices":[{"index":0,"error":{"code":429,"message":"$S"},"\u0065rror":null}]}"#,
                r#"{"id":"c","choices":[{"index":0,"error":{"code":429,"message":"$O"}}]}"#,
            ),
        ]);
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

    #[test]
    fn fields_borrow_unescaped_keys_and_decode_escaped_keys() {
        let fields: Fields<'_> =
            serde_json::from_str(r#"{"id":"c","\u0065rror":null}"#).expect("JSON");
        let mut keys = fields.keys();
        let first = keys.next().expect("id");
        assert!(matches!(&first.0, Cow::Borrowed("id")));
        let second = keys.next().expect("error");
        assert!(matches!(&second.0, Cow::Owned(name) if name == ERROR));
    }

    #[test]
    fn nested_parse_fields_deduplicates_only_error() {
        let json = r#"{"response":{"error":{"code":500,"message":"x"}},"response":0,"choices":[{"error":429}],"choices":[],"type":"error","type":"ok","error":{"code":429,"message":"x"},"error":null}"#;
        let fields = parse_fields(json, false).expect("JSON");
        assert_eq!(fields.get(RESPONSE).map(|v| v.get()), Some("0"));
        assert_eq!(fields.get(CHOICES).map(|v| v.get()), Some("[]"));
        assert_eq!(fields.get(TYPE).map(|v| v.get()), Some(r#""ok""#));
        assert_eq!(
            fields.get(ERROR).map(|v| v.get()),
            Some(r#"{"code":429,"message":"x"}"#)
        );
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
        for (event, expect_fast_clean) in [
            (
                r#"{"type":"response.completed","response":{"id":"r","error":null}}"#,
                true,
            ),
            (
                r#"{"choices":[{"delta":{"content":"{\"error\":\"x\"}"}}]}"#,
                true,
            ),
            (
                r#"{"choices":[{"delta":{"content":"a"},"finish_reason":"error"}],"error":null}"#,
                true,
            ),
            (
                r#"{"choices":[{"message":{"content":"an error happened"},"error":null}],"error":null}"#,
                true,
            ),
            (
                r#"{"error":"","choices":[{"message":{"content":"fine"}}]}"#,
                true,
            ),
            (
                r#"{"error":{},"choices":[{"message":{"content":"fine"}}]}"#,
                true,
            ),
            (
                r#"{"error":[],"choices":[{"message":{"content":"fine"}}]}"#,
                true,
            ),
            (
                r#"{"error":false,"choices":[{"message":{"content":"fine"}}]}"#,
                true,
            ),
            (
                r#"{"choices":[{"error":"","message":{"content":"fine"}}]}"#,
                true,
            ),
            (
                r#"{"choices":[null,{"error":null,"message":{"content":"ok"}}],"response":null,"error":null}"#,
                true,
            ),
            (
                r#"{"type":"message","object":"chat.completion","choices":[{"message":{"content":"hello \u003cworld\u003e"}}],"error":null}"#,
                true,
            ),
            ("[DONE]", false),
            (r#""error""#, false),
        ] {
            assert_eq!(
                has_no_error_fast(event.as_bytes()),
                expect_fast_clean,
                "{event}"
            );
            assert!(retell(event.as_bytes()).is_none(), "{event}");
            assert!(retell_serde(event.as_bytes()).is_none(), "{event}");
        }

        // Fast path falls back conservatively on escaped keys/values, spaced empty containers,
        // non-object-then-error choices, and nesting beyond MAX_SKIP_DEPTH; results match serde.
        let (open, close) = ("[".repeat(65), "]".repeat(65));
        let deep = format!(
            r#"{{"choices":[{{"message":{{"x":{open}{close}}},"error":{{"code":429,"message":"{SECRET}"}}}}]}}"#,
        );
        let deep_clean =
            format!(r#"{{"choices":[{{"message":{{"x":{open}{close}}},"error":null}}]}}"#);
        for fallback_event in [
            r#"{"error":{ }}"#,
            r#"{"error":[ ]}"#,
            r#"{"choices":[null,{"error":{"code":429,"message":"secret"}}]}"#,
            r#"{"choices":[{"error":null}],"choices":[{"error":429}]}"#,
            r#"{"response":{"error":null},"response":{"error":429}}"#,
            r#"{"response":{"\u0065rror":429}}"#,
            r#"{"object":"\u0065rror","message":"secret"}"#,
            r#"{"type":"ok","type":"error","message":"secret"}"#,
            r#"{"choices":[{"message":{"content":"ok"},"error":null}],"error":null} trailing"#,
            deep.as_str(),
            deep_clean.as_str(),
        ] {
            assert!(
                !has_no_error_fast(fallback_event.as_bytes()),
                "{fallback_event}"
            );
            let actual = retell(fallback_event.as_bytes()).map(|(_, b)| b);
            let reference = retell_serde(fallback_event.as_bytes()).map(|(_, b)| b);
            assert_eq!(actual, reference, "{fallback_event}");
        }
    }
}
