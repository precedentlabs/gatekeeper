//! The request body, validated in one iterative RFC 8259 pass without building nested values.
//!
//! Duplicate-free bodies with plain decided keys are forwarded directly (returning the received
//! bytes unchanged when neither `model` nor `stream_options.include_usage` changes, or splicing
//! only those edits). Bodies with duplicate keys or escaped decided keys fall back to
//! deduplicated `IndexMap` re-serialisation, so a second `model` key can never pass the access
//! check with another value than the one sent. Nested values keep their exact bytes, and a key
//! that the server behind the endpoint could read as another one is refused.
//!
//! A `model` further down is refused too, but not searched for in schemas, arguments and metadata:
//! they are the client's own data, in which no provider looks for a model to run.

use std::borrow::Cow;

use bytes::Bytes;
use foldhash::{HashSet, HashSetExt as _};
use indexmap::IndexMap;
use serde::{Deserialize as _, Serialize, Serializer, ser::SerializeMap as _};
use serde_json::value::RawValue;

use super::json::{Expect, Nesting, parse_number, parse_string, skip_literal, skip_ws};
use crate::{catalog::Api, error::ApiError};

/// About the nesting `serde_json` itself accepts. It skips nested values without counting, but the
/// server behind the endpoint may parse them recursively.
const MAX_DEPTH: u32 = 128;
/// Far more than any API has. Each field costs memory many times its few bytes.
const MAX_FIELDS: u32 = 1000;
const INLINE_KEYS: usize = 16;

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
/// Estimated input tokens of an image, a file or a recording, beside [`MEDIA_BYTES_PER_TOKEN`].
const MEDIA_TOKENS: u64 = 2_000;
const MEDIA_BYTES_PER_TOKEN: u64 = 400;
/// Minimum payload length for unlabelled base64 under `data` or `file_data`.
const MIN_PLAIN_MEDIA_BYTES: usize = 64;
/// The longest beginning of a `data:` URL. Behind a longer one, text could pass for media.
const MAX_MEDIA_LABEL: usize = 128;
/// The `type` of an item that records which model made an image. Clients send it back.
const PAST_CALL: &str = r#""image_generation_call""#;
/// The parameter to blame when a nested object chooses a model.
const NESTED_MODEL: &str = "model inside a tool or item";
/// How the `type` of `OpenRouter`'s own tools starts. They run other models without naming them.
const OPENROUTER: &str = "openrouter:";
/// Private `serde_json` object key that `Value` (with `raw_value`) unpacks as embedded JSON.
const RAW_VALUE_MARKER: &str = "$serde_json::private::RawValue";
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

const APPEND_OPTIONS: &[u8] = br#","stream_options":{"include_usage":true}"#;
const REPLACE_OPTIONS: &[u8] = br#"{"include_usage":true}"#;
const INSERT_INCLUDE: &[u8] = br#","include_usage":true"#;

const NOT_AN_OBJECT: ApiError =
    ApiError::InvalidRequest("The request body is not a valid JSON object.");
const BAD_NAME: ApiError = ApiError::InvalidRequest(
    "A field name is not ASCII or differs from a known field only in case.",
);
const TOO_MANY_FIELDS: ApiError = ApiError::InvalidRequest("The request body has too many fields.");
const TOO_DEEP: ApiError = ApiError::InvalidRequest("The request body is nested too deeply.");
const INVALID_MODEL: ApiError =
    ApiError::InvalidRequest("The field model is missing or not a string.");
const INVALID_STREAM: ApiError =
    ApiError::InvalidRequest("The field stream must be true or false.");
const INVALID_OPTIONS: ApiError =
    ApiError::InvalidRequest("The field stream_options is not valid.");

type Fields<'a> = IndexMap<String, &'a RawValue>;

/// Top-level fields callers inspect after [`Body::parse`].
#[derive(Clone, Copy)]
pub enum Field {
    PromptCacheKey,
    System,
    Instructions,
    Messages,
    Input,
    Background,
    Conversation,
    PreviousResponseId,
}

impl Field {
    const ALL: [Self; 8] = [
        Self::PromptCacheKey,
        Self::System,
        Self::Instructions,
        Self::Messages,
        Self::Input,
        Self::Background,
        Self::Conversation,
        Self::PreviousResponseId,
    ];
    const COUNT: usize = Self::ALL.len();

    const fn index(self) -> usize {
        self as usize
    }

    const fn is_decided(self) -> bool {
        matches!(
            self,
            Self::Background | Self::Conversation | Self::PreviousResponseId
        )
    }

    const fn name(self) -> &'static str {
        match self {
            Self::PromptCacheKey => "prompt_cache_key",
            Self::System => "system",
            Self::Instructions => "instructions",
            Self::Messages => "messages",
            Self::Input => "input",
            Self::Background => "background",
            Self::Conversation => "conversation",
            Self::PreviousResponseId => "previous_response_id",
        }
    }

    fn from_name(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|field| field.name() == name)
    }
}

/// A request body that borrows its values from the received bytes.
pub struct Body<'a> {
    repr: Repr<'a>,
    model: Cow<'a, str>,
    stream: bool,
    hides_usage: bool,
    input_tokens: u64,
}

enum Repr<'a> {
    Raw {
        raw: &'a Bytes,
        fields: [Option<&'a str>; Field::COUNT],
        model_span: (usize, usize),
        stream_patch: Option<Edit>,
    },
    Deduplicated {
        fields: Fields<'a>,
        /// Replaces the client's `stream_options`, which do not ask for usage or need deduping.
        stream_options: Option<Fields<'a>>,
    },
}

impl<'a> Body<'a> {
    pub fn parse(body: &'a Bytes, api: Api) -> Result<Self, ApiError> {
        let json = std::str::from_utf8(body).map_err(|_| NOT_AN_OBJECT)?;
        let mut parser = Parser::new(json);
        parser.run()?;
        if parser.first_bad_name {
            return Err(BAD_NAME);
        }
        if let Some(field) = parser.first_refused {
            return Err(ApiError::UnsupportedParameter(field));
        }
        let check_options = matches!(api, Api::Chat | Api::Completions);
        if parser.needs_dedup {
            return parse_deduplicated(&parser, check_options);
        }

        let (m_start, m_end, model_escaped) = parser.model.ok_or(INVALID_MODEL)?;
        let model_raw = json.get(m_start..m_end).ok_or(INVALID_MODEL)?;
        let model = decode_strict_key(model_raw, model_escaped, INVALID_MODEL)?;
        let stream = is_true(parser.stream).ok_or(INVALID_STREAM)?;
        let stream_patch = if stream && check_options {
            match parser.options.resolve(json, parser.root_close)? {
                OptionsOutcome::Deduplicate => return parse_deduplicated(&parser, check_options),
                OptionsOutcome::Patch(patch) => patch,
            }
        } else {
            None
        };
        let hides_usage = stream_patch.is_some();
        let input_tokens = parser.input_tokens();
        Ok(Self {
            repr: Repr::Raw {
                raw: body,
                fields: parser.fields,
                model_span: (m_start, m_end),
                stream_patch,
            },
            model,
            stream,
            hides_usage,
            input_tokens,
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
        self.hides_usage
    }

    /// An estimate, for when the endpoint reports none: 4 bytes of text per token, and
    /// [`MEDIA_TOKENS`] and more for each string that is media.
    pub const fn input_tokens(&self) -> u64 {
        self.input_tokens
    }

    /// The client's raw JSON value of a top-level field.
    pub fn get(&self, field: Field) -> Option<&'a str> {
        match &self.repr {
            Repr::Raw { fields, .. } => fields.get(field.index()).copied().flatten(),
            Repr::Deduplicated { fields, .. } => fields.get(field.name()).map(|value| value.get()),
        }
    }

    /// Whether [`Self::render`] returns the received bytes unmodified.
    pub fn is_unchanged(&self, upstream_name: &str) -> bool {
        matches!(
            &self.repr,
            Repr::Raw {
                stream_patch: None,
                ..
            } if matches!(&self.model, Cow::Borrowed(model) if *model == upstream_name)
        )
    }

    /// The body for an endpoint that knows the model as `upstream_name`.
    pub fn render(&self, upstream_name: &str) -> Result<Bytes, ApiError> {
        match &self.repr {
            Repr::Raw {
                raw,
                model_span: (m_start, m_end),
                stream_patch,
                ..
            } => {
                // `decode_strict_key` returns `Cow::Owned` iff the received `model` had escapes.
                let model_edit = (matches!(&self.model, Cow::Owned(_))
                    || self.model != upstream_name)
                    .then_some(Edit::Model(*m_start, *m_end));
                let edits = match (model_edit, *stream_patch) {
                    (None, None) => return Ok(Bytes::clone(raw)),
                    (Some(a), None) | (None, Some(a)) => [Some(a), None],
                    (Some(a), Some(b)) if a.start() <= b.start() => [Some(a), Some(b)],
                    (Some(a), Some(b)) => [Some(b), Some(a)],
                };
                splice_raw(raw, upstream_name, &edits)
            }
            Repr::Deduplicated {
                fields,
                stream_options,
            } => render_deduplicated(fields, stream_options.as_ref(), upstream_name),
        }
    }
}

/// Cold fallback for bodies with duplicate keys or escaped decided keys.
fn parse_deduplicated<'a>(parser: &Parser<'a>, check_options: bool) -> Result<Body<'a>, ApiError> {
    let mut fields: Fields<'a> = serde_json::from_str(parser.json).map_err(|_| NOT_AN_OBJECT)?;
    let model = fields
        .get(MODEL)
        .and_then(|model| serde_json::from_str::<String>(model.get()).ok())
        .ok_or(INVALID_MODEL)?;
    let stream = is_true(fields.get(STREAM).map(|value| value.get())).ok_or(INVALID_STREAM)?;
    let (stream_options, hides_usage) = if stream && check_options {
        parser.options.check_errors()?;
        // Keeps its place if the client sent it.
        let options = *fields
            .entry(STREAM_OPTIONS.to_owned())
            .or_insert(RawValue::NULL);
        with_usage(options, parser.options.needs_dedup)?
    } else {
        (None, false)
    };
    Ok(Body {
        repr: Repr::Deduplicated {
            fields,
            stream_options,
        },
        model: Cow::Owned(model),
        stream,
        hides_usage,
        input_tokens: parser.input_tokens(),
    })
}

#[derive(Clone, Copy)]
enum Edit {
    Model(usize, usize),
    Insert(usize, &'static [u8]),
    Replace(usize, usize, &'static [u8]),
}

impl Edit {
    const fn start(self) -> usize {
        match self {
            Self::Model(start, _) | Self::Replace(start, _, _) => start,
            Self::Insert(at, _) => at,
        }
    }

    const fn end(self) -> usize {
        match self {
            Self::Model(_, end) | Self::Replace(_, end, _) => end,
            Self::Insert(at, _) => at,
        }
    }

    fn delta(self, upstream_name: &str) -> isize {
        let added = match self {
            Self::Model(..) => upstream_name.len().saturating_add(2),
            Self::Insert(_, bytes) | Self::Replace(_, _, bytes) => bytes.len(),
        };
        let removed = self.end().saturating_sub(self.start());
        isize::try_from(added).unwrap_or(isize::MAX)
            - isize::try_from(removed).unwrap_or(isize::MAX)
    }
}

fn splice_raw(
    raw: &[u8],
    upstream_name: &str,
    edits: &[Option<Edit>; 2],
) -> Result<Bytes, ApiError> {
    let mut cap = raw.len();
    for edit in edits.iter().flatten() {
        let delta = edit.delta(upstream_name);
        cap = cap.saturating_add_signed(delta);
    }
    let mut out = Vec::with_capacity(cap);
    let mut cursor = 0;
    for edit in edits.iter().flatten() {
        let prefix = raw
            .get(cursor..edit.start())
            .ok_or_else(|| anyhow::anyhow!("invalid body splice"))?;
        out.extend_from_slice(prefix);
        match *edit {
            Edit::Model(..) => write_json_string(&mut out, upstream_name)?,
            Edit::Insert(_, bytes) | Edit::Replace(_, _, bytes) => out.extend_from_slice(bytes),
        }
        cursor = edit.end();
    }
    let tail = raw
        .get(cursor..)
        .ok_or_else(|| anyhow::anyhow!("invalid body splice"))?;
    out.extend_from_slice(tail);
    Ok(out.into())
}

fn write_json_string(out: &mut Vec<u8>, value: &str) -> Result<(), ApiError> {
    if value
        .bytes()
        .any(|byte| byte < 0x20 || byte == b'"' || byte == b'\\')
    {
        serde_json::to_writer(out, value).map_err(anyhow::Error::from)?;
    } else {
        out.push(b'"');
        out.extend_from_slice(value.as_bytes());
        out.push(b'"');
    }
    Ok(())
}

fn render_deduplicated(
    fields: &Fields<'_>,
    stream_options: Option<&Fields<'_>>,
    upstream_name: &str,
) -> Result<Bytes, ApiError> {
    const ADDED: usize = r#","stream_options":{"include_usage":true}"#.len();
    let values: usize = fields
        .iter()
        .map(|(name, value)| name.len() + value.get().len() + r#""":,"#.len())
        .sum();
    let mut json = Vec::with_capacity(values + upstream_name.len() + ADDED);
    let body = Rendered {
        fields,
        stream_options,
        upstream_name,
    };
    serde_json::to_writer(&mut json, &body).map_err(anyhow::Error::from)?;
    Ok(json.into())
}

struct Rendered<'a> {
    fields: &'a Fields<'a>,
    stream_options: Option<&'a Fields<'a>>,
    upstream_name: &'a str,
}

impl Serialize for Rendered<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.fields.len()))?;
        for (name, value) in self.fields {
            match (name.as_str(), self.stream_options) {
                (MODEL, _) => map.serialize_entry(name, self.upstream_name)?,
                (STREAM_OPTIONS, Some(options)) => map.serialize_entry(name, options)?,
                _ => map.serialize_entry(name, value)?,
            }
        }
        map.end()
    }
}

/// `options` with usage switched on (or deduplicated if duplicate/escaped keys were present),
/// paired with whether the stream will carry a usage event the client did not ask for.
fn with_usage(
    options: &RawValue,
    needs_rewrite: bool,
) -> Result<(Option<Fields<'_>>, bool), ApiError> {
    let mut options = Option::<Fields<'_>>::deserialize(options)
        .map_err(|_| INVALID_OPTIONS)?
        .unwrap_or_default();
    if is_true(options.get(INCLUDE_USAGE).map(|value| value.get())).ok_or(INVALID_OPTIONS)? {
        return Ok((needs_rewrite.then_some(options), false));
    }
    options.insert(INCLUDE_USAGE.to_owned(), RawValue::TRUE);
    Ok((Some(options), true))
}

#[derive(Default, Clone, Copy, PartialEq, Eq)]
enum OptionsKind {
    #[default]
    None,
    Null,
    Object,
    Other,
}

enum OptionsOutcome {
    Patch(Option<Edit>),
    Deduplicate,
}

/// Summary of the last top-level `stream_options` value, collected during [`Parser::run`].
#[derive(Default)]
struct OptionsState<'a> {
    seen: SeenKeys<'a>,
    count: u32,
    kind: OptionsKind,
    span: Option<(usize, usize)>,
    val_start: usize,
    pending_include_usage: bool,
    too_many: bool,
    invalid: bool,
    bad_name: bool,
    needs_dedup: bool,
    include_usage: Option<(usize, usize)>,
    last_end: Option<usize>,
}

impl OptionsState<'_> {
    fn reset(&mut self) {
        *self = Self::default();
    }

    const fn record_open(&mut self, byte: u8) {
        self.kind = if byte == b'{' {
            OptionsKind::Object
        } else {
            OptionsKind::Other
        };
    }

    fn record_span(&mut self, start: usize, end: usize, raw: Option<&str>) {
        self.span = Some((start, end));
        if self.kind == OptionsKind::None {
            self.kind = if raw == Some("null") {
                OptionsKind::Null
            } else {
                OptionsKind::Other
            };
        }
    }

    const fn record_value(&mut self, start: usize, end: usize) {
        if self.pending_include_usage {
            self.include_usage = Some((start, end));
            self.pending_include_usage = false;
        }
        self.last_end = Some(end);
    }

    const fn check_errors(&self) -> Result<(), ApiError> {
        if self.too_many {
            return Err(TOO_MANY_FIELDS);
        }
        if self.invalid {
            return Err(INVALID_OPTIONS);
        }
        if self.bad_name {
            return Err(BAD_NAME);
        }
        Ok(())
    }

    fn resolve(&self, json: &str, root_close: usize) -> Result<OptionsOutcome, ApiError> {
        let Some((s_start, s_end)) = self.span else {
            return Ok(OptionsOutcome::Patch(Some(Edit::Insert(
                root_close,
                APPEND_OPTIONS,
            ))));
        };
        if self.kind == OptionsKind::Null {
            return Ok(OptionsOutcome::Patch(Some(Edit::Replace(
                s_start,
                s_end,
                REPLACE_OPTIONS,
            ))));
        }
        if self.kind != OptionsKind::Object {
            return Err(INVALID_OPTIONS);
        }
        self.check_errors()?;
        if self.needs_dedup {
            return Ok(OptionsOutcome::Deduplicate);
        }
        let Some(last_end) = self.last_end else {
            return Ok(OptionsOutcome::Patch(Some(Edit::Replace(
                s_start,
                s_end,
                REPLACE_OPTIONS,
            ))));
        };
        let Some((v_start, v_end)) = self.include_usage else {
            return Ok(OptionsOutcome::Patch(Some(Edit::Insert(
                last_end,
                INSERT_INCLUDE,
            ))));
        };
        match is_true(json.get(v_start..v_end)) {
            Some(true) => Ok(OptionsOutcome::Patch(None)),
            Some(false) => Ok(OptionsOutcome::Patch(Some(Edit::Replace(
                v_start, v_end, b"true",
            )))),
            None => Err(INVALID_OPTIONS),
        }
    }
}

/// Single-pass iterative RFC 8259 validator and top-level extractor.
///
/// Refuses objects nested past [`MAX_DEPTH`], with more than [`MAX_FIELDS`] top-level fields, or
/// naming a second model (except in [`FREE_FORM`] values and a past `image_generation_call`) or an
/// `OpenRouter` server tool.
struct Parser<'a> {
    json: &'a str,
    bytes: &'a [u8],
    pos: usize,
    nesting: Nesting,
    /// The level that a value being passed over is in.
    free_in: Option<u32>,
    objects: OpenObjects,
    top_fields: u32,
    seen: SeenKeys<'a>,
    fields: [Option<&'a str>; Field::COUNT],
    model: Option<(usize, usize, bool)>,
    stream: Option<&'a str>,
    options: OptionsState<'a>,
    pending_top: TopKey,
    top_value_start: usize,
    pending_value: Value,
    first_bad_name: bool,
    first_refused: Option<&'static str>,
    needs_dedup: bool,
    root_close: usize,
    /// The strings that are media, and their bytes.
    media: u64,
    media_bytes: u64,
}

#[derive(Clone, Copy)]
enum TopKey {
    None,
    Model,
    Stream,
    StreamOptions,
    Field(Field),
}

impl<'a> Parser<'a> {
    fn new(json: &'a str) -> Self {
        Self {
            json,
            bytes: json.as_bytes(),
            pos: 0,
            nesting: Nesting::default(),
            free_in: None,
            objects: OpenObjects::default(),
            top_fields: 0,
            seen: SeenKeys::default(),
            fields: [None; Field::COUNT],
            model: None,
            stream: None,
            options: OptionsState::default(),
            pending_top: TopKey::None,
            top_value_start: 0,
            pending_value: Value::Searched,
            first_bad_name: false,
            first_refused: None,
            needs_dedup: false,
            root_close: 0,
            media: 0,
            media_bytes: 0,
        }
    }

    const fn input_tokens(&self) -> u64 {
        let text = (self.bytes.len() as u64).saturating_sub(self.media_bytes);
        let media = self.media.saturating_mul(MEDIA_TOKENS)
            + self.media_bytes.div_ceil(MEDIA_BYTES_PER_TOKEN);
        text.div_ceil(4) + media
    }

    const fn in_stream_options_object(&self) -> bool {
        self.nesting.depth() == 2
            && matches!(self.pending_top, TopKey::StreamOptions)
            && matches!(self.options.kind, OptionsKind::Object)
    }

    fn run(&mut self) -> Result<(), ApiError> {
        skip_ws(self.bytes, &mut self.pos);
        if self.bytes.get(self.pos) != Some(&b'{') {
            return Err(NOT_AN_OBJECT);
        }
        let start = self.pos;
        self.pos += 1;
        let mut expect = self.open_container(b'{', start)?;
        while self.nesting.depth() > 0 {
            skip_ws(self.bytes, &mut self.pos);
            let Some(&byte) = self.bytes.get(self.pos) else {
                return Err(NOT_AN_OBJECT);
            };
            expect = match expect {
                Expect::ObjectKeyOrEnd if byte == b'}' => self.step_close(byte)?,
                Expect::ObjectKeyOrEnd | Expect::ObjectKey if byte == b'"' => {
                    self.parse_key()?;
                    Expect::Value
                }
                Expect::ArrayValueOrEnd if byte == b']' => self.step_close(byte)?,
                Expect::ArrayValueOrEnd | Expect::Value => self.parse_value()?,
                Expect::CommaOrEnd if byte == b',' => self.step_comma(),
                Expect::CommaOrEnd if matches!(byte, b'}' | b']') => self.step_close(byte)?,
                _ => return Err(NOT_AN_OBJECT),
            };
        }
        skip_ws(self.bytes, &mut self.pos);
        if self.pos != self.bytes.len() {
            return Err(NOT_AN_OBJECT);
        }
        Ok(())
    }

    const fn step_comma(&mut self) -> Expect {
        self.pos += 1;
        self.nesting.comma()
    }

    fn parse_key(&mut self) -> Result<(), ApiError> {
        let depth = self.nesting.depth();
        if depth == 1 {
            if self.top_fields == MAX_FIELDS {
                return Err(TOO_MANY_FIELDS);
            }
            self.top_fields += 1;
        }
        let ((start, end), has_escape) =
            parse_string(self.bytes, &mut self.pos).ok_or(NOT_AN_OBJECT)?;
        skip_ws(self.bytes, &mut self.pos);
        if self.bytes.get(self.pos) != Some(&b':') {
            return Err(NOT_AN_OBJECT);
        }
        self.pos += 1;
        let raw = self.json.get(start..end).ok_or(NOT_AN_OBJECT)?;
        if depth == 1 {
            self.handle_top_key(raw, has_escape)?;
        } else if self.in_stream_options_object() {
            self.handle_options_key(raw, has_escape)?;
        } else if self.free_in.is_none() {
            let key = unescaped(raw, has_escape)?;
            if key == RAW_VALUE_MARKER {
                return Err(NOT_AN_OBJECT);
            }
            self.pending_value = self.objects.add_key(&key, depth);
        } else if raw.len() >= RAW_VALUE_MARKER.len() + 2
            && matches!(raw.as_bytes().get(1), Some(b'$' | b'\\'))
            && unescaped(raw, has_escape)? == RAW_VALUE_MARKER
        {
            return Err(NOT_AN_OBJECT);
        }
        Ok(())
    }

    fn handle_top_key(&mut self, raw: &'a str, has_escape: bool) -> Result<(), ApiError> {
        let key = decode_strict_key(raw, has_escape, NOT_AN_OBJECT)?;
        if key == RAW_VALUE_MARKER {
            return Err(NOT_AN_OBJECT);
        }
        if is_misread(&key, &DECIDED) {
            self.first_bad_name = true;
        }
        if self.first_refused.is_none() {
            self.first_refused = refused_name(&key);
        }
        self.pending_value = self.objects.add_key(&key, 1);
        self.pending_top = match key.as_ref() {
            MODEL => {
                self.needs_dedup |= has_escape;
                TopKey::Model
            }
            STREAM => {
                self.needs_dedup |= has_escape;
                TopKey::Stream
            }
            STREAM_OPTIONS => {
                self.needs_dedup |= has_escape;
                self.options.reset();
                TopKey::StreamOptions
            }
            name => match Field::from_name(name) {
                Some(field) => {
                    if field.is_decided() {
                        self.needs_dedup |= has_escape;
                    }
                    TopKey::Field(field)
                }
                None => TopKey::None,
            },
        };
        if !self.needs_dedup && !self.seen.insert(key) {
            self.needs_dedup = true;
        }
        Ok(())
    }

    fn handle_options_key(&mut self, raw: &'a str, has_escape: bool) -> Result<(), ApiError> {
        self.options.pending_include_usage = false;
        if self.options.count == MAX_FIELDS {
            self.options.too_many = true;
        } else {
            self.options.count += 1;
        }
        let Ok(key) = decode_strict_key(raw, has_escape, INVALID_OPTIONS) else {
            self.options.invalid = true;
            self.pending_value = Value::Searched;
            return Ok(());
        };
        if key == RAW_VALUE_MARKER {
            return Err(NOT_AN_OBJECT);
        }
        self.pending_value = self.objects.add_key(&key, 2);
        if is_misread(&key, &[INCLUDE_USAGE]) {
            self.options.bad_name = true;
        }
        if key == INCLUDE_USAGE {
            self.options.needs_dedup |= has_escape;
            self.options.pending_include_usage = true;
        }
        if !self.options.too_many && !self.options.needs_dedup && !self.options.seen.insert(key) {
            self.options.needs_dedup = true;
        }
        Ok(())
    }

    fn parse_value(&mut self) -> Result<Expect, ApiError> {
        let start = self.pos;
        match self.bytes.get(start) {
            Some(b'"') => {
                let ((from, to), has_escape) =
                    parse_string(self.bytes, &mut self.pos).ok_or(NOT_AN_OBJECT)?;
                let pending = std::mem::replace(&mut self.pending_value, Value::Searched);
                let raw = self.json.get(from..to).ok_or(NOT_AN_OBJECT)?;
                match pending {
                    Value::Type { unique } => self.objects.add_type(raw, has_escape, unique)?,
                    Value::Media { is_plain } if is_media(raw, is_plain, has_escape) => {
                        self.media += 1;
                        self.media_bytes += raw.len() as u64;
                    }
                    _ => {}
                }
                self.record_primitive_value(from, to, has_escape);
                Ok(Expect::CommaOrEnd)
            }
            Some(&byte @ (b'{' | b'[')) => {
                self.pos += 1;
                self.open_container(byte, start)
            }
            Some(b'-' | b'0'..=b'9') => {
                self.pending_value = Value::Searched;
                parse_number(self.bytes, &mut self.pos).ok_or(NOT_AN_OBJECT)?;
                self.record_primitive_value(start, self.pos, false);
                Ok(Expect::CommaOrEnd)
            }
            Some(b't') => self.parse_literal(b"true", start),
            Some(b'f') => self.parse_literal(b"false", start),
            Some(b'n') => self.parse_literal(b"null", start),
            _ => Err(NOT_AN_OBJECT),
        }
    }

    fn parse_literal(&mut self, literal: &[u8], start: usize) -> Result<Expect, ApiError> {
        skip_literal(self.bytes, &mut self.pos, literal).ok_or(NOT_AN_OBJECT)?;
        self.pending_value = Value::Searched;
        self.record_primitive_value(start, self.pos, false);
        Ok(Expect::CommaOrEnd)
    }

    fn record_primitive_value(&mut self, start: usize, end: usize, escaped: bool) {
        if self.nesting.depth() == 1 {
            self.record_top_value(start, end, escaped);
        } else if self.in_stream_options_object() {
            self.options.record_value(start, end);
        }
    }

    const fn open_container(&mut self, byte: u8, start: usize) -> Result<Expect, ApiError> {
        let pending = std::mem::replace(&mut self.pending_value, Value::Searched);
        let depth = self.nesting.depth();
        let Some(expect) = self.nesting.open(byte == b'{', MAX_DEPTH) else {
            return Err(TOO_DEEP);
        };
        if depth == 1 {
            self.top_value_start = start;
            if matches!(self.pending_top, TopKey::StreamOptions) {
                self.options.record_open(byte);
            }
        } else if depth == 2
            && matches!(self.pending_top, TopKey::StreamOptions)
            && matches!(self.options.kind, OptionsKind::Object)
        {
            self.options.val_start = start;
        }
        self.objects.open(depth);
        if matches!(pending, Value::Free) || matches!(pending, Value::Input) && byte == b'{' {
            self.free_in = Some(depth);
        }
        Ok(expect)
    }

    fn step_close(&mut self, byte: u8) -> Result<Expect, ApiError> {
        self.pos += 1;
        let expect = self.nesting.close(byte == b'}').ok_or(NOT_AN_OBJECT)?;
        let depth = self.nesting.depth();
        if self.objects.has_model & !self.objects.is_past_call & (1u128 << depth) != 0 {
            return Err(ApiError::UnsupportedParameter(NESTED_MODEL));
        }
        self.free_in = self.free_in.filter(|&level| level != depth);
        if depth == 2 && self.in_stream_options_object() {
            self.options.record_value(self.options.val_start, self.pos);
        } else if depth == 1 {
            self.record_top_value(self.top_value_start, self.pos, false);
        } else if depth == 0 {
            self.root_close = self.pos - 1;
        }
        Ok(expect)
    }

    fn record_top_value(&mut self, start: usize, end: usize, escaped: bool) {
        match std::mem::replace(&mut self.pending_top, TopKey::None) {
            TopKey::None => {}
            TopKey::Model => self.model = Some((start, end, escaped)),
            TopKey::Stream => self.stream = self.json.get(start..end),
            TopKey::StreamOptions => {
                self.options
                    .record_span(start, end, self.json.get(start..end));
            }
            TopKey::Field(field) => {
                if let Some(slot) = self.fields.get_mut(field.index()) {
                    *slot = self.json.get(start..end);
                }
            }
        }
    }
}

/// Duplicate-key tracker avoiding heap allocation for up to [`INLINE_KEYS`] plain keys.
struct SeenKeys<'a> {
    inline: [&'a str; INLINE_KEYS],
    len: usize,
    spilled: Option<HashSet<Cow<'a, str>>>,
}

impl Default for SeenKeys<'_> {
    fn default() -> Self {
        Self {
            inline: [""; INLINE_KEYS],
            len: 0,
            spilled: None,
        }
    }
}

impl<'a> SeenKeys<'a> {
    /// Returns `true` if `key` was not already present.
    fn insert(&mut self, key: Cow<'a, str>) -> bool {
        if let Some(set) = &mut self.spilled {
            return set.insert(key);
        }
        if let Cow::Borrowed(borrowed) = &key
            && self.len < INLINE_KEYS
        {
            let Some(existing) = self.inline.get(..self.len) else {
                return false;
            };
            if existing.contains(borrowed) {
                return false;
            }
            if let Some(slot) = self.inline.get_mut(self.len) {
                *slot = borrowed;
                self.len += 1;
            }
            return true;
        }
        let mut set = HashSet::with_capacity((self.len + 1).max(INLINE_KEYS * 2));
        if let Some(existing) = self.inline.get(..self.len) {
            set.extend(existing.iter().copied().map(Cow::Borrowed));
        }
        let is_new = set.insert(key);
        self.spilled = Some(set);
        is_new
    }
}

/// What [`Parser`] has to know about the value of the last key.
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
    /// Media if it [`is_media`]; with `is_plain` also without a label.
    Media {
        is_plain: bool,
    },
}

/// What [`Parser`] knows about the objects it is in: one bit for each level.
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
        if depth > 1 && matches!(key, "data" | "file_data" | "url" | "image_url") {
            let is_plain = matches!(key, "data" | "file_data");
            return Value::Media { is_plain };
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
    fn add_type(&mut self, string: &str, has_escape: bool, unique: u128) -> Result<(), ApiError> {
        let name = unescaped(string, has_escape)?;
        let start = name.get(..OPENROUTER.len());
        if start.is_some_and(|start| start.eq_ignore_ascii_case(OPENROUTER)) {
            return Err(ApiError::UnsupportedParameter(OPENROUTER_TOOL));
        }
        if !has_escape && string == PAST_CALL {
            self.is_past_call |= unique;
        }
        Ok(())
    }
}

/// Whether a string, still in quotes, is a base64 `data:` URL or, with `is_plain`, at least
/// [`MIN_PLAIN_MEDIA_BYTES`] decoded bytes of base64 alone. Looks at every byte: a prompt must
/// not pass for media.
fn is_media(string: &str, is_plain: bool, has_escape: bool) -> bool {
    let bytes = string.trim_matches('"').as_bytes();
    let (data, min_len) = if bytes
        .get(..5)
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(b"data:"))
        && let Some(comma) = bytes
            .get(..bytes.len().min(MAX_MEDIA_LABEL + 1))
            .and_then(|window| memchr::memchr(b',', window))
        && bytes.get(..comma).is_some_and(is_base64_label)
        && let Some(data) = bytes.get(comma + 1..)
    {
        (data, 1)
    } else if is_plain {
        (bytes, MIN_PLAIN_MEDIA_BYTES)
    } else {
        return false;
    };
    // Raw length is an O(1) upper bound on decoded length.
    data.len() >= min_len && is_base64(data, has_escape, min_len)
}

/// Caller verified `label.len() <= MAX_MEDIA_LABEL` and the `data:` prefix.
fn is_base64_label(label: &[u8]) -> bool {
    label.len() >= 12
        && label
            .get(label.len() - 7..)
            .is_some_and(|suffix| suffix.eq_ignore_ascii_case(b";base64"))
}

/// `bytes` is the inside of a JSON string, in which some encoders escape `/`, `+` and `=`.
/// Padding (`=` or `\u003d`) is allowed only as at most 2 trailing characters after data.
fn is_base64(bytes: &[u8], has_escape: bool, min_len: usize) -> bool {
    if !has_escape {
        let body = trim_padding(bytes);
        return bytes.len() - body.len() <= 2 && !body.is_empty() && has_only_data_letters(body);
    }
    let mut parts = bytes.split(|&byte| byte == b'\\');
    let Some(mut seg) = parts.next() else {
        return false;
    };
    let mut is_pad = false;
    let mut padding = 0;
    let mut decoded = 0;
    loop {
        let body = trim_padding(seg);
        let eqs = seg.len() - body.len();
        padding += eqs + usize::from(is_pad);
        if padding > 2 {
            return false;
        }
        let valid = if is_pad {
            body.is_empty()
        } else {
            has_only_data_letters(body)
        };
        if !valid {
            return false;
        }
        decoded += body.len() + eqs + usize::from(is_pad);
        let Some(escaped) = parts.next() else {
            return decoded > padding && decoded >= min_len;
        };
        let Some((next_pad, tail)) = parse_base64_escape(escaped) else {
            return false;
        };
        if !next_pad && padding > 0 {
            return false;
        }
        decoded += usize::from(!next_pad);
        is_pad = next_pad;
        seg = tail;
    }
}

/// Returns `(is_padding, tail)` for an escape segment after `\`.
fn parse_base64_escape(escaped: &[u8]) -> Option<(bool, &[u8])> {
    if let Some(tail) = escaped.strip_prefix(b"/") {
        return Some((false, tail));
    }
    let code = escaped.get(..5)?;
    let tail = escaped.get(5..)?;
    if code.eq_ignore_ascii_case(b"u002f") || code.eq_ignore_ascii_case(b"u002b") {
        Some((false, tail))
    } else if code.eq_ignore_ascii_case(b"u003d") {
        Some((true, tail))
    } else {
        None
    }
}

/// Strips up to 3 trailing `=` bytes, stopping early so long runs stay O(1).
fn trim_padding(mut bytes: &[u8]) -> &[u8] {
    for _ in 0..3 {
        let Some(rest) = bytes.strip_suffix(b"=") else {
            break;
        };
        bytes = rest;
    }
    bytes
}

fn has_only_data_letters(bytes: &[u8]) -> bool {
    bytes
        .chunks(64)
        .all(|chunk| chunk.iter().fold(true, |all, &byte| all & is_letter(byte)))
}

/// Of both base64 alphabets, excluding `=`. Written with few comparisons, because every byte of a
/// picture comes here: `/` and the digits are neighbours.
const fn is_letter(byte: u8) -> bool {
    (byte | 0x20).is_ascii_lowercase() | matches!(byte, b'/'..=b'9' | b'+' | b'-' | b'_')
}

/// Decodes a quoted JSON string strictly, rejecting lone surrogates when `has_escape` is true.
fn decode_strict_key(raw: &str, has_escape: bool, err: ApiError) -> Result<Cow<'_, str>, ApiError> {
    if has_escape {
        serde_json::from_str(raw).map(Cow::Owned).map_err(|_| err)
    } else {
        raw.strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .map(Cow::Borrowed)
            .ok_or(err)
    }
}

/// Strictly greater than every ASCII name matched by [`Parser::parse_key`] and [`OpenObjects`]:
/// [`RAW_VALUE_MARKER`] (30 bytes), `FREE_FORM` (max 20 bytes, `"chat_template_kwargs"`),
/// `"openrouter:"` (11 bytes), `"model"`, `"type"`, `"input"`, and the media fields.
const MAX_SCANNED_NAME: usize = 31;
const _: () = {
    assert!(RAW_VALUE_MARKER.len() < MAX_SCANNED_NAME);
    assert!(OPENROUTER.len() < MAX_SCANNED_NAME);
    assert!(MODEL.len() < MAX_SCANNED_NAME);
    assert!("type".len() < MAX_SCANNED_NAME);
    assert!("input".len() < MAX_SCANNED_NAME);
    assert!("data".len() < MAX_SCANNED_NAME);
    assert!("file_data".len() < MAX_SCANNED_NAME);
    assert!("url".len() < MAX_SCANNED_NAME);
    assert!("image_url".len() < MAX_SCANNED_NAME);
    let mut i = 0;
    while i < FREE_FORM.len() {
        assert!(FREE_FORM[i].len() < MAX_SCANNED_NAME);
        i += 1;
    }
};

/// The decoded prefix (at least [`MAX_SCANNED_NAME`] bytes when the decoded text is that long) of
/// an RFC 8259-validated string in quotes.
///
/// Every name matched by [`OpenObjects`] is ASCII and shorter than [`MAX_SCANNED_NAME`]. Each
/// UTF-16 surrogate escape (paired or lone) maps to `U+FFFD` (non-ASCII), so a surrogate escape
/// cannot collapse a forbidden `type` prefix to `""`, and decoding stops early so oversized
/// escaped keys allocate at most `MAX_SCANNED_NAME + 3` bytes.
fn unescaped(string: &str, has_escape: bool) -> Result<Cow<'_, str>, ApiError> {
    let inner = string
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .ok_or(NOT_AN_OBJECT)?;
    if has_escape {
        Ok(Cow::Owned(decode_name_prefix(inner)?))
    } else {
        Ok(Cow::Borrowed(inner))
    }
}

fn decode_name_prefix(inner: &str) -> Result<String, ApiError> {
    let mut out = String::with_capacity(inner.len().min(MAX_SCANNED_NAME + 3));
    let mut rest = inner;
    while !rest.is_empty() && out.len() < MAX_SCANNED_NAME {
        if let Some(after_slash) = rest.strip_prefix('\\') {
            let (ch, next) = decode_escape(after_slash)?;
            out.push(ch);
            rest = next;
            continue;
        }
        let remaining = MAX_SCANNED_NAME - out.len();
        let run_len = memchr::memchr(b'\\', rest.as_bytes()).unwrap_or(rest.len());
        let cut = rest.ceil_char_boundary(run_len.min(remaining));
        let prefix = rest.get(..cut).ok_or(NOT_AN_OBJECT)?;
        out.push_str(prefix);
        rest = rest.get(cut..).ok_or(NOT_AN_OBJECT)?;
    }
    Ok(out)
}

fn decode_escape(after_slash: &str) -> Result<(char, &str), ApiError> {
    let &esc = after_slash.as_bytes().first().ok_or(NOT_AN_OBJECT)?;
    let tail = after_slash.get(1..).ok_or(NOT_AN_OBJECT)?;
    let ch = match esc {
        b'"' => '"',
        b'\\' => '\\',
        b'/' => '/',
        b'b' => '\x08',
        b'f' => '\x0c',
        b'n' => '\n',
        b'r' => '\r',
        b't' => '\t',
        b'u' => {
            let hex = tail.get(..4).ok_or(NOT_AN_OBJECT)?;
            let code = u16::from_str_radix(hex, 16).map_err(|_| NOT_AN_OBJECT)?;
            let ch = char::from_u32(u32::from(code)).unwrap_or(char::REPLACEMENT_CHARACTER);
            return Ok((ch, tail.get(4..).ok_or(NOT_AN_OBJECT)?));
        }
        _ => return Err(NOT_AN_OBJECT),
    };
    Ok((ch, tail))
}

fn is_misread(name: &str, decided: &[&str]) -> bool {
    !name.is_ascii()
        || decided
            .iter()
            .any(|&field| name != field && name.eq_ignore_ascii_case(field))
}

fn refused_name(name: &str) -> Option<&'static str> {
    REFUSED
        .into_iter()
        .find(|refused| name.eq_ignore_ascii_case(refused))
}

/// A missing flag or `null` is false; `None` if the value is not a flag at all. An upstream could
/// read `"true"` as true, so guessing would lose the usage of that request.
fn is_true(flag: Option<&str>) -> Option<bool> {
    match flag {
        Some("true") => Some(true),
        Some("false" | "null") | None => Some(false),
        Some(_) => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_bytes(raw: &Bytes, api: Api) -> Body<'_> {
        Body::parse(raw, api).unwrap_or_else(|error| panic!("{raw:?}: {error}"))
    }

    fn rendered(json: &str, api: Api) -> String {
        let raw = Bytes::from(json.to_owned());
        let bytes = parse_bytes(&raw, api).render("up/stream").expect("renders");
        String::from_utf8(bytes.into()).expect("UTF-8")
    }

    fn numbered(count: usize) -> String {
        (0..count)
            .map(|n| format!(r#""{n}":1"#))
            .collect::<Vec<_>>()
            .join(",")
    }

    #[test]
    fn the_last_duplicate_decides_and_is_the_only_one_sent() {
        for json in [
            r#"{"model":"allowed","n":1,"model":"forbidden"}"#,
            r#"{"model":"allowed","n":1,"mod\u0065l":"forbidden"}"#,
        ] {
            let raw = Bytes::from_static(json.as_bytes());
            assert_eq!(parse_bytes(&raw, Api::Chat).model(), "forbidden", "{json}");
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
                format!(r#"{{ {nested} , "model" : "up/stream" }}"#),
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
            let raw = Bytes::from(format!(r#"{{"model":"m"{rest}}}"#));
            for api in [Api::Chat, Api::Completions] {
                let body = parse_bytes(&raw, api);
                assert_eq!(
                    String::from_utf8(body.render("up/stream").expect("renders").into())
                        .expect("UTF-8"),
                    sent,
                    "{raw:?}"
                );
                assert_eq!(body.hides_usage(), hides, "{raw:?}");
            }
        }
        for api in [Api::Responses, Api::Messages] {
            let raw = Bytes::from_static(br#"{"model":"m","stream":true}"#);
            let body = parse_bytes(&raw, api);
            assert_eq!(
                String::from_utf8(body.render("up/stream").expect("renders").into())
                    .expect("UTF-8"),
                kept(r#","stream":true"#),
                "{api:?}"
            );
            assert!(body.is_stream() && !body.hides_usage(), "{api:?}");
        }
    }

    #[test]
    fn broken_bodies_are_invalid_requests() {
        let deep = |levels: usize| {
            format!(
                r#"{{"model":"m","x":{}{}}}"#,
                "[".repeat(levels),
                "]".repeat(levels)
            )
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
            let raw = Bytes::from(json);
            parse_bytes(&raw, Api::Chat);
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
            &deep(128),
            &deep(1_000_000),
        ] {
            let raw = Bytes::from(json.to_owned());
            let result = Body::parse(&raw, Api::Chat);
            let shown = json.get(..80).unwrap_or(json);
            assert!(
                matches!(result, Err(ApiError::InvalidRequest(_))),
                "{shown}"
            );
        }
        assert!(matches!(
            Body::parse(&Bytes::from_static(b"{\"model\":\"\xff\"}"), Api::Chat),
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
            r#""nested":{"\uD800":"x","model":"other"}"#,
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
            r#""tools":[{"type":"openrouter:advisor\uD800"}]"#,
            r#""tools":[{"type":"open\u0072outer:web\uDC00"}]"#,
            r#""type":"openrouter:advisor""#,
        ]
        .map(|rest| (rest.to_owned(), OPENROUTER_TOOL));
        for (rest, field) in top.into_iter().chain(nested).chain(openrouter) {
            let raw = Bytes::from(format!(r#"{{"model":"m",{rest}}}"#));
            for api in Api::ALL {
                let result = Body::parse(&raw, api);
                assert!(
                    matches!(result, Err(ApiError::UnsupportedParameter(name)) if name == field),
                    "{raw:?}"
                );
            }
        }
    }

    /// `serde_json::Value` of a server with `raw_value` replaces such an object by the JSON in its
    /// string, which here is what the check refuses.
    #[test]
    fn what_serde_json_would_unpack_is_refused() {
        let ApiError::InvalidRequest(not_an_object) = NOT_AN_OBJECT else {
            panic!("NOT_AN_OBJECT must be InvalidRequest");
        };
        for body in [
            r#"{"model":"m","tools":[{"$serde_json::private::RawValue":"{\"type\":\"image_generation\",\"model\":\"n\"}"}]}"#,
            r#"{"model":"m","tools":[{"$serde_json::private::RawValue":"{\"type\":\"openrouter:advisor\"}"}]}"#,
            r#"{"model":"m","tools":[{"\u0024serde_json::private::R\u0061wValue":"{\"type\":\"image_generation\",\"model\":\"n\"}"}]}"#,
            r#"{"model":"m","tools":[{"type":"function","$serde_json::private::RawValue":"{\"type\":\"image_generation\",\"model\":\"n\"}"}]}"#,
            r#"{"model":"m","input":[{"type":"tool_search_output","tools":[{"$serde_json::private::RawValue":"{\"type\":\"image_generation\",\"model\":\"n\"}"}]}]}"#,
            r#"{"$serde_json::private::RawValue":"{\"model\":\"n\"}","model":"m"}"#,
            r#"{"\u0024serde_json::private::RawValue":"{\"model\":\"n\"}","model":"m"}"#,
            r#"{"model":"m","$serde_json::private::RawValue":"{\"model\":\"n\"}"}"#,
            r#"{"model":"a","model":"m","x":{"$serde_json::private::RawValue":"{\"model\":\"n\"}"}}"#,
            r#"{"model":"a","model":"m","x":{"\u0024serde_json::private::RawValue":"{\"model\":\"n\"}"}}"#,
            r#"{"model":"a","model":"m","$serde_json::private::RawValue":"{\"model\":\"n\"}"}"#,
            r#"{"model":"m","stream":true,"stream_options":{"$serde_json::private::RawValue":"{\"include_usage\":false}"}}"#,
            r#"{"model":"m","stream":true,"stream_options":{"\u0024serde_json::private::RawValue":"{\"include_usage\":false}"}}"#,
            r#"{"model":"m","stream":false,"stream_options":{"\u0024serde_json::private::RawValue":"{\"include_usage\":false}"}}"#,
            r#"{"model":"m","metadata":{"$serde_json::private::RawValue":"{\"model\":\"n\"}"}}"#,
            r#"{"model":"m","metadata":{"\u0024serde_json::private::R\u0061wValue":"{\"model\":\"n\"}"}}"#,
            r#"{"model":"m","x":{"a":1,"$serde_json::private::RawValue":"{\"model\":\"n\"}"}}"#,
            r#"{"model":"m","x":{"a":1,"\u0024serde_json::private::RawValue":"{\"model\":\"n\"}"}}"#,
            r#"{"model":"m","a":[{"b":[{"c":[{"d":{"$serde_json::private::RawValue":"1"}}]}]}]}"#,
            r#"{"model":"m","a":[{"b":[{"c":[{"d":{"$serde_json\u003A\u003aprivate::RawValue":"1"}}]}]}]}"#,
        ] {
            let raw = Bytes::from_static(body.as_bytes());
            for api in Api::ALL {
                assert!(
                    matches!(Body::parse(&raw, api), Err(ApiError::InvalidRequest(msg)) if msg == not_an_object),
                    "{raw:?}"
                );
            }
        }

        // A string value or a near-miss key is treated as ordinary JSON.
        for body in [
            r#"{"model":"m","x":"$serde_json::private::RawValue"}"#,
            r#"{"model":"m","x":["$serde_json::private::RawValue"]}"#,
            r#"{"model":"m","x":{"$serde_json::private::RawValueX":"1"}}"#,
            r#"{"model":"m","x":{"\u0024serde_json::private::RawValueX":"1"}}"#,
            r#"{"model":"m","x":{"$serde_json::private::RawValu":"1"}}"#,
            r#"{"model":"m","metadata":{"\u0024serde_json::private::RawValueX":"1"}}"#,
            r#"{"model":"m","metadata":{"hello\\world\\this\\is\\a\\long\\escaped\\key":"1"}}"#,
        ] {
            let raw = Bytes::from_static(body.as_bytes());
            for api in Api::ALL {
                parse_bytes(&raw, api);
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
            let raw = Bytes::from(format!(r#"{{"model":"m",{rest}}}"#));
            parse_bytes(&raw, Api::Chat);
        }
    }

    #[test]
    fn parse_string_handles_escapes_eof_and_long_inputs() {
        for unterminated in [r#"""#, r#""\"#, r#"{"model":"m","x":"\\"#] {
            let raw = Bytes::from_static(unterminated.as_bytes());
            assert!(
                matches!(
                    Body::parse(&raw, Api::Chat),
                    Err(ApiError::InvalidRequest(_))
                ),
                "{unterminated}"
            );
        }

        for offset in [0, 1, 15, 16, 17, 31, 32, 33, 63, 64, 65, 96] {
            let pad = "a".repeat(offset);
            let utf8_pad = "é".repeat(offset);

            for prefix in [&pad, &utf8_pad] {
                // Plain closing quote at chunk boundary.
                let plain = Bytes::from(format!(r#"{{"model":"m","x":"{prefix}"}}"#));
                parse_bytes(&plain, Api::Chat);

                // Escaped backslash closes the string before the nested model.
                let escaped_close = Bytes::from(format!(
                    r#"{{"model":"m","x":"{prefix}\\","y":{{"model":"n"}}}}"#
                ));
                assert!(
                    matches!(
                        Body::parse(&escaped_close, Api::Chat),
                        Err(ApiError::UnsupportedParameter(NESTED_MODEL))
                    ),
                    "offset {offset}: {escaped_close:?}"
                );

                // Escaped quote keeps the nested-looking payload inside the string.
                let escaped_quote = Bytes::from(format!(
                    r#"{{"model":"m","x":"{prefix}\\\"model\":\"n\""}}"#
                ));
                parse_bytes(&escaped_quote, Api::Chat);

                // Unterminated long string ending in a single trailing backslash.
                let eof_backslash = Bytes::from(format!(r#"{{"model":"m","x":"{prefix}\"#));
                assert!(
                    matches!(
                        Body::parse(&eof_backslash, Api::Chat),
                        Err(ApiError::InvalidRequest(_))
                    ),
                    "offset {offset}"
                );
            }
        }
        // Multi-byte UTF-8 (2-, 3-, and 4-byte) crossing 16- and 32-byte chunk boundaries.
        let utf8_value = format!(
            r#""{}é{}€{}😀""#,
            "a".repeat(15),
            "a".repeat(14),
            "a".repeat(13)
        );
        let utf8_cross = Bytes::from(format!(r#"{{"model":"m","system":{utf8_value}}}"#));
        let parsed = parse_bytes(&utf8_cross, Api::Chat);
        assert_eq!(parsed.get(Field::System), Some(utf8_value.as_str()));
    }

    #[test]
    fn unescaped_decodes_bounded_prefix_and_replaces_lone_surrogates() {
        let plain = unescaped(r#""plain""#, false).expect("plain");
        assert!(matches!(plain, Cow::Borrowed("plain")));
        assert!(matches!(
            unescaped("no-quotes", false),
            Err(ApiError::InvalidRequest(_))
        ));

        for (raw, expected) in [
            (r#""\"\\\/\b\f\n\r\t""#, "\"\\/\x08\x0c\n\r\t"),
            (r#""\u0065""#, "e"),
            (r#""\uD800""#, "\u{FFFD}"),
            (r#""\uDC00""#, "\u{FFFD}"),
            (r#""\uD800\n""#, "\u{FFFD}\n"),
            (r#""abc\uD800""#, "abc\u{FFFD}"),
            (r#""\u00e9\/é\ud800""#, "é/é\u{FFFD}"),
            (r#""\u0063hat_template_kwargs""#, "chat_template_kwargs"),
            (r#""\u0063hat_template_kwargsX""#, "chat_template_kwargsX"),
            (r#""\u0063hat_template_kwargs😀""#, "chat_template_kwargs😀"),
        ] {
            let decoded = unescaped(raw, true).expect("decodes");
            assert_eq!(decoded.as_ref(), expected, "{raw}");
        }

        // Exact 20-byte escaped FREE_FORM key matches; 21-byte prefix does not.
        parse_bytes(
            &Bytes::from_static(
                br#"{"model":"m","x":{"\u0063hat_template_kwargs":{"model":"n"}}}"#,
            ),
            Api::Chat,
        );
        let too_long_free = Bytes::from_static(
            br#"{"model":"m","x":{"\u0063hat_template_kwargsX":{"model":"n"}}}"#,
        );
        assert!(matches!(
            Body::parse(&too_long_free, Api::Chat),
            Err(ApiError::UnsupportedParameter(NESTED_MODEL))
        ));

        // Large escaped strings stop at the bounded prefix (<= MAX_SCANNED_NAME + 3 bytes).
        let huge = format!(r#""\u0061{}""#, "a".repeat(65_536));
        let decoded = unescaped(&huge, true).expect("decodes prefix");
        assert!(
            matches!(decoded, Cow::Owned(ref s) if (MAX_SCANNED_NAME..=MAX_SCANNED_NAME + 3).contains(&s.len()) && s.capacity() <= MAX_SCANNED_NAME + 3),
            "{decoded:?}"
        );
    }

    #[test]
    fn rfc8259_syntax_and_surrogate_rules() {
        for offset in [0, 15, 16, 17, 31, 32, 33, 64] {
            for (ctrl, tail) in ['\x00', '\n', '\t', '\x1f']
                .into_iter()
                .flat_map(|c| [(c, ""), (c, r"\n")])
            {
                let raw = Bytes::from(format!(
                    r#"{{"model":"m","x":"{}{ctrl}{tail}"}}"#,
                    "a".repeat(offset)
                ));
                assert!(
                    matches!(
                        Body::parse(&raw, Api::Chat),
                        Err(ApiError::InvalidRequest(_))
                    ),
                    "offset {offset}, ctrl {ctrl:?}, tail {tail:?}"
                );
            }
        }

        for bad in [
            r#"{"model":"m","x":"\a"}"#,
            r#"{"model":"m","x":"\x20"}"#,
            r#"{"model":"m","x":"\u123g"}"#,
            r#"{"model":"m","x":"\u12"}"#,
            r#"{"model":"m","x":"\"}"#,
            r#"{"model":"m","x":01}"#,
            r#"{"model":"m","x":-01}"#,
            r#"{"model":"m","x":+1}"#,
            r#"{"model":"m","x":1.}"#,
            r#"{"model":"m","x":.1}"#,
            r#"{"model":"m","x":1e}"#,
            r#"{"model":"m","x":1e+}"#,
            r#"{"model":"m","x":1a}"#,
            r#"{"model":"m","x":--1}"#,
            r#"{"model":"m","x":0.1.2}"#,
            r#"{"model":"m",}"#,
            r#"{"model":"m","x":[1,]}"#,
            r#"{"model":"m","x":[}]}"#,
            r#"{"model":"m" "x":1}"#,
            r#"{"model" "m"}"#,
            "{\x0b\"model\":\"m\"}",
            "{\x0c\"model\":\"m\"}",
            "{\u{00a0}\"model\":\"m\"}",
            r#"{"model":"m"} 1"#,
            r#"{"model":"m","\ud800":1}"#,
            r#"{"model":"\ud800"}"#,
            r#"{"model":"m","stream":true,"stream_options":{"\ud800":1}}"#,
        ] {
            let raw = Bytes::from(bad.to_owned());
            assert!(
                matches!(
                    Body::parse(&raw, Api::Chat),
                    Err(ApiError::InvalidRequest(_))
                ),
                "{bad:?}"
            );
        }

        for good in [
            r#"{"model":"m","x":-0}"#,
            r#"{"model":"m","x":0}"#,
            r#"{"model":"m","x":1.0e+02}"#,
            r#"{"model":"m","x":12345678901234567890.10}"#,
            r#"{"model":"m","x":-1e-5}"#,
            r#"{"model":"m","x":"a\ud800","y":{"z":"\ud800"}}"#,
            r#"{"model":"m","x":"\b\f\n\r\t"}"#,
            r#"{"model":"m","x":"hello world 0123456789"}"#,
        ] {
            let raw = Bytes::from_static(good.as_bytes());
            parse_bytes(&raw, Api::Chat);
        }
    }

    #[test]
    fn stream_options_before_stream_and_edge_cases() {
        let wide_opts = format!("{{{}}}", numbered(1001));
        for (api, json) in [
            (
                Api::Chat,
                format!(r#"{{"model":"m","stream_options":{wide_opts},"stream":false}}"#),
            ),
            (
                Api::Chat,
                r#"{"model":"m","stream_options":[],"stream":false}"#.to_owned(),
            ),
            (
                Api::Chat,
                r#"{"model":"m","stream_options":{"\ud800":1},"stream":false}"#.to_owned(),
            ),
            (
                Api::Responses,
                format!(r#"{{"model":"m","stream_options":{wide_opts},"stream":true}}"#),
            ),
            (
                Api::Messages,
                r#"{"model":"m","stream_options":[],"stream":true}"#.to_owned(),
            ),
        ] {
            let raw = Bytes::from(json);
            let body = parse_bytes(&raw, api);
            assert!(!body.hides_usage(), "{api:?}: {raw:?}");
        }

        for (api, json) in [
            (
                Api::Chat,
                format!(r#"{{"model":"m","stream_options":{wide_opts},"stream":true}}"#),
            ),
            (
                Api::Chat,
                format!(
                    r#"{{"model":"m","model":"m","stream":true,"stream_options":{wide_opts}}}"#
                ),
            ),
            (
                Api::Completions,
                r#"{"model":"m","stream_options":[],"stream":true}"#.to_owned(),
            ),
        ] {
            let raw = Bytes::from(json);
            assert!(
                matches!(Body::parse(&raw, api), Err(ApiError::InvalidRequest(_))),
                "{api:?}"
            );
        }

        let many_opts = numbered(18);
        let kept = |rest: &str| format!(r#"{{"model":"up/stream"{rest}}}"#);
        let many_in = format!(r#"{{"model":"m","stream":true,"stream_options":{{{many_opts}}}}}"#);
        let many_out = kept(&format!(
            r#","stream":true,"stream_options":{{{many_opts},"include_usage":true}}"#
        ));
        for (json, expected, hides) in [
            (
                r#"{"model":"m","stream_options":{   },"stream":true}"#,
                kept(r#","stream_options":{"include_usage":true},"stream":true"#),
                true,
            ),
            (
                r#"{"model":"m","stream":true,"stream_options":{"include_usage":null}}"#,
                kept(r#","stream":true,"stream_options":{"include_usage":true}"#),
                true,
            ),
            (
                r#"{"model":"m","stream":true,"stream_options":{"include_usage":false,"include_usage":true}}"#,
                kept(r#","stream":true,"stream_options":{"include_usage":true}"#),
                false,
            ),
            (
                r#"{"model":"m","stream":true,"stream_options":{"include_usage":true,"include_usage":false}}"#,
                kept(r#","stream":true,"stream_options":{"include_usage":true}"#),
                true,
            ),
            (
                r#"{"model":"m","stream":true,"stream_options":{"include_\u0075sage":true}}"#,
                kept(r#","stream":true,"stream_options":{"include_usage":true}"#),
                false,
            ),
            (
                r#"{"model":"m","stream_options":[],"stream_options":{"x":1},"stream":true}"#,
                kept(r#","stream_options":{"x":1,"include_usage":true},"stream":true"#),
                true,
            ),
            (many_in.as_str(), many_out, true),
        ] {
            let raw = Bytes::from(json.to_owned());
            let body = parse_bytes(&raw, Api::Chat);
            assert_eq!(body.hides_usage(), hides, "{raw:?}");
            let out = String::from_utf8(body.render("up/stream").expect("renders").into())
                .expect("UTF-8");
            assert_eq!(out, expected, "{raw:?}");
        }
    }

    #[test]
    fn render_zero_copy_splice_and_dedup_paths() {
        let unchanged = Bytes::from_static(br#"{"model":"m","n":1}"#);
        let body = parse_bytes(&unchanged, Api::Chat);
        assert!(body.is_unchanged("m"));
        assert!(!body.is_unchanged("other"));
        let out = body.render("m").expect("renders");
        assert_eq!(out.as_ptr(), unchanged.as_ptr());
        assert_eq!(out.len(), unchanged.len());

        // Escaped model value must splice even when upstream_name matches decoded model.
        let escaped_model = Bytes::from_static(br#"{"model":"m\u0031","n":1}"#);
        let body = parse_bytes(&escaped_model, Api::Chat);
        assert_eq!(body.model(), "m1");
        assert!(!body.is_unchanged("m1"));
        assert_eq!(
            String::from_utf8(body.render("m1").expect("renders").into()).expect("UTF-8"),
            r#"{"model":"m1","n":1}"#
        );

        // SeenKeys spill (> 16 keys) with no duplicate stays zero-copy; duplicate at key 19 dedups.
        let seventeen = numbered(17);
        let spilled_raw = Bytes::from(format!(r#"{{"model":"m",{seventeen}}}"#));
        let body = parse_bytes(&spilled_raw, Api::Chat);
        assert!(body.is_unchanged("m"));
        let out = body.render("m").expect("renders");
        assert_eq!(out.as_ptr(), spilled_raw.as_ptr());

        let dup_raw = Bytes::from(format!(r#"{{"model":"m",{seventeen},"0":2}}"#));
        let body = parse_bytes(&dup_raw, Api::Chat);
        assert!(!body.is_unchanged("m"));
        assert_eq!(
            String::from_utf8(body.render("m").expect("renders").into()).expect("UTF-8"),
            format!(r#"{{"model":"m",{seventeen}}}"#).replace(r#""0":1"#, r#""0":2"#)
        );

        // SeenKeys inline escaped-key collision (len < 16) detects duplicate by decoded name.
        for (input, expected) in [
            (
                r#"{"model":"m","a":1,"\u0061":2}"#,
                r#"{"model":"m","a":2}"#,
            ),
            (
                r#"{"model":"m","\u0061":1,"a":2}"#,
                r#"{"model":"m","a":2}"#,
            ),
        ] {
            let raw = Bytes::from_static(input.as_bytes());
            let body = parse_bytes(&raw, Api::Chat);
            assert!(!body.is_unchanged("m"), "{input}");
            assert_eq!(
                String::from_utf8(body.render("m").expect("renders").into()).expect("UTF-8"),
                expected,
                "{input}"
            );
        }

        // Stream-only splice with unchanged model must not take the zero-copy path.
        let stream_only = Bytes::from_static(br#"{"model":"m","stream":true}"#);
        let body = parse_bytes(&stream_only, Api::Chat);
        assert!(!body.is_unchanged("m"));
        assert_eq!(
            String::from_utf8(body.render("m").expect("renders").into()).expect("UTF-8"),
            r#"{"model":"m","stream":true,"stream_options":{"include_usage":true}}"#
        );

        // Case B: model before and after stream_options, plus upstream_name needing JSON escaping.
        let after = Bytes::from_static(br#"{"stream":true,"stream_options":{"x":1},"model":"m"}"#);
        let body = parse_bytes(&after, Api::Chat);
        assert_eq!(
            String::from_utf8(body.render("a\"b\\c\nd").expect("renders").into()).expect("UTF-8"),
            r#"{"stream":true,"stream_options":{"x":1,"include_usage":true},"model":"a\"b\\c\nd"}"#
        );
        let before = Bytes::from_static(br#"{"model":"m","stream":true}"#);
        let body = parse_bytes(&before, Api::Chat);
        assert_eq!(
            String::from_utf8(body.render("up").expect("renders").into()).expect("UTF-8"),
            r#"{"model":"up","stream":true,"stream_options":{"include_usage":true}}"#
        );
    }

    #[test]
    fn escaped_decided_keys_and_dedup_field_access() {
        // Escaped decided keys without duplicates normalize via deduplicated path.
        for (input, expected) in [
            (r#"{"mod\u0065l":"m"}"#, r#"{"model":"m"}"#),
            (
                r#"{"model":"m","stre\u0061m":true}"#,
                r#"{"model":"m","stream":true,"stream_options":{"include_usage":true}}"#,
            ),
            (
                r#"{"model":"m","stream":true,"stream_\u006fptions":{"include_usage":false}}"#,
                r#"{"model":"m","stream":true,"stream_options":{"include_usage":true}}"#,
            ),
            (
                r#"{"model":"m","back\u0067round":true}"#,
                r#"{"model":"m","background":true}"#,
            ),
            (
                r#"{"model":"m","conversatio\u006e":"c"}"#,
                r#"{"model":"m","conversation":"c"}"#,
            ),
            (
                r#"{"model":"m","previous_\u0072esponse_id":"r"}"#,
                r#"{"model":"m","previous_response_id":"r"}"#,
            ),
        ] {
            let raw = Bytes::from_static(input.as_bytes());
            let body = parse_bytes(&raw, Api::Chat);
            assert!(!body.is_unchanged("m"), "{input}");
            assert_eq!(
                String::from_utf8(body.render("m").expect("renders").into()).expect("UTF-8"),
                expected,
                "{input}"
            );
        }

        // Field::ALL round-trips name/from_name, matches DECIDED, and Body::get works on Deduplicated.
        for field in Field::ALL {
            assert_eq!(
                Field::from_name(field.name()).map(Field::index),
                Some(field.index()),
                "{}",
                field.name()
            );
            assert_eq!(
                field.is_decided(),
                DECIDED.contains(&field.name()),
                "{}",
                field.name()
            );
        }
        let all_fields = Bytes::from_static(
            br#"{"model":"a","model":"m","prompt_cache_key":"k","system":"s","instructions":"i","messages":[],"input":"u","background":false,"conversation":"c","previous_response_id":"p"}"#,
        );
        let body = parse_bytes(&all_fields, Api::Responses);
        for (field, expected) in [
            (Field::PromptCacheKey, r#""k""#),
            (Field::System, r#""s""#),
            (Field::Instructions, r#""i""#),
            (Field::Messages, "[]"),
            (Field::Input, r#""u""#),
            (Field::Background, "false"),
            (Field::Conversation, r#""c""#),
            (Field::PreviousResponseId, r#""p""#),
        ] {
            assert_eq!(body.get(field), Some(expected), "{}", field.name());
        }

        // Escaped refused key is still rejected with its canonical name.
        let escaped_refused = Bytes::from_static(br#"{"model":"m","\u006d\u006fdels":[]}"#);
        assert!(matches!(
            Body::parse(&escaped_refused, Api::Chat),
            Err(ApiError::UnsupportedParameter("models"))
        ));
    }

    #[test]
    #[expect(
        clippy::too_many_lines,
        reason = "one table-driven test for all media estimate cases"
    )]
    fn the_input_estimate_takes_only_base64_in_media_fields_for_media() {
        let base64 = format!("{}QQ==", "QUJDREVG+/-_".repeat(1000));
        let (a61, a62, a63, a64) = (
            "A".repeat(61),
            "A".repeat(62),
            "A".repeat(63),
            "A".repeat(64),
        );
        let (p1, p2) = (format!("{a63}="), format!("{a62}=="));
        let (e1, e2, m2) = (
            format!(r"{a63}\u003d"),
            format!(r"{a62}\u003d\u003D"),
            format!(r"{a62}=\u003d"),
        );
        let png = format!("data:image/png;base64,{base64}");
        let php = png.replace('/', r"\/");
        let gson = png.replace('+', r"\u002B").replace('=', r"\u003d");
        let label = |n: usize| format!("data:{};base64,{a64}", "a".repeat(n - 12));
        let (label_128, label_129) = (label(128), label(129));
        let words = "These are plain words. ".repeat(1000);
        let hidden = format!("data:;base64,{words}");
        let escaped = words.replace(['.', ' '], r"\u0020");
        let long_label = format!("data:{words};base64,QUJD");
        let plain = format!("data:text/plain,{base64}");
        let content = |part: &str| format!(r#"{{"model":"m","input":[{{"content":[{part}]}}]}}"#);
        let only = |key: &str, value: &str| content(&format!(r#"{{"{key}":"{value}"}}"#));
        let top = |key: &str, value: &str| format!(r#"{{"model":"m","{key}":"{value}"}}"#);
        let (short_u, short_p, short_s) = (
            r"\u002f".repeat(11),
            format!(r"{a61}\u003d\u003d"),
            r"a\/".repeat(22),
        );
        let mid_eq = format!("{}={}", "A".repeat(32), "B".repeat(32));
        let mid_esc_eq = format!(r"{}\u003d{}", "A".repeat(32), "B".repeat(32));
        let after_pad = format!(r"{}=\/A", "A".repeat(60));
        let after_esc_pad = format!(r"{}\u003d\/A", "A".repeat(60));
        for (case, json, media) in [
            ("an image", only("image_url", &png), &*png),
            ("/ escaped", only("url", &php), &php),
            ("+ and = escaped", only("url", &gson), &gson),
            (
                "capitals",
                only("url", "DATA:A/B;BASE64,QQ=="),
                "DATA:A/B;BASE64,QQ==",
            ),
            (
                "mixed case",
                only("url", "DATA:image/png;BASE64,QQ=="),
                "DATA:image/png;BASE64,QQ==",
            ),
            ("exact 128-byte label", only("url", &label_128), &label_128),
            ("a file", only("file_data", &base64), &base64),
            ("a file with a label", only("file_data", &png), &png),
            ("64-byte plain no pad", only("data", &a64), &a64),
            ("64-byte plain 1 pad", only("file_data", &p1), &p1),
            ("64-byte plain 2 pad", only("data", &p2), &p2),
            ("64-byte plain 1 escaped pad", only("data", &e1), &e1),
            ("64-byte plain 2 escaped pad", only("data", &e2), &e2),
            ("64-byte plain mixed 2 pad", only("data", &m2), &m2),
            (
                "before its type",
                content(&format!(
                    r#"{{"source":{{"data":"{base64}","type":"base64"}}}}"#
                )),
                &base64,
            ),
            (
                "a repeated field",
                format!(r#"{{"model":"a","model":"m","x":{{"url":"{png}"}}}}"#),
                &png,
            ),
            ("top-level data", top("data", &base64), ""),
            ("top-level file_data", top("file_data", &png), ""),
            ("top-level url", top("url", &png), ""),
            ("top-level image_url", top("image_url", &png), ""),
            ("short plain ok", only("data", "ok"), ""),
            ("short plain user_42", only("data", "user_42"), ""),
            ("short plain 12345", only("file_data", "12345"), ""),
            ("63-byte plain", only("data", &a63), ""),
            ("63-byte plain file_data", only("file_data", &a63), ""),
            ("11 escaped / (66 raw)", only("data", &short_u), ""),
            ("61 A + 2 escaped = (73 raw)", only("data", &short_p), ""),
            ("22x a\\/ (66 raw)", only("data", &short_s), ""),
            ("mid-string k=v", only("data", "k=v"), ""),
            ("mid-string k=v url", only("url", "data:a;base64,k=v"), ""),
            ("64+ mid-string =", only("data", &mid_eq), ""),
            ("64+ mid-string escaped =", only("data", &mid_esc_eq), ""),
            ("3 trailing ===", only("data", &format!("{a61}===")), ""),
            (
                "3 trailing escaped =",
                only("data", &format!(r"{a61}\u003d\u003d\u003d")),
                "",
            ),
            (
                "mixed ==\\u003d",
                only("data", &format!(r"{a61}==\u003d")),
                "",
            ),
            (
                "mixed =\\u003d=",
                only("data", &format!(r"{a61}=\u003d=")),
                "",
            ),
            ("data escape after =", only("data", &after_pad), ""),
            (
                "data escape after \\u003d",
                only("data", &after_esc_pad),
                "",
            ),
            ("padding-only label", only("url", "data:a;base64,=="), ""),
            (
                "escaped padding-only label",
                only("url", r"data:a;base64,\u003d\u003d"),
                "",
            ),
            ("129-byte label", only("url", &label_129), ""),
            ("a text", only("text", &png), ""),
            ("a content", only("content", &png), ""),
            ("words in a file", only("data", &words), ""),
            ("words in a URL", only("url", &hidden), ""),
            ("escaped spaces", only("data", &escaped), ""),
            ("words in the label", only("url", &long_label), ""),
            ("a URL without a label", only("url", &base64), ""),
            ("a URL with text", only("url", &plain), ""),
            ("an empty file", only("data", ""), ""),
            (
                "metadata",
                format!(r#"{{"model":"m","metadata":{{"data":"{base64}"}}}}"#),
                "",
            ),
            (
                "arguments",
                content(&format!(r#"{{"input":{{"url":"{png}"}}}}"#)),
                "",
            ),
        ] {
            let raw = Bytes::from(json);
            let tokens = parse_bytes(&raw, Api::Responses).input_tokens();
            let (bytes, parts) = if media.is_empty() {
                (0, 0)
            } else {
                (media.len() + 2, 1)
            };
            let expected = (raw.len() - bytes).div_ceil(4) + 2000 * parts + bytes.div_ceil(400);
            assert_eq!(tokens, expected as u64, "{case}");
        }
    }
}
