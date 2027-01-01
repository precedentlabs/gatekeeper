//! Reads the tokens a request used from what the upstream answers, or estimates them.

use std::{fmt, marker::PhantomData, ops::ControlFlow};

use serde::{
    Deserialize, Deserializer,
    de::{Error as _, SeqAccess, Visitor},
};
use serde_json::value::RawValue;

use super::json;
use crate::{catalog::Api, prices::Usage};

/// Collects the usage of one answer.
pub struct UsageReader {
    api: Api,
    usage: Usage,
    /// The upstream reported the final numbers.
    complete: bool,
    /// The last event says that the text is complete.
    text_complete: bool,
    /// Text the model has emitted so far, for the estimate.
    text_bytes: u64,
}

impl UsageReader {
    pub fn new(api: Api) -> Self {
        Self {
            api,
            usage: Usage::default(),
            complete: false,
            text_complete: false,
            text_bytes: 0,
        }
    }

    pub const fn is_complete(&self) -> bool {
        self.complete
    }

    /// Whether only the usage is still to come.
    pub const fn is_awaited(&self) -> bool {
        self.text_complete && !self.complete
    }

    /// Reads the data of one stream event or a whole JSON answer; anything else is ignored. Returns
    /// whether it carries usage and no output, which a client that did not ask for usage must not
    /// see in a chat or completions stream.
    pub fn read(&mut self, json: &[u8]) -> bool {
        let mut start = 0;
        json::skip_ws(json, &mut start);
        let first = json.get(start).copied();
        if !matches!(first, Some(b'{' | b'['))
            || json
                .get(start..)
                .is_some_and(|rest| rest.starts_with(b"[DONE]"))
        {
            return false;
        }
        let use_fast = first == Some(b'{') && std::str::from_utf8(json).is_ok();
        if self.api == Api::Messages {
            let parsed = use_fast
                .then(|| fast_parse(json, start, FastParser::parse_messages))
                .flatten()
                .or_else(|| serde_json::from_slice(json).ok());
            if let Some(answer) = parsed {
                self.read_messages(&answer);
            }
            return false;
        }
        use_fast
            .then(|| fast_parse(json, start, FastParser::parse_openai))
            .flatten()
            .or_else(|| serde_json::from_slice(json).ok())
            .is_some_and(|answer| self.read_openai(&answer))
    }

    /// The tokens used and whether they are an estimate: `estimated_input`, and 4 bytes of text per
    /// token.
    pub fn finish(&self, estimated_input: u64) -> (Usage, bool) {
        let mut usage = self.usage;
        if !self.complete {
            // An aborted Messages stream has reported its input, but not yet its output.
            if usage.input_uncached == 0 && usage.cache_read == 0 && usage.cache_write == 0 {
                usage.input_uncached = estimated_input;
            }
            usage.output = usage.output.max(self.text_bytes.div_ceil(4));
        }
        (usage, !self.complete)
    }

    fn read_openai(&mut self, answer: &OpenAi) -> bool {
        let choices = answer.choices.as_ref();
        self.text_bytes += choices.map_or(0, |choices| choices.text_bytes) + answer.delta.0;
        // Only the last event counts: a reasoning item is done before the text begins.
        match choices {
            Some(choices) if choices.count == 0 => {}
            Some(choices) => self.text_complete = choices.finished == choices.count,
            None => self.text_complete = answer.text_done.0,
        }
        let in_response = answer.response.as_ref().and_then(|it| it.usage.as_ref());
        let Some(usage) = answer.usage.as_ref().or(in_response) else {
            return false;
        };
        let without_output = matches!(self.api, Api::Embeddings | Api::Rerank);
        let total = usage.total_tokens.filter(|_| without_output);
        let Some(input) = usage.prompt_tokens.or(usage.input_tokens).or(total) else {
            return false;
        };
        let details = usage.prompt_tokens_details.as_ref();
        let details = details.or(usage.input_tokens_details.as_ref());
        let cache_read = details.and_then(|it| it.cached_tokens).unwrap_or(0);
        let cache_write = details.and_then(|it| it.cache_write_tokens).unwrap_or(0);
        let output = usage.completion_tokens.or(usage.output_tokens);
        self.usage = Usage {
            input_uncached: input.saturating_sub(cache_read).saturating_sub(cache_write),
            cache_read,
            cache_write,
            output: output.unwrap_or(0),
        };
        self.complete = true;
        choices.is_some_and(|choices| choices.count == 0)
    }

    fn read_messages(&mut self, answer: &Messages) {
        if let Some(delta) = &answer.delta {
            self.text_bytes += delta.text.0 + delta.thinking.0 + delta.partial_json.0;
        }
        let at_start = answer.message.as_ref().and_then(|it| it.usage.as_ref());
        for reported in [at_start, answer.usage.as_ref()].into_iter().flatten() {
            let usage = &mut self.usage;
            for (field, value) in [
                (&mut usage.input_uncached, reported.input_tokens),
                (&mut usage.cache_read, reported.cache_read_input_tokens),
                (&mut usage.cache_write, reported.cache_creation_input_tokens),
                (&mut usage.output, reported.output_tokens),
            ] {
                // A later report may leave out what has not changed.
                *field = value.unwrap_or(*field);
            }
        }
        self.complete |= answer.usage.is_some();
    }
}

/// Events and answers of every API but Messages.
#[derive(Default, Deserialize)]
struct OpenAi {
    #[serde(default, deserialize_with = "total::<Choice, _, _>")]
    choices: Option<Total>,
    /// The text of a Responses event.
    #[serde(default)]
    delta: Text,
    usage: Option<OpenAiUsage>,
    response: Option<WithUsage<OpenAiUsage>>,
    #[serde(default, rename = "type")]
    text_done: TextDone,
}

#[derive(Deserialize)]
struct WithUsage<U> {
    usage: Option<U>,
}

impl<U> Default for WithUsage<U> {
    fn default() -> Self {
        Self { usage: None }
    }
}

#[derive(Default, Deserialize)]
struct OpenAiUsage {
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    prompt_tokens_details: Option<InputDetails>,
    // The names of the Responses API.
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    input_tokens_details: Option<InputDetails>,
    total_tokens: Option<u64>,
}

#[derive(Default, Deserialize)]
struct InputDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
}

#[derive(Default, Deserialize)]
struct Choice {
    #[serde(default)]
    text: Text,
    // A whole answer has `message`, a stream `delta`. Some servers send both in a stream, where
    // `message` is the text so far.
    delta: Option<ChatDelta>,
    message: Option<ChatDelta>,
    /// Empty while the text goes on.
    #[serde(default)]
    finish_reason: Text,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct ChatDelta {
    content: Text,
    refusal: Text,
    // Two names for the same text; some servers send both.
    reasoning: Text,
    reasoning_content: Text,
    #[serde(deserialize_with = "total::<ToolCall, _, _>")]
    tool_calls: Total,
}

#[derive(Default, Deserialize)]
struct ToolCall {
    function: Option<Function>,
}

#[derive(Default, Deserialize)]
struct Function {
    #[serde(default)]
    name: Text,
    #[serde(default)]
    arguments: Text,
}

#[derive(Default, Deserialize)]
struct Messages {
    message: Option<WithUsage<MessagesUsage>>,
    delta: Option<MessagesDelta>,
    usage: Option<MessagesUsage>,
}

#[derive(Default, Deserialize)]
#[expect(clippy::struct_field_names, reason = "the names in the JSON")]
struct MessagesUsage {
    input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

#[derive(Default, Deserialize)]
struct MessagesDelta {
    #[serde(default)]
    text: Text,
    #[serde(default)]
    thinking: Text,
    #[serde(default)]
    partial_json: Text,
}

/// The length of a JSON text, which itself is not kept. Anything else counts as empty, so that a
/// field of another shape does not take the usage of its answer with it.
#[derive(Clone, Copy, Default)]
struct Text(u64);

/// Whether the `type` of a Responses event says that an item or its text is complete.
#[derive(Default)]
struct TextDone(bool);

impl TextDone {
    /// `kind` is in quotes.
    const fn read(kind: &[u8]) -> Self {
        Self(matches!(
            kind,
            br#""response.output_text.done""#
                | br#""response.output_item.done""#
                | br#""response.content_part.done""#
        ))
    }
}

impl<'de> Deserialize<'de> for TextDone {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let kind = <&RawValue>::deserialize(deserializer)?.get();
        Ok(Self::read(kind.as_bytes()))
    }
}

impl From<Choice> for Total {
    fn from(choice: Choice) -> Self {
        let length = |said: Option<ChatDelta>| {
            said.map_or(0, |said| {
                let reasoning = said.reasoning.0.max(said.reasoning_content.0);
                said.content.0 + said.refusal.0 + reasoning + said.tool_calls.text_bytes
            })
        };
        Self {
            count: 1,
            text_bytes: choice.text.0 + length(choice.delta.or(choice.message)),
            finished: usize::from(choice.finish_reason.0 > 0),
        }
    }
}

impl From<ToolCall> for Total {
    fn from(call: ToolCall) -> Self {
        let bytes = |function: Function| function.name.0 + function.arguments.0;
        Self {
            count: 1,
            text_bytes: call.function.map_or(0, bytes),
            finished: 0,
        }
    }
}

impl<'de> Deserialize<'de> for Text {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let value = <&RawValue>::deserialize(deserializer)?.get();
        let Some(inner) = value.strip_prefix('"').and_then(|s| s.strip_suffix('"')) else {
            return Ok(Self(0));
        };
        if memchr::memchr(b'\\', inner.as_bytes()).is_none() {
            return Ok(Self(inner.len() as u64));
        }
        // As bytes: a text split between two events may hold half a surrogate pair.
        serde_json::Deserializer::from_str(value)
            .deserialize_bytes(Length)
            .map_err(D::Error::custom)
    }
}

struct Length;

impl Visitor<'_> for Length {
    type Value = Text;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("a text")
    }

    fn visit_bytes<E>(self, text: &[u8]) -> Result<Text, E> {
        Ok(Text(text.len() as u64))
    }
}

/// How many items a list has, how much text is in them, and how many are finished. The items are
/// not kept.
#[derive(Default)]
struct Total {
    count: usize,
    text_bytes: u64,
    finished: usize,
}

impl Total {
    const fn add(&mut self, item: &Self) {
        self.count += item.count;
        self.text_bytes += item.text_bytes;
        self.finished += item.finished;
    }
}

/// Reads a list of `T`, or `null`.
fn total<'de, T, D, R>(deserializer: D) -> Result<R, D::Error>
where
    T: Deserialize<'de> + Into<Total>,
    D: Deserializer<'de>,
    R: From<Total>,
{
    struct Items<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de> + Into<Total>> Visitor<'de> for Items<T> {
        type Value = Total;

        fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
            formatter.write_str("a list")
        }

        fn visit_unit<E>(self) -> Result<Total, E> {
            Ok(Total::default())
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut items: A) -> Result<Total, A::Error> {
            let mut total = Total::default();
            while let Some(item) = items.next_element::<T>()? {
                total.add(&item.into());
            }
            Ok(total)
        }
    }

    deserializer
        .deserialize_any(Items::<T>(PhantomData))
        .map(R::from)
}

/// Zero-allocation fast parser for valid UTF-8 JSON objects. Returns `None` on anything subtle
/// (escaped keys, `\u` escapes in text, duplicate known keys, floats, deep unknown values, or
/// malformed syntax) so the caller falls back to `serde_json`.
fn fast_parse<'a, T>(
    bytes: &'a [u8],
    start: usize,
    parse: impl FnOnce(&mut FastParser<'a>) -> Option<T>,
) -> Option<T> {
    let mut parser = FastParser::new(bytes, start);
    let answer = parse(&mut parser)?;
    parser.finish()?;
    Some(answer)
}

struct FastParser<'a> {
    bytes: &'a [u8],
    pos: usize,
}

impl<'a> FastParser<'a> {
    const fn new(bytes: &'a [u8], pos: usize) -> Self {
        Self { bytes, pos }
    }

    fn finish(&mut self) -> Option<()> {
        json::skip_ws(self.bytes, &mut self.pos);
        (self.pos == self.bytes.len()).then_some(())
    }

    fn try_null(&mut self) -> bool {
        json::skip_ws(self.bytes, &mut self.pos);
        json::skip_literal(self.bytes, &mut self.pos, b"null").is_some()
    }

    fn skip_unknown(&mut self) -> Option<()> {
        json::skip_value(self.bytes, &mut self.pos, json::MAX_SKIP_DEPTH)
    }

    fn parse_object<T: Default>(
        &mut self,
        mut on_field: impl FnMut(&mut Self, &mut T, &[u8], &mut u8) -> Option<()>,
    ) -> Option<T> {
        let mut out = T::default();
        let mut seen = 0u8;
        let bytes = self.bytes;
        json::scan_delimited(bytes, &mut self.pos, b'{', b'}', |pos| {
            let key = json::scan_plain_key(bytes, pos)?;
            let mut nested = Self::new(bytes, *pos);
            on_field(&mut nested, &mut out, key, &mut seen)?;
            *pos = nested.pos;
            Some(ControlFlow::Continue(()))
        })?;
        Some(out)
    }

    fn parse_opt_object<T>(
        &mut self,
        slot: &mut Option<T>,
        parse: impl FnOnce(&mut Self) -> Option<T>,
    ) -> Option<()> {
        *slot = if self.try_null() {
            None
        } else {
            Some(parse(self)?)
        };
        Some(())
    }

    fn parse_total<T: Into<Total>, R: From<Total>>(
        &mut self,
        slot: &mut R,
        mut parse_item: impl FnMut(&mut Self) -> Option<T>,
    ) -> Option<()> {
        if self.try_null() {
            *slot = R::from(Total::default());
            return Some(());
        }
        let mut total = Total::default();
        let bytes = self.bytes;
        json::scan_delimited(bytes, &mut self.pos, b'[', b']', |pos| {
            let mut nested = Self::new(bytes, *pos);
            let item = parse_item(&mut nested)?;
            *pos = nested.pos;
            total.add(&item.into());
            Some(ControlFlow::Continue(()))
        })?;
        *slot = R::from(total);
        Some(())
    }

    fn parse_text_field(&mut self, seen: &mut u8, bit: u8, slot: &mut Text) -> Option<()> {
        mark_seen(seen, bit)?;
        self.parse_text(slot)
    }

    fn parse_u64_field(&mut self, seen: &mut u8, bit: u8, slot: &mut Option<u64>) -> Option<()> {
        mark_seen(seen, bit)?;
        self.parse_opt_u64(slot)
    }

    fn parse_obj_field<T>(
        &mut self,
        seen: &mut u8,
        bit: u8,
        slot: &mut Option<T>,
        parse: impl FnOnce(&mut Self) -> Option<T>,
    ) -> Option<()> {
        mark_seen(seen, bit)?;
        self.parse_opt_object(slot, parse)
    }

    fn parse_total_field<T: Into<Total>, R: From<Total>>(
        &mut self,
        seen: &mut u8,
        bit: u8,
        slot: &mut R,
        parse_item: impl FnMut(&mut Self) -> Option<T>,
    ) -> Option<()> {
        mark_seen(seen, bit)?;
        self.parse_total(slot, parse_item)
    }

    fn parse_text(&mut self, slot: &mut Text) -> Option<()> {
        if self.bytes.get(self.pos) != Some(&b'"') {
            self.skip_unknown()?;
            *slot = Text(0);
            return Some(());
        }
        let ((start, end), has_escape) = json::parse_string(self.bytes, &mut self.pos)?;
        if !has_escape {
            *slot = Text((end - start - 2) as u64);
            return Some(());
        }
        let inner = self.bytes.get(start + 1..end - 1)?;
        let mut len = inner.len();
        let mut i = 0;
        while let Some(rest) = inner.get(i..) {
            let Some(offset) = memchr::memchr(b'\\', rest) else {
                break;
            };
            if *rest.get(offset + 1)? == b'u' {
                return None;
            }
            len -= 1;
            i += offset + 2;
        }
        *slot = Text(len as u64);
        Some(())
    }

    fn parse_opt_u64(&mut self, slot: &mut Option<u64>) -> Option<()> {
        if self.try_null() {
            *slot = None;
            return Some(());
        }
        let &first = self.bytes.get(self.pos)?;
        let value = match first {
            b'0' => {
                self.pos += 1;
                0
            }
            b'1'..=b'9' => {
                self.pos += 1;
                let mut n = u64::from(first - b'0');
                while let Some(&b @ b'0'..=b'9') = self.bytes.get(self.pos) {
                    n = n.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
                    self.pos += 1;
                }
                n
            }
            _ => return None,
        };
        if matches!(self.bytes.get(self.pos), Some(b'.' | b'e' | b'E')) {
            return None;
        }
        *slot = Some(value);
        Some(())
    }

    fn parse_openai(&mut self) -> Option<OpenAi> {
        self.parse_object(|this, out: &mut OpenAi, key, seen| match key {
            b"choices" => {
                this.parse_total_field(seen, 1 << 0, &mut out.choices, Self::parse_choice)
            }
            b"delta" => this.parse_text_field(seen, 1 << 1, &mut out.delta),
            b"usage" => {
                this.parse_obj_field(seen, 1 << 2, &mut out.usage, Self::parse_openai_usage)
            }
            b"response" => this.parse_obj_field(seen, 1 << 3, &mut out.response, |p| {
                p.parse_with_usage(Self::parse_openai_usage)
            }),
            b"type" => {
                mark_seen(seen, 1 << 4)?;
                let start = this.pos;
                this.skip_unknown()?;
                out.text_done = TextDone::read(this.bytes.get(start..this.pos)?);
                Some(())
            }
            _ => this.skip_unknown(),
        })
    }

    fn parse_with_usage<U>(
        &mut self,
        mut parse_usage: impl FnMut(&mut Self) -> Option<U>,
    ) -> Option<WithUsage<U>> {
        self.parse_object(|this, out: &mut WithUsage<U>, key, seen| match key {
            b"usage" => this.parse_obj_field(seen, 1 << 0, &mut out.usage, &mut parse_usage),
            _ => this.skip_unknown(),
        })
    }

    fn parse_openai_usage(&mut self) -> Option<OpenAiUsage> {
        self.parse_object(|this, out: &mut OpenAiUsage, key, seen| match key {
            b"prompt_tokens" => this.parse_u64_field(seen, 1 << 0, &mut out.prompt_tokens),
            b"completion_tokens" => this.parse_u64_field(seen, 1 << 1, &mut out.completion_tokens),
            b"prompt_tokens_details" => this.parse_obj_field(
                seen,
                1 << 2,
                &mut out.prompt_tokens_details,
                Self::parse_input_details,
            ),
            b"input_tokens" => this.parse_u64_field(seen, 1 << 3, &mut out.input_tokens),
            b"output_tokens" => this.parse_u64_field(seen, 1 << 4, &mut out.output_tokens),
            b"input_tokens_details" => this.parse_obj_field(
                seen,
                1 << 5,
                &mut out.input_tokens_details,
                Self::parse_input_details,
            ),
            b"total_tokens" => this.parse_u64_field(seen, 1 << 6, &mut out.total_tokens),
            _ => this.skip_unknown(),
        })
    }

    fn parse_input_details(&mut self) -> Option<InputDetails> {
        self.parse_object(|this, out: &mut InputDetails, key, seen| match key {
            b"cached_tokens" => this.parse_u64_field(seen, 1 << 0, &mut out.cached_tokens),
            b"cache_write_tokens" => {
                this.parse_u64_field(seen, 1 << 1, &mut out.cache_write_tokens)
            }
            _ => this.skip_unknown(),
        })
    }

    fn parse_choice(&mut self) -> Option<Choice> {
        self.parse_object(|this, out: &mut Choice, key, seen| match key {
            b"text" => this.parse_text_field(seen, 1 << 0, &mut out.text),
            b"delta" => this.parse_obj_field(seen, 1 << 1, &mut out.delta, Self::parse_chat_delta),
            b"message" => {
                this.parse_obj_field(seen, 1 << 2, &mut out.message, Self::parse_chat_delta)
            }
            b"finish_reason" => this.parse_text_field(seen, 1 << 3, &mut out.finish_reason),
            _ => this.skip_unknown(),
        })
    }

    fn parse_chat_delta(&mut self) -> Option<ChatDelta> {
        self.parse_object(|this, out: &mut ChatDelta, key, seen| match key {
            b"content" => this.parse_text_field(seen, 1 << 0, &mut out.content),
            b"refusal" => this.parse_text_field(seen, 1 << 1, &mut out.refusal),
            b"reasoning" => this.parse_text_field(seen, 1 << 2, &mut out.reasoning),
            b"reasoning_content" => this.parse_text_field(seen, 1 << 3, &mut out.reasoning_content),
            b"tool_calls" => {
                this.parse_total_field(seen, 1 << 4, &mut out.tool_calls, Self::parse_tool_call)
            }
            _ => this.skip_unknown(),
        })
    }

    fn parse_tool_call(&mut self) -> Option<ToolCall> {
        self.parse_object(|this, out: &mut ToolCall, key, seen| match key {
            b"function" => {
                this.parse_obj_field(seen, 1 << 0, &mut out.function, Self::parse_function)
            }
            _ => this.skip_unknown(),
        })
    }

    fn parse_function(&mut self) -> Option<Function> {
        self.parse_object(|this, out: &mut Function, key, seen| match key {
            b"name" => this.parse_text_field(seen, 1 << 0, &mut out.name),
            b"arguments" => this.parse_text_field(seen, 1 << 1, &mut out.arguments),
            _ => this.skip_unknown(),
        })
    }

    fn parse_messages(&mut self) -> Option<Messages> {
        self.parse_object(|this, out: &mut Messages, key, seen| match key {
            b"message" => this.parse_obj_field(seen, 1 << 0, &mut out.message, |p| {
                p.parse_with_usage(Self::parse_messages_usage)
            }),
            b"delta" => {
                this.parse_obj_field(seen, 1 << 1, &mut out.delta, Self::parse_messages_delta)
            }
            b"usage" => {
                this.parse_obj_field(seen, 1 << 2, &mut out.usage, Self::parse_messages_usage)
            }
            _ => this.skip_unknown(),
        })
    }

    fn parse_messages_usage(&mut self) -> Option<MessagesUsage> {
        self.parse_object(|this, out: &mut MessagesUsage, key, seen| match key {
            b"input_tokens" => this.parse_u64_field(seen, 1 << 0, &mut out.input_tokens),
            b"cache_read_input_tokens" => {
                this.parse_u64_field(seen, 1 << 1, &mut out.cache_read_input_tokens)
            }
            b"cache_creation_input_tokens" => {
                this.parse_u64_field(seen, 1 << 2, &mut out.cache_creation_input_tokens)
            }
            b"output_tokens" => this.parse_u64_field(seen, 1 << 3, &mut out.output_tokens),
            _ => this.skip_unknown(),
        })
    }

    fn parse_messages_delta(&mut self) -> Option<MessagesDelta> {
        self.parse_object(|this, out: &mut MessagesDelta, key, seen| {
            let (bit, slot) = match key {
                b"text" => (1 << 0, &mut out.text),
                b"thinking" => (1 << 1, &mut out.thinking),
                b"partial_json" => (1 << 2, &mut out.partial_json),
                _ => return this.skip_unknown(),
            };
            this.parse_text_field(seen, bit, slot)
        })
    }
}

const fn mark_seen(seen: &mut u8, bit: u8) -> Option<()> {
    if *seen & bit != 0 {
        return None;
    }
    *seen |= bit;
    Some(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST_TOKENS: u64 = 101;

    /// `[input, cache read, cache write, output]` and whether it is an estimate.
    fn used(api: Api, answers: &[&str]) -> ([u64; 4], bool) {
        let mut reader = UsageReader::new(api);
        for answer in answers {
            reader.read(answer.as_bytes());
        }
        let (usage, estimated) = reader.finish(REQUEST_TOKENS);
        let Usage {
            input_uncached,
            cache_read,
            cache_write,
            output,
        } = usage;
        ([input_uncached, cache_read, cache_write, output], estimated)
    }

    const START: &str = r#"{"type":"message_start","message":{"id":"m","content":[],"usage":{"input_tokens":10,"cache_read_input_tokens":200,"cache_creation_input_tokens":30,"output_tokens":1}}}"#;

    #[test]
    fn usage_reported_by_the_openai_apis() {
        for (case, api, answers, expected) in [
            (
                "chat stream",
                Api::Chat,
                &[
                    r#"{"choices":[{"delta":{"content":"hello"}}],"usage":null}"#,
                    r#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":7,"total_tokens":107,"prompt_tokens_details":{"cached_tokens":60}}}"#,
                    "[DONE]",
                ][..],
                [40, 60, 0, 7],
            ),
            (
                "chat answer without details",
                Api::Chat,
                &[
                    r#"{"choices":[{"message":{"content":"hello","tool_calls":null}}],"usage":{"prompt_tokens":100,"completion_tokens":7,"prompt_tokens_details":null}}"#,
                ],
                [100, 0, 0, 7],
            ),
            (
                "completions with a running count",
                Api::Completions,
                &[
                    r#"{"choices":[{"text":"a"}],"usage":{"prompt_tokens":5,"completion_tokens":1}}"#,
                    r#"{"choices":[{"text":"b"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#,
                ],
                [5, 0, 0, 2],
            ),
            (
                "more cached and written than sent",
                Api::Chat,
                &[
                    r#"{"usage":{"prompt_tokens":5,"completion_tokens":1,"prompt_tokens_details":{"cached_tokens":6,"cache_write_tokens":2}}}"#,
                ],
                [0, 6, 2, 1],
            ),
            (
                "chat with a cache write",
                Api::Chat,
                &[
                    r#"{"choices":[],"usage":{"prompt_tokens":12000,"completion_tokens":5,"prompt_tokens_details":{"cached_tokens":4000,"cache_write_tokens":7000}}}"#,
                ],
                [1000, 4000, 7000, 5],
            ),
            (
                "message beside delta, arguments as an object",
                Api::Chat,
                &[
                    r#"{"choices":[{"message":{"content":"a","tool_calls":[{"function":{"name":"f","arguments":{"a":1}}}]},"delta":{"content":""}}],"usage":{"prompt_tokens":10,"completion_tokens":50}}"#,
                ],
                [10, 0, 0, 50],
            ),
            (
                "embeddings",
                Api::Embeddings,
                &[r#"{"data":[{"embedding":[0.5]}],"usage":{"prompt_tokens":8,"total_tokens":9}}"#],
                [8, 0, 0, 0],
            ),
            (
                "rerank with a total only",
                Api::Rerank,
                &[r#"{"results":[],"usage":{"total_tokens":9}}"#],
                [9, 0, 0, 0],
            ),
        ] {
            assert_eq!(used(api, answers), (expected, false), "{case}");
        }
    }

    #[test]
    fn usage_reported_by_the_responses_api() {
        for (case, answers, expected) in [
            (
                "completed",
                &[
                    r#"{"type":"response.created","response":{"id":"r","usage":null}}"#,
                    r#"{"type":"response.output_text.delta","delta":"hello"}"#,
                    r#"{"type":"response.completed","response":{"usage":{"input_tokens":100,"input_tokens_details":{"cached_tokens":60},"output_tokens":7}}}"#,
                ][..],
                [40, 60, 0, 7],
            ),
            (
                "a cache write",
                &[
                    r#"{"type":"response.completed","response":{"usage":{"input_tokens":12000,"input_tokens_details":{"cached_tokens":4000,"cache_write_tokens":7000},"output_tokens":5}}}"#,
                ],
                [1000, 4000, 7000, 5],
            ),
            (
                "incomplete",
                &[
                    r#"{"type":"response.incomplete","response":{"usage":{"input_tokens":3,"output_tokens":4}}}"#,
                ],
                [3, 0, 0, 4],
            ),
            (
                "failed",
                &[
                    r#"{"type":"response.failed","response":{"usage":{"input_tokens":3,"output_tokens":0}}}"#,
                ],
                [3, 0, 0, 0],
            ),
            (
                "whole answer",
                &[
                    r#"{"id":"r","output":[],"usage":{"input_tokens":9,"input_tokens_details":{"cached_tokens":4},"output_tokens":2}}"#,
                ],
                [5, 4, 0, 2],
            ),
        ] {
            assert_eq!(used(Api::Responses, answers), (expected, false), "{case}");
        }
    }

    #[test]
    fn usage_reported_by_the_messages_api() {
        for (case, answers, expected) in [
            (
                "stream: the last delta counts, field by field",
                &[
                    START,
                    r#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello"}}"#,
                    r#"{"type":"message_delta","delta":{"stop_reason":null},"usage":{"output_tokens":50}}"#,
                    r#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":11,"cache_read_input_tokens":null,"output_tokens":70}}"#,
                ][..],
                [11, 200, 30, 70],
            ),
            (
                "whole answer",
                &[
                    r#"{"type":"message","content":[{"type":"text","text":"hello"}],"usage":{"input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":4}}"#,
                ],
                [1, 3, 2, 4],
            ),
        ] {
            assert_eq!(used(Api::Messages, answers), (expected, false), "{case}");
        }
    }

    #[test]
    fn missing_usage_is_estimated_from_the_emitted_text() {
        for (case, api, answers, expected) in [
            ("no answer at all", Api::Chat, &[][..], [101, 0, 0, 0]),
            (
                "chat: 3 + 2 + 2 + 1 + 4 bytes",
                Api::Chat,
                &[
                    r#"{"choices":[{"delta":{"role":"assistant","content":"a\n!"}},{"delta":{"content":"\u00e9"}}]}"#,
                    r#"{"choices":[{"delta":{"content":null,"reasoning":"ab","reasoning_content":"ab"}}]}"#,
                    r#"{"choices":[{"delta":{"refusal":"n"}}]}"#,
                    r#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"f","arguments":"{}"}},{"function":{"arguments":"1"}}]}}]}"#,
                ],
                [101, 0, 0, 3],
            ),
            (
                "half a surrogate pair is 3 bytes, a list of parts none",
                Api::Chat,
                &[
                    r#"{"choices":[{"delta":{"content":"\ud83d"}}]}"#,
                    r#"{"choices":[{"delta":{"content":[{"text":"abcdefgh"}]}},{"delta":{"content":"ab"}}]}"#,
                ],
                [101, 0, 0, 2],
            ),
            (
                "completions",
                Api::Completions,
                &[r#"{"choices":[{"text":"12345"}]}"#],
                [101, 0, 0, 2],
            ),
            (
                "a growing message beside delta counts once: 4 + 4 bytes, then a message alone",
                Api::Chat,
                &[
                    r#"{"choices":[{"message":{"content":"1234"},"delta":{"content":"1234"}}]}"#,
                    r#"{"choices":[{"message":{"content":"12345678"},"delta":{"content":"5678"}}]}"#,
                    r#"{"choices":[{"message":{"content":"9"}}]}"#,
                ],
                [101, 0, 0, 3],
            ),
            (
                "what is not a text counts as empty: 8 bytes and the name",
                Api::Chat,
                &[
                    r#"{"choices":[{"delta":{"content":7,"refusal":true,"reasoning":{"a":1}}}]}"#,
                    r#"{"choices":[{"delta":{"content":"1234567","tool_calls":[{"function":{"name":"f","arguments":{"a":1}}}]}}]}"#,
                ],
                [101, 0, 0, 2],
            ),
            (
                "responses",
                Api::Responses,
                &[
                    r#"{"type":"response.output_text.delta","delta":"12345"}"#,
                    r#"{"type":"response.function_call_arguments.delta","delta":"{\"a\":"}"#,
                    r#"{"type":"response.output_text.done","text":"12345"}"#,
                ],
                [101, 0, 0, 3],
            ),
            (
                "messages: input from the start, output from the text",
                Api::Messages,
                &[
                    START,
                    r#"{"type":"content_block_delta","delta":{"type":"thinking_delta","thinking":"1234"}}"#,
                    r#"{"type":"content_block_delta","delta":{"type":"signature_delta","signature":"123456789"}}"#,
                    r#"{"type":"content_block_delta","delta":{"type":"text_delta","text":"1234"}}"#,
                    r#"{"type":"content_block_delta","delta":{"type":"input_json_delta","partial_json":"1"}}"#,
                ],
                [10, 200, 30, 3],
            ),
            (
                "messages: never below what was reported",
                Api::Messages,
                &[START],
                [10, 200, 30, 1],
            ),
        ] {
            assert_eq!(used(api, answers), (expected, true), "{case}");
        }
    }

    #[test]
    fn only_usage_without_output_is_the_extra_event() {
        let usage = r#""usage":{"prompt_tokens":1,"completion_tokens":1}"#;
        for (json, expected) in [
            (format!(r#"{{"choices":[],{usage}}}"#), true),
            (format!(r#"{{"choices":null,{usage}}}"#), true),
            (
                format!(r#"{{"choices":[{{"delta":{{}}}}],{usage}}}"#),
                false,
            ),
            (r#"{"choices":[],"usage":null}"#.to_owned(), false),
            (
                r#"{"choices":[],"prompt_filter_results":[]}"#.to_owned(),
                false,
            ),
            ("[DONE]".to_owned(), false),
            (
                format!(r#"{{"error":{{"message":"boom"}},{usage}}}"#),
                false,
            ),
        ] {
            for api in [Api::Chat, Api::Completions] {
                let extra = UsageReader::new(api).read(json.as_bytes());
                assert_eq!(extra, expected, "{json}");
            }
        }
    }

    #[test]
    fn text_length_matches_json_bytes_across_fast_and_slow_paths() {
        let long_ascii = format!(r#""{}""#, "a".repeat(70));
        let bs_first = format!(r#""\n{}""#, "a".repeat(70));
        let bs_last = format!(r#""{}\\""#, "a".repeat(70));
        let bs_at_31 = format!(r#""{}\n{}""#, "a".repeat(31), "b".repeat(40));
        let bs_at_63 = format!(r#""{}\n{}""#, "a".repeat(63), "b".repeat(10));
        let bs_at_64 = format!(r#""{}\n{}""#, "a".repeat(64), "b".repeat(10));
        for (case, raw, expected) in [
            ("empty string", r#""""#, 0),
            ("short ascii", r#""hello""#, 5),
            ("long ascii (>64B)", long_ascii.as_str(), 70),
            ("multi-byte utf8", r#""café🚀""#, 9),
            ("escaped quote", r#""a\"b""#, 3),
            ("escaped backslash", r#""a\\b""#, 3),
            ("escaped newline", r#""a\nb""#, 3),
            ("escaped unicode", r#""\u00e9""#, 2),
            ("backslash at first byte", bs_first.as_str(), 71),
            ("backslash at last byte", bs_last.as_str(), 71),
            ("backslash at 31 (32B boundary)", bs_at_31.as_str(), 72),
            ("backslash at 63 (64B boundary)", bs_at_63.as_str(), 74),
            ("backslash at 64 (64B boundary)", bs_at_64.as_str(), 75),
            ("half surrogate pair", r#""\ud83d""#, 3),
            ("null", "null", 0),
            ("bool", "true", 0),
            ("number", "7", 0),
            ("array", "[]", 0),
            ("object", "{}", 0),
        ] {
            let actual = serde_json::from_str::<Text>(raw).expect(case).0;
            assert_eq!(actual, expected, "{case}");
            if raw.starts_with('"') {
                let via_serde = serde_json::Deserializer::from_str(raw)
                    .deserialize_bytes(Length)
                    .expect(case)
                    .0;
                assert_eq!(actual, via_serde, "{case}: matches serde Length");
            }
        }
    }

    fn serde_read(reader: &mut UsageReader, json: &[u8]) -> bool {
        if reader.api == Api::Messages {
            if let Ok(answer) = serde_json::from_slice(json) {
                reader.read_messages(&answer);
            }
            return false;
        }
        serde_json::from_slice(json).is_ok_and(|answer| reader.read_openai(&answer))
    }

    fn assert_parity(case: &str, api: Api, json: &[u8]) {
        let mut fast = UsageReader::new(api);
        let mut slow = UsageReader::new(api);
        assert_eq!(
            fast.read(json),
            serde_read(&mut slow, json),
            "{case}: extra"
        );
        assert_eq!(fast.text_bytes, slow.text_bytes, "{case}: text_bytes");
        assert_eq!(fast.is_awaited(), slow.is_awaited(), "{case}: awaited");
        let (fast_usage, fast_est) = fast.finish(REQUEST_TOKENS);
        let (slow_usage, slow_est) = slow.finish(REQUEST_TOKENS);
        assert_eq!(fast_usage, slow_usage, "{case}: usage");
        assert_eq!(fast_est, slow_est, "{case}: estimated");
    }

    fn openai_cases(
        deep_ok: &str,
        deep_fallback: &str,
        u64_max: &str,
        u64_overflow: &str,
    ) -> Vec<(&'static str, Api, Vec<u8>, Option<bool>)> {
        vec![
            ("chat delta fast", Api::Chat, br#"{"choices":[{"delta":{"role":"assistant","content":"hello"}}],"usage":null}"#.to_vec(), Some(true)),
            ("chat empty and escape edge text fast", Api::Chat, r#"{"choices":[{"delta":{"content":""}},{"delta":{"content":"\\\"\\\\"}},{"delta":{"content":"\\u00e9"}},{"delta":{"content":"café\n🚀"}}]}"#.as_bytes().to_vec(), Some(true)),
            ("chat escaped single-char fast", Api::Chat, br#"{"choices":[{"delta":{"content":"a\nb\"c\\d\/e\bf\fr\rt\t","refusal":"x\ny","reasoning":"1\t2","reasoning_content":"123"}}]}"#.to_vec(), Some(true)),
            ("chat delta null beside message fast", Api::Chat, br#"{"choices":[{"delta":null,"message":{"content":"from-msg"}},{"delta":{"content":"a"},"message":null}]}"#.to_vec(), Some(true)),
            ("chat empty choices with usage fast", Api::Chat, br#"{"choices":[],"usage":{"prompt_tokens":100,"completion_tokens":7,"total_tokens":107,"prompt_tokens_details":{"cached_tokens":60,"cache_write_tokens":5}}}"#.to_vec(), Some(true)),
            ("chat null choices with usage fast", Api::Chat, br#"{"choices":null,"usage":{"prompt_tokens":10,"completion_tokens":2}}"#.to_vec(), Some(true)),
            ("chat nullable usage and tool fields fast", Api::Chat, br#"{"response":null,"choices":[{"delta":{"tool_calls":[{"function":null}]}}],"usage":{"prompt_tokens":null,"completion_tokens":null,"input_tokens":null,"output_tokens":null,"total_tokens":null,"prompt_tokens_details":{"cached_tokens":null,"cache_write_tokens":null},"input_tokens_details":null}}"#.to_vec(), Some(true)),
            ("chat tool calls fast", Api::Chat, br#"{"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"name":"f","arguments":"{\"a\":1}"}}]}}]}"#.to_vec(), Some(true)),
            ("chat non-string text values fast", Api::Chat, br#"{"choices":[{"message":{"content":[{"text":"ignored"}],"refusal":7,"reasoning":true,"reasoning_content":{"a":1},"tool_calls":null}}]}"#.to_vec(), Some(true)),
            ("chat unknown nested depth 64 fast", Api::Chat, deep_ok.as_bytes().to_vec(), Some(true)),
            ("chat unknown nested depth 65 fallback", Api::Chat, deep_fallback.as_bytes().to_vec(), Some(false)),
            ("chat unicode escape in text fallback", Api::Chat, br#"{"choices":[{"delta":{"content":"a\u00e9"}}],"usage":{"prompt_tokens":1,"completion_tokens":1}}"#.to_vec(), Some(false)),
            ("chat lone surrogate in text fallback", Api::Chat, br#"{"choices":[{"delta":{"content":"\ud83d"}}]}"#.to_vec(), Some(false)),
            ("chat lone surrogate in unknown field", Api::Chat, br#"{"usage":{"prompt_tokens":1,"completion_tokens":2},"x":"\ud83d"}"#.to_vec(), Some(true)),
            ("chat escaped key fallback", Api::Chat, br#"{"us\u0061ge":{"prompt_tokens":1,"completion_tokens":2}}"#.to_vec(), Some(false)),
            ("chat duplicate choices fallback", Api::Chat, br#"{"choices":[],"choices":[]}"#.to_vec(), Some(false)),
            ("chat duplicate null-then-value usage fallback", Api::Chat, br#"{"usage":null,"usage":{"prompt_tokens":1,"completion_tokens":2}}"#.to_vec(), Some(false)),
            ("chat duplicate delta fallback", Api::Chat, br#"{"delta":"a","delta":"b"}"#.to_vec(), Some(false)),
            ("chat duplicate response fallback", Api::Chat, br#"{"response":null,"response":{"usage":{"input_tokens":1}}}"#.to_vec(), Some(false)),
            ("chat duplicate with_usage fallback", Api::Chat, br#"{"response":{"usage":null,"usage":{"input_tokens":1}}}"#.to_vec(), Some(false)),
            ("chat duplicate usage field fallback", Api::Chat, br#"{"usage":{"prompt_tokens":1,"prompt_tokens":2}}"#.to_vec(), Some(false)),
            ("chat duplicate input_details fallback", Api::Chat, br#"{"usage":{"prompt_tokens":5,"prompt_tokens_details":{"cached_tokens":1,"cached_tokens":2}}}"#.to_vec(), Some(false)),
            ("chat duplicate choice field fallback", Api::Chat, br#"{"choices":[{"delta":null,"delta":{"content":"a"}}]}"#.to_vec(), Some(false)),
            ("chat duplicate chat_delta field fallback", Api::Chat, br#"{"choices":[{"delta":{"content":"a","content":"b"}}]}"#.to_vec(), Some(false)),
            ("chat duplicate tool_call field fallback", Api::Chat, br#"{"choices":[{"delta":{"tool_calls":[{"function":null,"function":{"name":"f"}}]}}]}"#.to_vec(), Some(false)),
            ("chat duplicate function field fallback", Api::Chat, br#"{"choices":[{"delta":{"tool_calls":[{"function":{"name":"a","name":"b"}}]}}]}"#.to_vec(), Some(false)),
            ("chat u64::MAX fast", Api::Chat, u64_max.as_bytes().to_vec(), Some(true)),
            ("chat u64 overflow fallback", Api::Chat, u64_overflow.as_bytes().to_vec(), Some(false)),
            ("chat negative token fallback", Api::Chat, br#"{"usage":{"prompt_tokens":-1,"completion_tokens":2}}"#.to_vec(), Some(false)),
            ("chat float token fallback", Api::Chat, br#"{"usage":{"prompt_tokens":1.0,"completion_tokens":2}}"#.to_vec(), Some(false)),
            ("chat exponent token fallback", Api::Chat, br#"{"usage":{"prompt_tokens":1e2,"completion_tokens":2}}"#.to_vec(), Some(false)),
            ("chat malformed json fallback", Api::Chat, br#"{"choices":[,],"usage":{"prompt_tokens":1}}"#.to_vec(), Some(false)),
            ("chat trailing garbage fallback", Api::Chat, br#"{"usage":{"prompt_tokens":1,"completion_tokens":2}} extra"#.to_vec(), Some(false)),
            ("chat leading whitespace fast", Api::Chat, b" \t\r\n{\"choices\":[],\"usage\":{\"prompt_tokens\":3,\"completion_tokens\":4}} \n".to_vec(), Some(true)),
            ("chat top-level array fallback", Api::Chat, br#"[[],"",{"prompt_tokens":10,"completion_tokens":5},null]"#.to_vec(), Some(false)),
            ("chat invalid utf8 in ignored field", Api::Chat, b"{\"usage\":{\"prompt_tokens\":1},\"x\":\"\xff\"}".to_vec(), None),
            ("chat invalid utf8 in text field", Api::Chat, b"{\"choices\":[{\"delta\":{\"content\":\"\xff\"}}],\"usage\":{\"prompt_tokens\":1}}".to_vec(), None),
            ("chat done marker", Api::Chat, b"[DONE]".to_vec(), Some(false)),
            ("chat empty", Api::Chat, b"   ".to_vec(), Some(false)),
            ("completions answer fast", Api::Completions, br#"{"choices":[{"text":"hello\nworld"}],"usage":{"prompt_tokens":5,"completion_tokens":2}}"#.to_vec(), Some(true)),
            ("responses delta fast", Api::Responses, br#"{"type":"response.output_text.delta","delta":"hello"}"#.to_vec(), Some(true)),
            ("responses completed fast", Api::Responses, br#"{"type":"response.completed","response":{"usage":{"input_tokens":100,"input_tokens_details":{"cached_tokens":60,"cache_write_tokens":10},"output_tokens":7}}}"#.to_vec(), Some(true)),
            ("responses non-string delta fast", Api::Responses, br#"{"type":"response.created","delta":{"nested":true},"response":{"id":"r","usage":null}}"#.to_vec(), Some(true)),
            ("embeddings fast", Api::Embeddings, br#"{"data":[{"embedding":[0.5,-0.25]}],"usage":{"prompt_tokens":8,"total_tokens":9}}"#.to_vec(), Some(true)),
            ("rerank fast", Api::Rerank, br#"{"results":[],"usage":{"total_tokens":9}}"#.to_vec(), Some(true)),
        ]
    }

    #[test]
    fn fast_parser_matches_serde_openai() {
        let deep_ok = format!(
            r#"{{"choices":[],"x":{}{},"usage":{{"prompt_tokens":1,"completion_tokens":2}}}}"#,
            "[".repeat(64),
            "]".repeat(64)
        );
        let deep_fallback = format!(
            r#"{{"choices":[],"x":{}{},"usage":{{"prompt_tokens":1,"completion_tokens":2}}}}"#,
            "[".repeat(65),
            "]".repeat(65)
        );
        let u64_max = format!(
            r#"{{"usage":{{"prompt_tokens":{},"completion_tokens":0}}}}"#,
            u64::MAX
        );
        let u64_overflow = format!(
            r#"{{"usage":{{"prompt_tokens":{},"completion_tokens":0}}}}"#,
            u128::from(u64::MAX) + 1
        );
        for (case, api, json, expect_fast) in
            openai_cases(&deep_ok, &deep_fallback, &u64_max, &u64_overflow)
        {
            if let Some(expected) = expect_fast {
                let mut start = 0;
                json::skip_ws(&json, &mut start);
                assert_eq!(
                    fast_parse(&json, start, FastParser::parse_openai).is_some(),
                    expected,
                    "{case}"
                );
            }
            assert_parity(case, api, &json);
        }
    }

    fn messages_cases<'a>(
        deep_ok: &'a str,
        deep_fallback: &'a str,
    ) -> [(&'static str, &'a [u8], Option<bool>); 21] {
        [
            ("messages start fast", START.as_bytes(), Some(true)),
            ("messages text delta fast", br#"{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"hello\nworld\"a\\b\/c\bd\fe\rf\tg"}}"#, Some(true)),
            ("messages thinking and json delta fast", br#"{"type":"content_block_delta","delta":{"thinking":"a\tb","partial_json":"{\"k\":1}"}}"#, Some(true)),
            ("messages nullable fields fast", br#"{"message":null,"delta":null,"usage":null}"#, Some(true)),
            ("messages message.usage null fast", br#"{"message":{"usage":null},"delta":{"text":7}}"#, Some(true)),
            ("messages usage delta fast", br#"{"type":"message_delta","delta":{"stop_reason":"end_turn"},"usage":{"input_tokens":11,"cache_read_input_tokens":null,"cache_creation_input_tokens":4,"output_tokens":70}}"#, Some(true)),
            ("messages whole answer fast", br#"{"type":"message","content":[{"type":"text","text":"hello"}],"usage":{"input_tokens":1,"cache_creation_input_tokens":2,"cache_read_input_tokens":3,"output_tokens":4}}"#, Some(true)),
            ("messages unknown depth 64 fast", deep_ok.as_bytes(), Some(true)),
            ("messages unknown depth 65 fallback", deep_fallback.as_bytes(), Some(false)),
            ("messages unicode escape fallback", br#"{"delta":{"text":"\u00e9"}}"#, Some(false)),
            ("messages escaped key fallback", br#"{"us\u0061ge":{"output_tokens":5}}"#, Some(false)),
            ("messages duplicate message fallback", br#"{"message":null,"message":{"usage":{"input_tokens":1}}}"#, Some(false)),
            ("messages duplicate delta fallback", br#"{"delta":null,"delta":{"text":"a"}}"#, Some(false)),
            ("messages duplicate delta field fallback", br#"{"delta":{"text":"a","text":"b"}}"#, Some(false)),
            ("messages duplicate usage fallback", br#"{"usage":null,"usage":{"output_tokens":2}}"#, Some(false)),
            ("messages duplicate usage field fallback", br#"{"usage":{"output_tokens":1,"output_tokens":2}}"#, Some(false)),
            ("messages trailing garbage fallback", br#"{"usage":{"output_tokens":1}} {}"#, Some(false)),
            ("messages top-level array fallback", br#"[null,null,{"output_tokens":5}]"#, Some(false)),
            ("messages invalid utf8 in ignored field", b"{\"usage\":{\"output_tokens\":1},\"x\":\"\xff\"}", None),
            ("messages invalid utf8 in text field", b"{\"delta\":{\"text\":\"\xff\"},\"usage\":{\"output_tokens\":1}}", None),
            ("messages non-object", b"[DONE]", Some(false)),
        ]
    }

    #[test]
    fn fast_parser_matches_serde_messages() {
        let deep_ok = format!(
            r#"{{"x":{}{},"usage":{{"output_tokens":5}}}}"#,
            "[".repeat(64),
            "]".repeat(64)
        );
        let deep_fallback = format!(
            r#"{{"x":{}{},"usage":{{"output_tokens":5}}}}"#,
            "[".repeat(65),
            "]".repeat(65)
        );
        for (case, json, expect_fast) in messages_cases(&deep_ok, &deep_fallback) {
            if let Some(expected) = expect_fast {
                let mut start = 0;
                json::skip_ws(json, &mut start);
                assert_eq!(
                    fast_parse(json, start, FastParser::parse_messages).is_some(),
                    expected,
                    "{case}"
                );
            }
            assert_parity(case, Api::Messages, json);
        }
    }

    #[test]
    fn the_last_event_tells_whether_only_the_usage_is_missing() {
        let text = r#"{"type":"response.output_text.delta","delta":"hi"}"#;
        let done = r#"{"type":"response.output_text.done","text":"hi"}"#;
        let part = r#"{"type":"response.content_part.done","part":{}}"#;
        let item = r#"{"type":"response.output_item.done","item":{"type":"reasoning"}}"#;
        let added = r#"{"type":"response.output_item.added","item":{"type":"message"}}"#;
        let completed = r#"{"type":"response.completed","response":{"usage":{"input_tokens":1}}}"#;
        let content = r#"{"choices":[{"delta":{"content":"hi"},"finish_reason":null}]}"#;
        let empty = r#"{"choices":[{"delta":{"content":"hi"},"finish_reason":""}]}"#;
        let stop = r#"{"choices":[{"delta":{},"finish_reason":"stop"}]}"#;
        let one_of_two = r#"{"choices":[{"finish_reason":"stop"},{"finish_reason":null}]}"#;
        let no_choice = r#"{"choices":[],"usage":null}"#;
        let usage = r#"{"choices":[],"usage":{"prompt_tokens":1}}"#;
        for (case, api, events, expected) in [
            ("text", Api::Responses, &[text][..], false),
            ("text done", Api::Responses, &[text, done], true),
            ("part done", Api::Responses, &[text, done, part], true),
            ("item done", Api::Responses, &[text, done, part, item], true),
            ("an item begins", Api::Responses, &[item, added], false),
            ("text again", Api::Responses, &[item, text], false),
            ("no type", Api::Responses, &[r#"{"type":1}"#], false),
            ("completed", Api::Responses, &[item, completed], false),
            ("chat", Api::Chat, &[content], false),
            ("an empty reason", Api::Chat, &[empty], false),
            ("finished", Api::Chat, &[content, stop], true),
            ("one of two", Api::Chat, &[one_of_two], false),
            ("the other goes on", Api::Chat, &[stop, content], false),
            ("no choice", Api::Chat, &[stop, no_choice], true),
            ("chat usage", Api::Chat, &[stop, usage], false),
            ("completions", Api::Completions, &[stop], true),
        ] {
            let mut reader = UsageReader::new(api);
            for event in events {
                reader.read(event.as_bytes());
                assert_parity(case, api, event.as_bytes());
            }
            assert_eq!(reader.is_awaited(), expected, "{case}");
        }
    }
}
