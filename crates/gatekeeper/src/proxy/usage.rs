//! Reads the tokens a request used from what the upstream answers, or estimates them.

use std::{fmt, marker::PhantomData};

use serde::{
    Deserialize, Deserializer,
    de::{Error as _, SeqAccess, Visitor},
};
use serde_json::value::RawValue;

use crate::{catalog::Api, prices::Usage};

/// Collects the usage of one answer.
pub struct UsageReader {
    api: Api,
    usage: Usage,
    /// The upstream reported the final numbers.
    complete: bool,
    /// Text the model has emitted so far, for the estimate.
    text_bytes: u64,
}

impl UsageReader {
    pub fn new(api: Api) -> Self {
        Self {
            api,
            usage: Usage::default(),
            complete: false,
            text_bytes: 0,
        }
    }

    /// Reads the data of one stream event or a whole JSON answer; anything else is ignored. Returns
    /// whether it carries usage and no output, which a client that did not ask for usage must not
    /// see in a chat or completions stream.
    pub fn read(&mut self, json: &[u8]) -> bool {
        if self.api == Api::Messages {
            if let Ok(answer) = serde_json::from_slice(json) {
                self.read_messages(&answer);
            }
            return false;
        }
        serde_json::from_slice(json).is_ok_and(|answer| self.read_openai(&answer))
    }

    /// The tokens used and whether they are an estimate, at 4 bytes per token.
    pub fn finish(&self, request_bytes: u64) -> (Usage, bool) {
        let mut usage = self.usage;
        if !self.complete {
            // An aborted Messages stream has reported its input, but not yet its output.
            if usage.input_uncached == 0 && usage.cache_read == 0 && usage.cache_write == 0 {
                usage.input_uncached = request_bytes.div_ceil(4);
            }
            usage.output = usage.output.max(self.text_bytes.div_ceil(4));
        }
        (usage, !self.complete)
    }

    fn read_openai(&mut self, answer: &OpenAi) -> bool {
        let choices = answer.choices.as_ref();
        self.text_bytes += choices.map_or(0, |choices| choices.text_bytes) + answer.delta.0;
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
#[derive(Deserialize)]
struct OpenAi {
    #[serde(default, deserialize_with = "total::<Choice, _, _>")]
    choices: Option<Total>,
    /// The text of a Responses event.
    #[serde(default)]
    delta: Text,
    usage: Option<OpenAiUsage>,
    response: Option<WithUsage<OpenAiUsage>>,
}

#[derive(Deserialize)]
struct WithUsage<U> {
    usage: Option<U>,
}

#[derive(Deserialize)]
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

#[derive(Deserialize)]
struct InputDetails {
    cached_tokens: Option<u64>,
    cache_write_tokens: Option<u64>,
}

#[derive(Deserialize)]
struct Choice {
    #[serde(default)]
    text: Text,
    // A whole answer has `message`, a stream `delta`. Some servers send both in a stream, where
    // `message` is the text so far.
    delta: Option<ChatDelta>,
    message: Option<ChatDelta>,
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

#[derive(Deserialize)]
struct ToolCall {
    function: Option<Function>,
}

#[derive(Deserialize)]
struct Function {
    #[serde(default)]
    name: Text,
    #[serde(default)]
    arguments: Text,
}

#[derive(Deserialize)]
struct Messages {
    message: Option<WithUsage<MessagesUsage>>,
    delta: Option<MessagesDelta>,
    usage: Option<MessagesUsage>,
}

#[derive(Deserialize)]
#[expect(clippy::struct_field_names, reason = "the names in the JSON")]
struct MessagesUsage {
    input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    output_tokens: Option<u64>,
}

#[derive(Deserialize)]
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

impl From<Choice> for Text {
    fn from(choice: Choice) -> Self {
        let length = |said: Option<ChatDelta>| {
            said.map_or(0, |said| {
                let reasoning = said.reasoning.0.max(said.reasoning_content.0);
                said.content.0 + said.refusal.0 + reasoning + said.tool_calls.text_bytes
            })
        };
        Self(choice.text.0 + length(choice.delta.or(choice.message)))
    }
}

impl From<ToolCall> for Text {
    fn from(call: ToolCall) -> Self {
        let bytes = |function: Function| function.name.0 + function.arguments.0;
        Self(call.function.map_or(0, bytes))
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

/// How many items a list has and how much text is in them. The items are not kept.
#[derive(Default)]
struct Total {
    count: usize,
    text_bytes: u64,
}

/// Reads a list of `T`, or `null`.
fn total<'de, T, D, R>(deserializer: D) -> Result<R, D::Error>
where
    T: Deserialize<'de> + Into<Text>,
    D: Deserializer<'de>,
    R: From<Total>,
{
    struct Items<T>(PhantomData<T>);

    impl<'de, T: Deserialize<'de> + Into<Text>> Visitor<'de> for Items<T> {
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
                total.count += 1;
                total.text_bytes += item.into().0;
            }
            Ok(total)
        }
    }

    deserializer
        .deserialize_any(Items::<T>(PhantomData))
        .map(R::from)
}

#[cfg(test)]
mod tests {
    use super::*;

    const REQUEST_BYTES: u64 = 401;

    /// `[input, cache read, cache write, output]` and whether it is an estimate.
    fn used(api: Api, answers: &[&str]) -> ([u64; 4], bool) {
        let mut reader = UsageReader::new(api);
        for answer in answers {
            reader.read(answer.as_bytes());
        }
        let (usage, estimated) = reader.finish(REQUEST_BYTES);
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
}
