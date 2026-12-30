//! The request body, of which only the top level is parsed. What lies below is read, where a decision
//! needs it, without building it.
//!
//! What goes upstream is written from that same map. A second `model` key therefore cannot pass the
//! access check with another value than the one sent, and nested values keep their exact bytes. A key
//! that the server behind the endpoint could read as another one is refused.
//!
//! A `model` further down is refused too, but not searched for in schemas, arguments and metadata:
//! they are the client's own data, in which no provider looks for a model to run.

use std::borrow::Cow;

use bytes::Bytes;
use indexmap::IndexMap;
use serde::{Deserialize as _, Serialize, Serializer, ser::SerializeMap as _};
use serde_json::value::RawValue;

use crate::{catalog::Api, error::ApiError};

/// About the nesting `serde_json` itself accepts. It skips nested values without counting, but the
/// server behind the endpoint may parse them recursively.
const MAX_DEPTH: u32 = 128;
/// Far more than any API has. Each field costs memory many times its few bytes.
const MAX_FIELDS: u32 = 1000;

const MODEL: &str = "model";
const STREAM: &str = "stream";
const STREAM_OPTIONS: &str = "stream_options";
const INCLUDE_USAGE: &str = "include_usage";
/// The fields a decision is taken on.
const DECIDED: [&str; 6] = [
    MODEL,
    STREAM,
    STREAM_OPTIONS,
    "previous_response_id",
    "background",
    "conversation",
];
/// Keys whose values may name a `model`, at every level.
const FREE_FORM: [&str; 13] = [
    "parameters",
    "input_schema",
    "output_schema",
    "schema",
    "json_schema",
    "guided_json",
    "structured_outputs",
    "chat_template_kwargs",
    "input_examples",
    "arguments",
    "metadata",
    "client_metadata",
    "svg_usage",
];
/// The `type` of an item that records which model made an image. Clients send it back.
const PAST_CALL: &str = r#""image_generation_call""#;
/// The parameter to blame when a nested object chooses a model.
const NESTED_MODEL: &str = "model inside a tool or item";
/// How the `type` of `OpenRouter`'s own tools starts. They run other models without naming them.
const OPENROUTER: &str = "openrouter:";
/// The parameter to blame for such a tool.
const OPENROUTER_TOOL: &str = r#"type "openrouter:…""#;
/// Fields that go around the policy: a provider runs another model or adapter than `model` by them;
/// continues, by `thread`, a conversation stored under a key that users may share; or, by
/// `request_id`, stores a response under an id that may be another user's.
const REFUSED: [&str; 8] = [
    "models",
    "fallbacks",
    "preset",
    "plugins",
    "lora",
    "lora_path",
    "thread",
    "request_id",
];

type Fields<'a> = IndexMap<String, &'a RawValue>;

/// A request body that borrows its values from the received bytes.
pub struct Body<'a> {
    fields: Fields<'a>,
    model: String,
    stream: bool,
    /// Replaces the client's `stream_options`, which do not ask for usage.
    stream_options: Option<Fields<'a>>,
}

impl<'a> Body<'a> {
    pub fn parse(body: &'a [u8], api: Api) -> Result<Self, ApiError> {
        const NOT_AN_OBJECT: ApiError =
            ApiError::InvalidRequest("The request body is not a valid JSON object.");
        let json = std::str::from_utf8(body).map_err(|_| NOT_AN_OBJECT)?;
        scan(json)?;
        let mut fields: Fields<'a> = serde_json::from_str(json).map_err(|_| NOT_AN_OBJECT)?;
        check_names(&fields, &DECIDED)?;
        let refused = |name: &String| {
            REFUSED
                .into_iter()
                .find(|refused| name.eq_ignore_ascii_case(refused))
        };
        if let Some(field) = fields.keys().find_map(refused) {
            return Err(ApiError::UnsupportedParameter(field));
        }

        let model = fields
            .get(MODEL)
            .and_then(|model| serde_json::from_str(model.get()).ok())
            .ok_or(ApiError::InvalidRequest(
                "The field model is missing or not a string.",
            ))?;
        let stream = is_true(fields.get(STREAM).copied()).ok_or(ApiError::InvalidRequest(
            "The field stream must be true or false.",
        ))?;
        let stream_options = if stream && matches!(api, Api::Chat | Api::Completions) {
            // Keeps its place if the client sent it.
            let options = *fields
                .entry(STREAM_OPTIONS.to_owned())
                .or_insert(RawValue::NULL);
            with_usage(options)?
        } else {
            None
        };
        Ok(Self {
            fields,
            model,
            stream,
            stream_options,
        })
    }

    /// The public model name the client asked for.
    pub fn model(&self) -> &str {
        &self.model
    }

    pub const fn is_stream(&self) -> bool {
        self.stream
    }

    /// Whether the stream will carry a usage event the client did not ask for.
    pub const fn hides_usage(&self) -> bool {
        self.stream_options.is_some()
    }

    /// The client's value of a top-level field.
    pub fn get(&self, field: &str) -> Option<&'a RawValue> {
        self.fields.get(field).copied()
    }

    /// The body for an endpoint that knows the model as `upstream_name`.
    pub fn render(&self, upstream_name: &str) -> Result<Bytes, ApiError> {
        const ADDED: usize = r#","stream_options":{"include_usage":true}"#.len();
        let values: usize = self
            .fields
            .iter()
            .map(|(name, value)| name.len() + value.get().len() + r#""":,"#.len())
            .sum();
        let mut json = Vec::with_capacity(values + upstream_name.len() + ADDED);
        let body = Rendered {
            body: self,
            upstream_name,
        };
        serde_json::to_writer(&mut json, &body).map_err(anyhow::Error::from)?;
        Ok(json.into())
    }
}

struct Rendered<'a> {
    body: &'a Body<'a>,
    upstream_name: &'a str,
}

impl Serialize for Rendered<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let fields = &self.body.fields;
        let mut map = serializer.serialize_map(Some(fields.len()))?;
        for (name, value) in fields {
            match (name.as_str(), &self.body.stream_options) {
                (MODEL, _) => map.serialize_entry(name, self.upstream_name)?,
                (STREAM_OPTIONS, Some(options)) => map.serialize_entry(name, options)?,
                _ => map.serialize_entry(name, value)?,
            }
        }
        map.end()
    }
}

/// `options` with usage switched on, or `None` if they already ask for it.
fn with_usage(options: &RawValue) -> Result<Option<Fields<'_>>, ApiError> {
    const INVALID: ApiError = ApiError::InvalidRequest("The field stream_options is not valid.");
    scan(options.get())?;
    let mut options = Option::<Fields<'_>>::deserialize(options)
        .map_err(|_| INVALID)?
        .unwrap_or_default();
    check_names(&options, &[INCLUDE_USAGE])?;
    if is_true(options.get(INCLUDE_USAGE).copied()).ok_or(INVALID)? {
        return Ok(None);
    }
    options.insert(INCLUDE_USAGE.to_owned(), RawValue::TRUE);
    Ok(Some(options))
}

/// A missing flag or `null` is false; `None` if the value is not a flag at all. An upstream could
/// read `"true"` as true, so guessing would lose the usage of that request.
fn is_true(flag: Option<&RawValue>) -> Option<bool> {
    match flag.map(RawValue::get) {
        Some("true") => Some(true),
        Some("false" | "null") | None => Some(false),
        Some(_) => None,
    }
}

/// Refuses, before anything is built from it, an object that is nested too deeply, has too many
/// fields or names a second model. Whether it is valid JSON is left to the parser.
///
/// A provider's own tools name the model they run, wherever a request can define or set up a tool. So
/// no object inside `json` may have a `model`, except in [`FREE_FORM`] values and in a past call, and
/// none may be a tool of `OpenRouter`.
fn scan(json: &str) -> Result<(), ApiError> {
    let mut depth = 0;
    let mut fields = 1;
    let mut objects = OpenObjects::default();
    // The level that a value being passed over is in.
    let mut free_in = None;
    let mut last_string = "";
    let mut value = Value::Searched;
    let bytes = json.as_bytes();
    let mut pos = 0;
    while let Some(&byte) = bytes.get(pos) {
        pos += 1;
        match byte {
            b'"' => {
                let from = pos - 1;
                skip_string(bytes, &mut pos);
                last_string = json.get(from..pos).unwrap_or_default();
                if let Value::Type { unique } = value {
                    objects.add_type(last_string, unique)?;
                }
            }
            // Only a key is followed by a colon.
            b':' if free_in.is_none() => {
                value = objects.add_key(&unescaped(last_string), depth);
            }
            b'[' | b'{' if depth == MAX_DEPTH => {
                return Err(ApiError::InvalidRequest(
                    "The request body is nested too deeply.",
                ));
            }
            b'[' | b'{' => {
                objects.open(depth);
                if matches!(value, Value::Free) || matches!(value, Value::Input) && byte == b'{' {
                    free_in = Some(depth);
                }
                value = Value::Searched;
                depth += 1;
            }
            b']' | b'}' => {
                depth = depth.saturating_sub(1);
                if objects.has_model & !objects.is_past_call & (1 << depth) != 0 {
                    return Err(ApiError::UnsupportedParameter(NESTED_MODEL));
                }
                free_in = free_in.filter(|&level| level != depth);
            }
            b',' if depth == 1 && fields == MAX_FIELDS => {
                return Err(ApiError::InvalidRequest(
                    "The request body has too many fields.",
                ));
            }
            b',' => {
                value = Value::Searched;
                fields += u32::from(depth == 1);
            }
            _ => {}
        }
    }
    Ok(())
}

/// What [`scan`] has to know about the value of the last key.
enum Value {
    Searched,
    /// Passed over.
    Free,
    /// The arguments of a tool call if it is an object, else possibly a conversation.
    Input,
    /// Of a `type`, with the bit of its object, or no bit if the object had a `type` before.
    Type {
        unique: u128,
    },
}

/// What [`scan`] knows about the objects it is in: one bit for each level.
#[derive(Default)]
struct OpenObjects {
    has_model: u128,
    has_type: u128,
    /// The only `type` so far is [`PAST_CALL`].
    is_past_call: u128,
}

impl OpenObjects {
    /// Forgets the last object at this level.
    const fn open(&mut self, depth: u32) {
        let others = !(1 << depth);
        self.has_model &= others;
        self.has_type &= others;
        self.is_past_call &= others;
    }

    /// Notes a key of the innermost object, which is the body itself at depth 1.
    fn add_key(&mut self, key: &str, depth: u32) -> Value {
        if FREE_FORM.contains(&key) {
            return Value::Free;
        }
        let level = 1 << depth.saturating_sub(1);
        if key.eq_ignore_ascii_case("type") {
            let unique = level & !self.has_type;
            self.has_type |= level;
            self.is_past_call &= !level;
            return Value::Type { unique };
        }
        if depth > 1 && key == "input" {
            return Value::Input;
        }
        if depth > 1 && key.eq_ignore_ascii_case(MODEL) {
            self.has_model |= level;
        }
        Value::Searched
    }

    /// Notes the value of a `type`, still in quotes.
    fn add_type(&mut self, string: &str, unique: u128) -> Result<(), ApiError> {
        let name = unescaped(string);
        let start = name.get(..OPENROUTER.len());
        if start.is_some_and(|start| start.eq_ignore_ascii_case(OPENROUTER)) {
            return Err(ApiError::UnsupportedParameter(OPENROUTER_TOOL));
        }
        if string == PAST_CALL {
            self.is_past_call |= unique;
        }
        Ok(())
    }
}

/// The text of a string in quotes. One that cannot be decoded is no name that matters here.
fn unescaped(string: &str) -> Cow<'_, str> {
    if memchr::memchr(b'\\', string.as_bytes()).is_some() {
        Cow::Owned(serde_json::from_str(string).unwrap_or_default())
    } else {
        Cow::Borrowed(string.trim_matches('"'))
    }
}

/// Refuses a key that a server could take for one of `decided`. Go, for one, matches keys without
/// regard to case, and folds a few characters outside ASCII into ASCII ones.
fn check_names(fields: &Fields<'_>, decided: &[&str]) -> Result<(), ApiError> {
    let misread = |name: &String| {
        !name.is_ascii()
            || decided
                .iter()
                .any(|&field| name != field && name.eq_ignore_ascii_case(field))
    };
    if fields.keys().any(misread) {
        return Err(ApiError::InvalidRequest(
            "A field name is not ASCII or differs from a known field only in case.",
        ));
    }
    Ok(())
}

/// Moves behind the closing quote.
fn skip_string(bytes: &[u8], pos: &mut usize) {
    while let Some(rest) = bytes.get(*pos..)
        && !rest.is_empty()
    {
        let Some(offset) = memchr::memchr2(b'"', b'\\', rest) else {
            *pos = bytes.len();
            return;
        };
        let found = *pos + offset;
        if rest.get(offset) == Some(&b'\\') {
            *pos = (found + 2).min(bytes.len());
        } else {
            *pos = found + 1;
            return;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse(json: &str, api: Api) -> Body<'_> {
        Body::parse(json.as_bytes(), api).unwrap_or_else(|error| panic!("{json}: {error}"))
    }

    fn rendered(json: &str, api: Api) -> String {
        let bytes = parse(json, api).render("up/stream").expect("renders");
        String::from_utf8(bytes.into()).expect("UTF-8")
    }

    #[test]
    fn the_last_duplicate_decides_and_is_the_only_one_sent() {
        for json in [
            r#"{"model":"allowed","n":1,"model":"forbidden"}"#,
            r#"{"model":"allowed","n":1,"mod\u0065l":"forbidden"}"#,
        ] {
            assert_eq!(parse(json, Api::Chat).model(), "forbidden", "{json}");
            assert_eq!(
                rendered(json, Api::Chat),
                r#"{"model":"up/stream","n":1}"#,
                "{json}"
            );
        }
    }

    #[test]
    fn everything_but_the_model_keeps_its_bytes_and_order() {
        let nested = r#""z":1.0e+02,"messages":[ {"b":"\u00e9\/é\ud800", "a":12345678901234567890.10 } ],"a":-0"#;
        for api in Api::ALL {
            let sent = rendered(&format!(r#"{{ {nested} , "model" : "m" }}"#), api);
            assert_eq!(
                sent,
                format!(r#"{{{nested},"model":"up/stream"}}"#),
                "{api:?}"
            );
        }
    }

    #[test]
    fn usage_is_asked_for_only_in_streamed_chat_and_completions() {
        let added = r#","stream_options":{"include_usage":true}"#;
        let kept = |rest: &str| format!(r#"{{"model":"up/stream"{rest}}}"#);
        for (rest, sent, hides) in [
            (
                r#","stream":true"#,
                kept(&format!(r#","stream":true{added}"#)),
                true,
            ),
            (
                r#","stream_options":null,"stream":true"#,
                kept(&format!(r#"{added},"stream":true"#)),
                true,
            ),
            (
                r#","stream":true,"stream_options":{"x":1.0,"include_usage":false}"#,
                kept(r#","stream":true,"stream_options":{"x":1.0,"include_usage":true}"#),
                true,
            ),
            (
                r#","stream":true,"stream_options":{ "include_usage":true }"#,
                kept(r#","stream":true,"stream_options":{ "include_usage":true }"#),
                false,
            ),
            (r#","stream":false"#, kept(r#","stream":false"#), false),
            (r#","stream":null"#, kept(r#","stream":null"#), false),
            ("", kept(""), false),
        ] {
            let json = format!(r#"{{"model":"m"{rest}}}"#);
            for api in [Api::Chat, Api::Completions] {
                assert_eq!(rendered(&json, api), sent, "{json}");
                assert_eq!(parse(&json, api).hides_usage(), hides, "{json}");
            }
        }
        for api in [Api::Responses, Api::Messages] {
            let json = r#"{"model":"m","stream":true}"#;
            assert_eq!(rendered(json, api), kept(r#","stream":true"#), "{api:?}");
            let body = parse(json, api);
            assert!(body.is_stream() && !body.hides_usage(), "{api:?}");
        }
    }

    #[test]
    fn broken_bodies_are_invalid_requests() {
        let private = r#"{"$serde_json::private::RawValue":"{\"model\":\"m\"}"}"#;
        let deep = |levels: usize| {
            format!(
                r#"{{"model":"m","x":{}{}}}"#,
                "[".repeat(levels),
                "]".repeat(levels)
            )
        };
        let numbered = |count: usize| {
            let fields: Vec<_> = (0..count).map(|n| format!(r#""{n}":1"#)).collect();
            fields.join(",")
        };
        // `model` and `stream` make two more.
        let wide = |fields: usize| {
            let more = numbered(fields - 2);
            format!(r#"{{"model":"m","stream":false,{more}}}"#)
        };
        let wide_options = |fields: usize| {
            let more = numbered(fields);
            format!(r#"{{"model":"m","stream":true,"stream_options":{{{more}}}}}"#)
        };
        // The object itself is one level; brackets in strings are not levels, and commas only
        // separate fields at that level. Only the spelling of the known fields is fixed.
        for json in [
            deep(127),
            format!(r#"{{"model":"m","x":"\"{}"}}"#, "[".repeat(1000)),
            wide(1000),
            wide_options(1000),
            format!(r#"{{"model":"m","x":[{}0],"y":"{0}"}}"#, "0,".repeat(2000)),
            r#"{"model":"m","previous_response_id":"r","background":false,"conversation":"c"}"#
                .to_owned(),
            r#"{"model":"m","Temperature":1,"x":{"Stream":1,"é":2}}"#.to_owned(),
        ] {
            parse(&json, Api::Chat);
        }
        for json in [
            r#"{"model":"m","Model":"n"}"#,
            r#"{"model":"m","MODEL":"n"}"#,
            r#"{"model":"m","\u004dodel":"n"}"#,
            r#"{"model":"m","Stream":true}"#,
            r#"{"model":"m","Stream_Options":{}}"#,
            r#"{"model":"m","Previous_Response_Id":"r"}"#,
            r#"{"model":"m","Background":true}"#,
            r#"{"model":"m","conversatioN":"c"}"#,
            // Go reads a long s as an s.
            r#"{"model":"m","ſtream":true}"#,
            r#"{"model":"m","é":1}"#,
            r#"{"model":"m","stream":true,"stream_options":{"Include_Usage":false}}"#,
            r#"{"model":"m","stream":true,"stream_options":{"include_uſage":false}}"#,
            &wide(1001),
            &wide(1001).replace("false", &format!("false,\"x\":[{}0]", "0,".repeat(2000))),
            &wide_options(1001),
            "",
            "[]",
            r#""model""#,
            r#"{"model":"m""#,
            r#"{"model":"m"} {}"#,
            r#""type":"image_generation_call""#,
            r#"{"model":"m","x":nul}"#,
            "{}",
            r#"{"model":null}"#,
            r#"{"model":["m"]}"#,
            r#"{"model":"m","stream":"true"}"#,
            r#"{"model":"m","stream":1}"#,
            r#"{"model":"m","stream":true,"stream_options":[]}"#,
            r#"{"model":"m","stream":true,"stream_options":{"include_usage":1}}"#,
            r#"{"model":"m","x":"unterminated"#,
            r#"{"model":"m","x":"unterminated\"#,
            private,
            &deep(128),
            &deep(1_000_000),
        ] {
            let result = Body::parse(json.as_bytes(), Api::Chat);
            let shown = json.get(..80).unwrap_or(json);
            assert!(
                matches!(result, Err(ApiError::InvalidRequest(_))),
                "{shown}"
            );
        }
        assert!(matches!(
            Body::parse(b"{\"model\":\"\xff\"}", Api::Chat),
            Err(ApiError::InvalidRequest(_))
        ));
    }

    #[test]
    fn fields_that_go_around_the_policy_are_refused() {
        let top = [
            ("models", "models"),
            ("Models", "models"),
            ("fallbacks", "fallbacks"),
            ("preset", "preset"),
            ("plugins", "plugins"),
            ("Plugins", "plugins"),
            ("lora", "lora"),
            (r"\u004cora", "lora"),
            ("lora_path", "lora_path"),
            ("LoRA_Path", "lora_path"),
            ("thread", "thread"),
            ("Thread", "thread"),
            ("request_id", "request_id"),
            ("Request_ID", "request_id"),
        ]
        .map(|(key, field)| (format!(r#""{key}":null"#), field));
        let nested = [
            r#""tools":[{"type":"advisor_20260301","name":"advisor","model":"n"}]"#,
            r#""tools":[{"type":"function"},{"type":"image_generation","model":"n"}]"#,
            r#""tools":[{"type":"image_generation","svg":{"model":"n"}}]"#,
            r#""messages":[{"role":"system","content":[{"type":"tool_addition","tool":{"type":"tool_definition","definition":{"type":"advisor_20260301","model":"n"}}}]}]"#,
            r#""input":[{"type":"additional_tools","tools":[{"type":"image_generation","model":"n"}]}]"#,
            r#""input":[{"type":"tool_search_output","tools":[{"type":"image_generation","model":"n"}]}]"#,
            // However the key is written and wherever it is.
            r#""x":{"model":null}"#,
            r#""x":{"MODEL":"n","a":[{"b":{}}]}"#,
            r#""x":{"mode\u006c" : "n"}"#,
            r#""x":{"model":"n","model":"m"}"#,
            r#""x":[[{"model":"n","type":"t"}]]"#,
            // Nothing but the exact name makes a value free, and only up to its end.
            r#""x":{"Parameters":{"model":"n"}}"#,
            r#""x":{"parameters":{},"y":{"model":"n"}}"#,
            r#""x":{"parameters":1,"y":{"model":"n"}}"#,
            r#""x":{"schema":[{}],"model":"n"}"#,
            r#""metadata":{"a":{}},"x":{"model":"n"}"#,
            r#""x":{"input":[{"model":"n"}]}"#,
            r#""x":{"Input":{"model":"n"}}"#,
            r#""moderation":{"model":"n"}"#,
            r#""input":{"model":"n"}"#,
            // Not, or not surely, the record of a past call.
            r#""input":[{"type":"image_generation_call","model":"n","type":"image_generation"}]"#,
            r#""input":[{"type":"image_generation","model":"n","type":"image_generation_call"}]"#,
            r#""input":[{"type":"image_generation_call","model":"n","Type":"image_generation_call"}]"#,
            r#""input":[{"type":"Image_Generation_Call","model":"n"}]"#,
            r#""input":[{"type":["image_generation_call"],"model":"n"}]"#,
            r#""input":[{"type":"t","id":"image_generation_call","model":"n"}]"#,
            r#""input":[{"type":"t","image_generation_call":1,"model":"n"}]"#,
            r#""input":[{"type":"image_generation_call","model":"n","x":{"model":"n"}}]"#,
            r#""x":{"a\\":"b","model":"n"}"#,
            r#""x":"a\\","y":{"model":"n"}"#,
            r#""x":"\\\\\"model","y":{"model":"n"}"#,
            r#""input":[{"type":"image_generation_call"},{"model":"n"}]"#,
        ]
        .map(|rest| (rest.to_owned(), NESTED_MODEL));
        let openrouter = [
            r#""tools":[{"type":"openrouter:advisor","parameters":{"model":"n"}}]"#,
            r#""tools":[{"type":"function"},{"type":"openrouter:fusion"}]"#,
            r#""tools":[{"Type" : "OpenRouter:Advisor"}]"#,
            r#""tools":[{"ty\u0070e":"openrouter\u003aadvisor"}]"#,
            r#""tools":[{"type":"openrouter:advisor","type":"function"}]"#,
            r#""tools":[{"type":"function","type":"openrouter:advisor"}]"#,
            r#""x":{"y":[{"type":"openrouter:"}]}"#,
            r#""type":"openrouter:advisor""#,
        ]
        .map(|rest| (rest.to_owned(), OPENROUTER_TOOL));
        for (rest, field) in top.into_iter().chain(nested).chain(openrouter) {
            let json = format!(r#"{{"model":"m",{rest}}}"#);
            for api in Api::ALL {
                let result = Body::parse(json.as_bytes(), api);
                assert!(
                    matches!(result, Err(ApiError::UnsupportedParameter(name)) if name == field),
                    "{json}"
                );
            }
        }
    }

    #[test]
    fn data_no_provider_acts_on_is_forwarded() {
        // Written out, because the names are the contract.
        let free = [
            "parameters",
            "input_schema",
            "output_schema",
            "schema",
            "json_schema",
            "guided_json",
            "structured_outputs",
            "chat_template_kwargs",
            "input_examples",
            "arguments",
            "metadata",
            "client_metadata",
            "svg_usage",
        ]
        .map(|key| {
            let value =
                format!(r#""{key}":{{"model":"n","x":[{{"model":"n","type":"openrouter:"}}]}}"#);
            format!(r#"{value},"x":{{{value}}}"#)
        });
        for rest in [
            // The other names only count at the top level.
            r#""lora_scale":1,"x":{"models":["n"],"thread":1}"#,
            r#""tools":[{"type":"image_generation","svg":{"size":1}}]"#,
            r#""tools":[{"type":"function","function":{"name":"f","parameters":{"type":"object","properties":{"type":{},"model":{}}}}}]"#,
            r#""tools":[{"name":"f","input_schema":{"properties":{"type":{},"model":{}}}}]"#,
            r#""messages":[{"role":"assistant","content":[{"type":"tool_use","input":{"type":"t","model":"n","input":[{"model":"n"}]}}]}]"#,
            r#""text":{"format":{"type":"json_schema","schema":{"properties":{"type":{},"model":{}}}}}"#,
            r#""input":[{"type":"image_generation_call","id":"i","result":"QUJD","model":"n"}]"#,
            r#""input":[{"model":"n","action":{"type":"t"},"type" : "image_generation_call"}]"#,
            r#""input":[{"type":"image_generation_call","model":"n"},{"type":"image_generation_call","model":"n"},{"type":"t"}]"#,
            r#""input":[{"type":"image_generation_call","svg_usage":{"model":"n"},"model":"n"}]"#,
            // Not the start of a type.
            r#""tools":[{"type":"openrouter"},{"type":"x-openrouter:y","name":"openrouter:y"}]"#,
            // JSON in a string.
            r#""messages":[{"role":"tool","content":"{\"type\":\"t\",\"model\":\"n\"}"},{"role":"user","content":[{"type":"text","text":"\"model\":"}]}]"#,
            r#""x":"a\\\"model\":\"n\"""#,
            r#""x":"\\\\\"model\":\"n\"""#,
            r#""x":{"type":"model","y":["model","type"]}"#,
        ]
        .into_iter()
        .chain(free.iter().map(String::as_str))
        {
            parse(&format!(r#"{{"model":"m",{rest}}}"#), Api::Chat);
        }
    }

    #[test]
    fn skip_string_handles_escapes_eof_and_long_inputs() {
        for unterminated in [
            "",
            r#"""#,
            r#""\"#,
            r#"{"model":"m","x":"unterminated"#,
            r#"{"model":"m","x":"unterminated\"#,
            r#"{"model":"m","x":"\\"#,
        ] {
            assert!(scan(unterminated).is_ok(), "{unterminated}");
        }

        for offset in [0, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 96] {
            let pad = "a".repeat(offset);
            let utf8_pad = "é".repeat(offset);

            for prefix in [&pad, &utf8_pad] {
                // Escaped backslash closes the string before the nested model.
                let escaped_close =
                    format!(r#"{{"model":"m","x":"{prefix}\\","y":{{"model":"n"}}}}"#);
                assert!(
                    matches!(
                        Body::parse(escaped_close.as_bytes(), Api::Chat),
                        Err(ApiError::UnsupportedParameter(NESTED_MODEL))
                    ),
                    "offset {offset}: {escaped_close}"
                );

                // Escaped quote keeps the nested-looking payload inside the string.
                let escaped_quote = format!(r#"{{"model":"m","x":"{prefix}\\\"model\":\"n\""}}"#);
                parse(&escaped_quote, Api::Chat);

                // Unterminated long string ending in a single trailing backslash.
                let eof_backslash = format!(r#"{{"model":"m","x":"{prefix}\"#);
                assert!(scan(&eof_backslash).is_ok(), "offset {offset}");
            }
        }
    }
}
