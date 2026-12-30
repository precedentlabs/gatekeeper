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

use super::body::{Body, Field};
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
        let mut hash = Context::new(&SHA256);
        for field in [Field::System, Field::Instructions] {
            if let Some(content) = body.get(field) {
                hash_texts(&mut hash, content);
            }
        }
        let messages = body
            .get(Field::Messages)
            .or_else(|| body.get(Field::Input))?;
        // Got to a user message with text. Without text, unrelated conversations would look the
        // same.
        let mut found = false;
        let mut message = |role: &str, content: Option<&str>| {
            hash.update(role.as_bytes());
            let has_text = content.is_some_and(|content| hash_texts(&mut hash, content));
            found = role == USER && has_text;
            if role == USER {
                Break(())
            } else {
                Continue(())
            }
        };
        if messages.starts_with('"') {
            _ = message(USER, Some(messages));
        } else {
            // Items of the Responses API that are not messages have no role.
            for_each(messages, |next: Message<'_>| {
                let content = next.content.map(RawValue::get);
                next.role
                    .map_or(Continue(()), |role| message(role.get(), content))
            });
        }
        found.then(|| Self::finish(hash))
    }

    fn finish(hash: Context) -> Self {
        let mut key = [0; 32];
        key.copy_from_slice(hash.finish().as_ref());
        Self(key)
    }
}

const USER: &str = r#""user""#;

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
}
