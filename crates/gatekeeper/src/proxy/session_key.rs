//! What tells the requests of one conversation apart from others, so that they reach the same
//! endpoint and its prompt cache.

use std::{
    marker::PhantomData,
    ops::ControlFlow::{self, Break, Continue},
};

use aws_lc_rs::digest::{Context, SHA256};
use http::{HeaderMap, HeaderValue};
use serde::{
    Deserialize, Deserializer as _,
    de::{SeqAccess, Visitor},
};
use serde_json::value::RawValue;

use super::{
    body::{Body, Field},
    json,
};
use crate::catalog::Api;

/// Sent by Claude Code, Codex and `OpenCode`; the first one present wins.
const HEADERS: [&str; 7] = [
    "x-claude-code-session-id",
    "session-id",
    "session_id",
    "thread-id",
    "conversation_id",
    "x-session-id",
    "x-session-affinity",
];

/// SHA-256 of the session's name or opening. It has no `Debug`, because it may derive from prompts.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub struct SessionKey([u8; 32]);

impl SessionKey {
    pub fn find(api: Api, headers: &HeaderMap, body: &Body<'_>) -> Option<Self> {
        if matches!(api, Api::Completions | Api::Embeddings | Api::Rerank) {
            return None;
        }
        HEADERS
            .iter()
            .filter_map(|&name| headers.get(name))
            .map(HeaderValue::as_bytes)
            .find(|name| !name.is_empty())
            .or_else(|| {
                let key = body.get(Field::PromptCacheKey)?;
                (key.starts_with('"') && key != r#""""#).then_some(key.as_bytes())
            })
            .map(Self::named)
            .or_else(|| Self::of_opening(body))
    }

    pub(super) fn named(name: &[u8]) -> Self {
        let mut hash = Context::new(&SHA256);
        hash.update(name);
        Self::finish(hash)
    }

    /// The system prompt and every message up to the first one of the user, which chat APIs send
    /// again on each turn. Only roles and texts count, because clients move cache markers between
    /// turns. They are hashed as they are written in the JSON: quoted, so they cannot run into each
    /// other, and without decoding, so a lone surrogate does no harm.
    fn of_opening(body: &Body<'_>) -> Option<Self> {
        Self::of_opening_fast(body).unwrap_or_else(|Fallback| Self::of_opening_serde(body))
    }

    fn of_opening_with<E>(
        body: &Body<'_>,
        mut hash_texts: impl FnMut(&mut Context, &str) -> Result<bool, E>,
        scan_messages: impl FnOnce(&mut Context, &str) -> Result<bool, E>,
    ) -> Result<Option<Self>, E> {
        let mut hash = Context::new(&SHA256);
        for field in [Field::System, Field::Instructions] {
            if let Some(content) = body.get(field) {
                hash_texts(&mut hash, content)?;
            }
        }
        let Some(messages) = body.get(Field::Messages).or_else(|| body.get(Field::Input)) else {
            return Ok(None);
        };
        // Got to a user message with text. Without text, unrelated conversations would look the
        // same.
        let found = if messages.starts_with('"') {
            hash.update(USER.as_bytes());
            hash_texts(&mut hash, messages)?;
            true
        } else {
            scan_messages(&mut hash, messages)?
        };
        Ok(found.then(|| Self::finish(hash)))
    }

    /// Zero-allocation single-pass scanner; returns `Err(Fallback)` on escaped keys, duplicate
    /// `role`/`content`/`text` keys, tuple-array elements, or nesting past [`json::MAX_SKIP_DEPTH`]
    /// so the caller falls back to [`Self::of_opening_serde`].
    fn of_opening_fast(body: &Body<'_>) -> Result<Option<Self>, Fallback> {
        Self::of_opening_with(
            body,
            |hash, content| hash_texts_fast(hash, content).ok_or(Fallback),
            |hash, messages| {
                let mut found = false;
                scan_object_array(messages, |pos| {
                    let (is_user_text, flow) = scan_message(hash, messages, pos)?;
                    found = is_user_text;
                    Some(flow)
                })
                .ok_or(Fallback)?;
                Ok(found)
            },
        )
    }

    fn of_opening_serde(body: &Body<'_>) -> Option<Self> {
        let Ok(opening) = Self::of_opening_with::<std::convert::Infallible>(
            body,
            |hash, content| Ok(hash_texts(hash, content)),
            |hash, messages| Ok(serde_messages(hash, messages)),
        );
        opening
    }

    fn finish(hash: Context) -> Self {
        let mut key = [0; 32];
        key.copy_from_slice(hash.finish().as_ref());
        Self(key)
    }
}

const USER: &str = r#""user""#;

fn serde_messages(hash: &mut Context, messages: &str) -> bool {
    let mut found = false;
    // Items of the Responses API that are not messages have no role.
    for_each(messages, |next: Message<'_>| {
        let Some(role) = next.role.map(RawValue::get) else {
            return Continue(());
        };
        hash.update(role.as_bytes());
        let has_text = next
            .content
            .is_some_and(|content| hash_texts(hash, content.get()));
        found = role == USER && has_text;
        if role == USER {
            Break(())
        } else {
            Continue(())
        }
    });
    found
}

struct Fallback;

fn scan_message(
    hash: &mut Context,
    messages: &str,
    pos: &mut usize,
) -> Option<(bool, ControlFlow<()>)> {
    let mut role = None;
    let mut content = None;
    let mut seen = 0u8;
    scan_object(messages, pos, |key, value| {
        match key {
            b"role" if seen & 1 != 0 => return None,
            b"role" => {
                seen |= 1;
                role = (value != "null").then_some(value);
            }
            b"content" if seen & 2 != 0 => return None,
            b"content" => {
                seen |= 2;
                content = Some(value);
            }
            _ => {}
        }
        Some(())
    })?;
    let Some(role) = role else {
        return Some((false, Continue(())));
    };
    hash.update(role.as_bytes());
    let has_text = match content {
        Some(content) => hash_texts_fast(hash, content)?,
        None => false,
    };
    let is_user = role == USER;
    Some((
        is_user && has_text,
        if is_user { Break(()) } else { Continue(()) },
    ))
}

fn hash_texts_fast(hash: &mut Context, content: &str) -> Option<bool> {
    if content.starts_with('"') {
        hash.update(content.as_bytes());
        return Some(true);
    }
    let mut any = false;
    scan_object_array(content, |pos| {
        any |= hash_part_text(hash, content, pos)?;
        Some(Continue(()))
    })?;
    Some(any)
}

fn hash_part_text(hash: &mut Context, content: &str, pos: &mut usize) -> Option<bool> {
    let mut text = None;
    let mut seen = false;
    scan_object(content, pos, |key, value| {
        if key != b"text" {
            return Some(());
        }
        if seen {
            return None;
        }
        seen = true;
        text = value.starts_with('"').then_some(value);
        Some(())
    })?;
    let Some(text) = text else {
        return Some(false);
    };
    hash.update(text.as_bytes());
    Some(true)
}

fn scan_object_array(
    src: &str,
    mut on_object: impl FnMut(&mut usize) -> Option<ControlFlow<()>>,
) -> Option<()> {
    let bytes = src.as_bytes();
    if !bytes.starts_with(b"[") {
        return Some(());
    }
    let mut pos = 0;
    json::scan_delimited(bytes, &mut pos, b'[', b']', |pos| match bytes.get(*pos) {
        Some(&b'{') => on_object(pos),
        // `#[derive(Deserialize)]` accepts tuple arrays via `visit_seq`; fall back to serde.
        Some(&b'[') => None,
        _ => Some(Break(())),
    })
}

fn scan_object<'a>(
    src: &'a str,
    pos: &mut usize,
    mut on_field: impl FnMut(&'a [u8], &'a str) -> Option<()>,
) -> Option<()> {
    let bytes = src.as_bytes();
    json::scan_delimited(bytes, pos, b'{', b'}', |pos| {
        let key = json::scan_plain_key(bytes, pos)?;
        let v_start = *pos;
        json::skip_value(bytes, pos, json::MAX_SKIP_DEPTH)?;
        let value = src.get(v_start..*pos)?;
        on_field(key, value)?;
        Some(Continue(()))
    })
}

#[derive(Deserialize)]
struct Message<'a> {
    #[serde(borrow)]
    role: Option<&'a RawValue>,
    #[serde(borrow)]
    content: Option<&'a RawValue>,
}

/// Hashes a text or the texts of a list of parts. Returns whether there was any.
fn hash_texts(hash: &mut Context, content: &str) -> bool {
    #[derive(Deserialize)]
    struct Part<'a> {
        #[serde(borrow)]
        text: Option<&'a RawValue>,
    }

    let mut any = false;
    let mut add = |text: &str| {
        if text.starts_with('"') {
            hash.update(text.as_bytes());
            any = true;
        }
    };
    if content.starts_with('[') {
        for_each(content, |part: Part<'_>| {
            part.text.map(RawValue::get).into_iter().for_each(&mut add);
            Continue(())
        });
    } else {
        add(content);
    }
    any
}

/// Calls `item` for the items of a JSON list one at a time, so that none is kept, until it breaks or
/// an item is not a `T`.
fn for_each<'a, T: Deserialize<'a>>(list: &'a str, item: impl FnMut(T) -> ControlFlow<()>) {
    struct Items<T, F>(F, PhantomData<T>);

    impl<'de, T: Deserialize<'de>, F: FnMut(T) -> ControlFlow<()>> Visitor<'de> for Items<T, F> {
        type Value = ();

        fn expecting(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            formatter.write_str("a list")
        }

        fn visit_seq<A: SeqAccess<'de>>(mut self, mut items: A) -> Result<(), A::Error> {
            while let Some(next) = items.next_element()?
                && (self.0)(next).is_continue()
            {}
            Ok(())
        }
    }

    // An error tells only that the list was not read to its end.
    _ = serde_json::Deserializer::from_str(list).deserialize_seq(Items(item, PhantomData));
}

#[cfg(test)]
mod tests {
    use http::HeaderName;

    use super::*;

    /// `headers` have their own name as value.
    fn key(api: Api, headers: &[&'static str], fields: &str) -> Option<[u8; 32]> {
        let named = |&name| {
            (
                HeaderName::from_static(name),
                HeaderValue::from_static(name),
            )
        };
        find(api, &headers.iter().map(named).collect(), fields)
    }

    fn find(api: Api, headers: &HeaderMap, fields: &str) -> Option<[u8; 32]> {
        let json = bytes::Bytes::from(format!(r#"{{"model":"m",{fields}}}"#));
        let body = Body::parse(&json, api).unwrap_or_else(|error| panic!("{json:?}: {error}"));
        SessionKey::find(api, headers, &body).map(|key| key.0)
    }

    const HI: &str = r#""messages":[{"role":"user","content":"hi"}]"#;

    #[test]
    fn the_first_source_present_wins() {
        let cache_key = format!(r#""prompt_cache_key":"k",{HI}"#);
        let mut seen = vec![
            key(Api::Chat, &[], HI),
            key(Api::Chat, &[], &cache_key),
            key(Api::Chat, &[], &cache_key.replace(r#""k""#, r#""l""#)),
        ];
        // Written out, because the names and their order are the contract.
        let headers = [
            "x-claude-code-session-id",
            "session-id",
            "session_id",
            "thread-id",
            "conversation_id",
            "x-session-id",
            "x-session-affinity",
        ];
        // From the weakest header to the strongest: each one wins over all before it.
        for first in (0..headers.len()).rev() {
            let name = headers[first];
            let found = key(Api::Chat, &headers[first..], &cache_key);
            assert_eq!(found, key(Api::Chat, &[name], HI), "{name}");
            seen.push(found);
        }
        for (index, key) in seen.iter().enumerate() {
            assert!(key.is_some(), "{index}");
            assert!(!seen[..index].contains(key), "{index} repeats");
        }
    }

    #[test]
    fn unusable_names_are_passed_over() {
        let opening = key(Api::Chat, &[], HI);
        for unusable in ["null", r#""""#, "7"] {
            let fields = format!(r#""prompt_cache_key":{unusable},{HI}"#);
            assert_eq!(key(Api::Chat, &[], &fields), opening, "{unusable}");
        }
        let empty = HeaderName::from_static(HEADERS[0]);
        let headers = HeaderMap::from_iter([(empty, HeaderValue::from_static(""))]);
        assert_eq!(find(Api::Chat, &headers, HI), opening);
    }

    #[test]
    fn apis_without_a_conversation_have_no_session() {
        for api in Api::ALL {
            let expected = matches!(api, Api::Chat | Api::Responses | Api::Messages);
            assert_eq!(key(api, &HEADERS, HI).is_some(), expected, "{api:?}");
        }
    }

    #[test]
    fn a_growing_conversation_keeps_its_key() {
        for (api, opening, later) in [
            (
                Api::Chat,
                r#""messages":[{"role":"system","content":"s"},{"role":"user","content":"hi"}]"#,
                r#""temperature":1,"messages":[{"role":"system","content":"s"},{"role":"user","content":"hi"},{"role":"assistant","content":"yo"},{"role":"user","content":"more"}]"#,
            ),
            (
                Api::Messages,
                r#""system":[{"type":"text","text":"s","cache_control":{"type":"ephemeral"}}],"messages":[{"role":"user","content":[{"type":"text","text":"hi","cache_control":{"type":"ephemeral"}}]}]"#,
                r#""system":"s","messages":[{"role":"user","content":"hi"},{"role":"assistant","content":[]},{"role":"user","content":[{"type":"text","text":"more","cache_control":{"type":"ephemeral"}}]}]"#,
            ),
            (
                Api::Responses,
                r#""instructions":"s","input":"hi""#,
                r#""instructions":"s","input":[{"type":"reasoning","summary":[]},{"role":"user","content":[{"type":"input_text","text":"hi"}]},{"type":"function_call_output","output":"x"}]"#,
            ),
        ] {
            let first = key(api, &[], opening);
            assert!(first.is_some(), "{api:?}");
            assert_eq!(key(api, &[], later), first, "{api:?}");
        }
    }

    #[test]
    fn different_openings_have_different_keys() {
        let openings = [
            HI,
            r#""messages":[{"role":"user","content":"ho"}]"#,
            r#""system":"s","messages":[{"role":"user","content":"hi"}]"#,
            r#""system":"t","messages":[{"role":"user","content":"hi"}]"#,
            r#""messages":[{"role":"system","content":"s"},{"role":"user","content":"hi"}]"#,
            r#""messages":[{"role":"developer","content":"s"},{"role":"user","content":"hi"}]"#,
            r#""messages":[{"role":"user","content":[{"text":"h"},{"text":"i"}]}]"#,
            // Lone surrogates cannot be decoded.
            r#""messages":[{"role":"user","content":"a\ud800"}]"#,
            r#""messages":[{"role":"user","content":"b\ud800"}]"#,
        ];
        let keys = openings.map(|opening| key(Api::Chat, &[], opening));
        for (index, key) in keys.iter().enumerate() {
            assert!(key.is_some(), "{}", openings[index]);
            assert!(!keys[..index].contains(key), "{}", openings[index]);
        }
    }

    #[test]
    fn without_a_user_text_there_is_no_session() {
        for fields in [
            r#""n":1"#,
            r#""messages":null"#,
            r#""messages":[]"#,
            r#""messages":[7]"#,
            r#""messages":[{"role":"system","content":"s"}]"#,
            r#""messages":[{"role":"user","content":[{"type":"image_url"}]},{"role":"user","content":"hi"}]"#,
        ] {
            assert!(key(Api::Chat, &[], fields).is_none(), "{fields}");
        }
    }

    type DifferentialCase<'a> = (&'static str, Api, &'a str, bool, bool);

    const STATIC_CASES: &[DifferentialCase<'static>] = &[
        // (a) system + instructions + multi-turn messages (array & string, extra, no role)
        (
            "system_instructions_multiturn_messages",
            Api::Messages,
            r#""system":[{"type":"text","text":"sys","cache_control":{"type":"ephemeral"}}],"instructions":"inst","messages":[{"type":"reasoning","summary":[]},{"role":"assistant","content":[{"type":"text","text":"a"}]},{"role":"user","content":[{"type":"text","text":"u1","cache_control":{"type":"ephemeral"}}]},{"role":"assistant","content":"later"}]"#,
            true,
            true,
        ),
        (
            "responses_string_input_and_instructions",
            Api::Responses,
            r#""instructions":"inst","input":"hello""#,
            true,
            true,
        ),
        (
            "responses_tool_calls_without_role_before_user",
            Api::Responses,
            r#""instructions":[{"text":"i"}],"input":[{"type":"function_call","call_id":"1"},{"role":null,"content":"ignored"},{"role":"user","content":[{"type":"input_text","text":"hi"}]},{"role":"user","content":"later"}]"#,
            true,
            true,
        ),
        (
            "non_string_role_before_user",
            Api::Chat,
            r#""messages":[{"role":7,"content":"a"},{"role":"user","content":"hi"}]"#,
            true,
            true,
        ),
        (
            "ws_around_fields",
            Api::Chat,
            r#""system" : [ { "text" : "s" } ] , "messages" : [ { "role" : "user" , "content" : "hi" } ] "#,
            true,
            true,
        ),
        // (b) non-object elements mid-array stop early
        (
            "non_object_mid_messages_stops_before_user",
            Api::Chat,
            r#""messages":[{"role":"assistant","content":"a"},7,{"role":"user","content":"hi"}]"#,
            true,
            false,
        ),
        (
            "non_object_mid_parts_stops_and_keeps_prior_text",
            Api::Chat,
            r#""messages":[{"role":"user","content":[{"text":"a"},null,{"text":"b"}]}]"#,
            true,
            true,
        ),
        (
            "non_object_first_part_yields_no_text",
            Api::Chat,
            r#""messages":[{"role":"user","content":["a",{"text":"b"}]}]"#,
            true,
            false,
        ),
        (
            "non_object_mid_system_stops_early",
            Api::Messages,
            r#""system":[{"text":"s1"},true,{"text":"s2"}],"messages":[{"role":"user","content":"hi"}]"#,
            true,
            true,
        ),
        // (c) duplicate role/content/text keys match serde_json (cold fallback / abort);
        // duplicate unknown keys stay on the fast path
        (
            "dup_role_user_then_assistant_aborts",
            Api::Chat,
            r#""messages":[{"role":"user","role":"assistant","content":"a"},{"role":"user","content":"hi"}]"#,
            false,
            false,
        ),
        (
            "dup_role_assistant_then_user_aborts",
            Api::Chat,
            r#""messages":[{"role":"assistant","role":"user","content":"hi"},{"role":"user","content":"later"}]"#,
            false,
            false,
        ),
        (
            "dup_role_user_then_null_aborts",
            Api::Chat,
            r#""messages":[{"role":"user","role":null,"content":"skip"},{"role":"user","content":"hi"}]"#,
            false,
            false,
        ),
        (
            "dup_role_null_then_user_aborts",
            Api::Chat,
            r#""messages":[{"role":null,"role":"user","content":"hi"}]"#,
            false,
            false,
        ),
        (
            "dup_content_aborts",
            Api::Chat,
            r#""messages":[{"role":"user","content":"first","content":"second"}]"#,
            false,
            false,
        ),
        (
            "dup_text_aborts",
            Api::Chat,
            r#""messages":[{"role":"user","content":[{"text":"first","text":"second"}]}]"#,
            false,
            false,
        ),
        (
            "dup_text_second_part_keeps_first",
            Api::Chat,
            r#""messages":[{"role":"user","content":[{"text":"first"},{"text":"a","text":"b"}]}]"#,
            false,
            true,
        ),
        (
            "dup_text_string_then_null_aborts",
            Api::Chat,
            r#""messages":[{"role":"user","content":[{"text":"first","text":null}]}]"#,
            false,
            false,
        ),
        (
            "dup_text_string_then_number_aborts",
            Api::Chat,
            r#""messages":[{"role":"user","content":[{"text":"first","text":123}]}]"#,
            false,
            false,
        ),
        (
            "dup_unknown_keys_fast",
            Api::Chat,
            r#""messages":[{"extra":1,"extra":2,"role":"user","content":"hi"}]"#,
            true,
            true,
        ),
        // (d) escaped keys (fallback) and escaped string values (fast)
        (
            "escaped_role_and_content_keys",
            Api::Chat,
            r#""messages":[{"\u0072ole":"user","\u0063ontent":"hi"}]"#,
            false,
            true,
        ),
        (
            "escaped_text_key_in_part",
            Api::Chat,
            r#""messages":[{"role":"user","content":[{"\u0074ext":"hi"}]}]"#,
            false,
            true,
        ),
        (
            "escaped_text_key_in_system",
            Api::Messages,
            r#""system":[{"\u0074ext":"s"}],"messages":[{"role":"user","content":"hi"}]"#,
            false,
            true,
        ),
        (
            "escaped_quotes_backslashes_lone_surrogates",
            Api::Chat,
            r#""system":"s\"\\\/\n\ud800","messages":[{"role":"user","content":"a\"b\\c\udfff\u00e9"}]"#,
            true,
            true,
        ),
        // (e) empty/non-string text/content
        (
            "empty_string_content_and_text",
            Api::Chat,
            r#""system":"","messages":[{"role":"user","content":[{"text":""}]}]"#,
            true,
            true,
        ),
        (
            "empty_string_messages_input",
            Api::Responses,
            r#""input":"""#,
            true,
            true,
        ),
        (
            "non_string_content_and_text_ignored",
            Api::Chat,
            r#""system":123,"instructions":{"text":"x"},"messages":[{"role":"user","content":[{"text":null},{"text":42},{"text":{}},{"text":[]},{"text":true}]}]"#,
            true,
            false,
        ),
        // (f) tuple-array elements accepted by serde_json `#[derive(Deserialize)]` (fallback)
        (
            "tuple_msg_user_hi",
            Api::Chat,
            r#""messages":[["user","hi"]]"#,
            false,
            true,
        ),
        (
            "tuple_msg_empty_then_user",
            Api::Chat,
            r#""messages":[[],{"role":"user","content":"hi"}]"#,
            false,
            false,
        ),
        (
            "tuple_msg_assistant_then_user",
            Api::Chat,
            r#""messages":[["assistant","a"],{"role":"user","content":"hi"}]"#,
            false,
            true,
        ),
        (
            "tuple_part_in_content",
            Api::Chat,
            r#""messages":[{"role":"user","content":[["hi"]]}]"#,
            false,
            true,
        ),
        (
            "tuple_part_in_system",
            Api::Messages,
            r#""system":[["s"]],"messages":[{"role":"user","content":"hi"}]"#,
            false,
            true,
        ),
        (
            "tuple_msg_with_array_content",
            Api::Chat,
            r#""messages":[["user",[{"text":"hi"}]]]"#,
            false,
            true,
        ),
        (
            "tuple_msg_role_null",
            Api::Chat,
            r#""messages":[[null,"a"],{"role":"user","content":"hi"}]"#,
            false,
            true,
        ),
        (
            "tuple_msg_with_escaped_after",
            Api::Chat,
            r#""messages":[["assistant","a"],{"\u0072ole":"user","content":"hi"}]"#,
            false,
            true,
        ),
        (
            "tuple_in_content_after_text",
            Api::Chat,
            r#""messages":[{"role":"user","content":[{"text":"a"},["b"]]}]"#,
            false,
            true,
        ),
        (
            "tuple_then_dup_key",
            Api::Chat,
            r#""messages":[["assistant","a"],{"role":"user","role":"assistant","content":"hi"}]"#,
            false,
            false,
        ),
    ];

    const PLAIN_EQUIVALENTS: &[(&str, Api, &str, &str)] = &[
        (
            "escaped role/content equals plain",
            Api::Chat,
            r#""messages":[{"\u0072ole":"user","\u0063ontent":"hi"}]"#,
            HI,
        ),
        (
            "escaped text equals plain",
            Api::Chat,
            r#""messages":[{"role":"user","content":[{"\u0074ext":"hi"}]}]"#,
            r#""messages":[{"role":"user","content":[{"text":"hi"}]}]"#,
        ),
        (
            "duplicate text in second part keeps only first part",
            Api::Chat,
            r#""messages":[{"role":"user","content":[{"text":"first"},{"text":"a","text":"b"}]}]"#,
            r#""messages":[{"role":"user","content":[{"text":"first"}]}]"#,
        ),
        (
            "duplicate unknown keys match plain",
            Api::Chat,
            r#""messages":[{"extra":1,"extra":2,"role":"user","content":"hi"}]"#,
            HI,
        ),
        (
            "tuple msg matches plain object",
            Api::Chat,
            r#""messages":[["user","hi"]]"#,
            HI,
        ),
        (
            "tuple assistant msg matches plain object",
            Api::Chat,
            r#""messages":[["assistant","a"],{"role":"user","content":"hi"}]"#,
            r#""messages":[{"role":"assistant","content":"a"},{"role":"user","content":"hi"}]"#,
        ),
        (
            "tuple part in content matches plain object",
            Api::Chat,
            r#""messages":[{"role":"user","content":[["hi"]]}]"#,
            r#""messages":[{"role":"user","content":[{"text":"hi"}]}]"#,
        ),
        (
            "tuple part in system matches plain object",
            Api::Messages,
            r#""system":[["s"]],"messages":[{"role":"user","content":"hi"}]"#,
            r#""system":[{"text":"s"}],"messages":[{"role":"user","content":"hi"}]"#,
        ),
        (
            "tuple in content after text matches plain object",
            Api::Chat,
            r#""messages":[{"role":"user","content":[{"text":"a"},["b"]]}]"#,
            r#""messages":[{"role":"user","content":[{"text":"a"},{"text":"b"}]}]"#,
        ),
        (
            "tuple msg with escaped after matches plain object",
            Api::Chat,
            r#""messages":[["assistant","a"],{"\u0072ole":"user","content":"hi"}]"#,
            r#""messages":[{"role":"assistant","content":"a"},{"role":"user","content":"hi"}]"#,
        ),
    ];

    fn assert_differential_case(
        (name, api, fields, expect_fast, expect_some): DifferentialCase<'_>,
    ) {
        let json = bytes::Bytes::from(format!(r#"{{"model":"m",{fields}}}"#));
        let body = Body::parse(&json, api).unwrap_or_else(|err| panic!("{name}: {err}"));
        let fast = SessionKey::of_opening_fast(&body);
        assert_eq!(fast.is_ok(), expect_fast, "{name}: expect_fast");
        let actual = SessionKey::of_opening(&body).map(|k| k.0);
        let reference = SessionKey::of_opening_serde(&body).map(|k| k.0);
        assert_eq!(actual, reference, "{name}: parity with serde");
        assert_eq!(actual.is_some(), expect_some, "{name}: is_some");
    }

    #[test]
    fn fast_scanner_matches_serde_reference() {
        let deep_ok = format!("{}{}", "[".repeat(64), "]".repeat(64));
        let deep_fallback = format!("{}{}", "[".repeat(65), "]".repeat(65));
        let msg_deep_ok = format!(
            r#""messages":[{{"role":"assistant","extra":{deep_ok},"content":"a"}},{{"role":"user","content":"hi"}}]"#
        );
        let msg_deep_fallback = format!(
            r#""messages":[{{"role":"assistant","extra":{deep_fallback},"content":"a"}},{{"role":"user","content":"hi"}}]"#
        );
        let sys_deep_fallback = format!(
            r#""system":[{{"extra":{deep_fallback},"text":"s"}}],"messages":[{{"role":"user","content":"hi"}}]"#
        );
        let part_deep_fallback = format!(
            r#""messages":[{{"role":"user","content":[{{"extra":{deep_fallback},"text":"hi"}}]}}]"#
        );

        for &case in STATIC_CASES {
            assert_differential_case(case);
        }
        for case in [
            (
                "ignored_field_depth_64_fast",
                Api::Chat,
                msg_deep_ok.as_str(),
                true,
                true,
            ),
            (
                "ignored_field_depth_65_fallback",
                Api::Chat,
                msg_deep_fallback.as_str(),
                false,
                true,
            ),
            (
                "system_ignored_field_depth_65_fallback",
                Api::Messages,
                sys_deep_fallback.as_str(),
                false,
                true,
            ),
            (
                "part_ignored_field_depth_65_fallback",
                Api::Chat,
                part_deep_fallback.as_str(),
                false,
                true,
            ),
        ] {
            assert_differential_case(case);
        }

        for &(name, api, actual_fields, plain_fields) in PLAIN_EQUIVALENTS {
            assert_eq!(
                key(api, &[], actual_fields),
                key(api, &[], plain_fields),
                "{name}"
            );
        }
        assert_eq!(
            key(Api::Chat, &[], &msg_deep_fallback),
            key(Api::Chat, &[], &msg_deep_ok),
            "depth 65 ignored field equals depth 64"
        );
    }
}
