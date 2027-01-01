//! Who may continue a stored response. Unless their provider requires user tokens, all users share
//! the upstream's key, so the upstream itself would let anyone go on with anyone's conversation.

use std::{borrow::Cow, time::Duration};

use moka::sync::Cache;
use serde::Deserialize;

use super::body::{Body, Field};
use crate::{
    catalog::{Model, Route},
    error::ApiError,
};

const MAX_RESPONSES: u64 = 100_000;
const MAX_AGE: Duration = Duration::from_hours(24);
/// Bytes. Real ids have less than 100.
const MAX_ID: usize = 256;

/// The owners of the responses that passed through lately.
pub struct Responses(Cache<Box<str>, Owner>);

#[derive(Clone, Copy)]
struct Owner {
    user: i64,
    /// The only one that has the response.
    endpoint: EndpointKey,
    /// Input and output, reported or else estimated.
    tokens: u64,
}

/// An endpoint of the tenant or of the service, whose ids may be the same. An own endpoint can give
/// out any id for a response, also that of another tenant's at the service.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EndpointKey {
    pub global: bool,
    pub id: i64,
}

impl EndpointKey {
    /// `route` is one of the model's.
    pub(super) fn new(model: &Model, route: &Route) -> Self {
        Self {
            global: model.global.is_some(),
            id: route.endpoint.id,
        }
    }
}

impl Default for Responses {
    fn default() -> Self {
        Self(
            Cache::builder()
                .max_capacity(MAX_RESPONSES)
                .time_to_live(MAX_AGE)
                .build(),
        )
    }
}

impl Responses {
    /// An id that already belongs to another user stays with that one.
    /// Returns whether the entry was inserted or updated.
    pub(super) fn insert(&self, id: &str, user: i64, endpoint: EndpointKey, tokens: u64) -> bool {
        if id.len() > MAX_ID {
            return false;
        }
        let own = || Owner {
            user,
            endpoint,
            tokens,
        };
        let entry = self.0.entry(id.into());
        let saved = entry.or_insert_with_if(own, |owner| owner.user == user);
        saved.value().user == user
    }

    /// The endpoint that has the response, and its tokens, if it belongs to the user.
    pub(super) fn get(&self, id: &str, user: i64) -> Option<(EndpointKey, u64)> {
        let owner = self.0.get(id)?;
        (owner.user == user).then_some((owner.endpoint, owner.tokens))
    }
}

/// The response that a request continues. Refuses other ways to use what is stored upstream.
pub(super) fn previous_id<'a>(body: &Body<'a>) -> Result<Option<Cow<'a, str>>, ApiError> {
    let given = |field| {
        let value = body.get(field)?;
        (value != "null").then_some(value)
    };
    // Whatever is not plainly off, because a server may read `"true"` or 1 as on.
    if given(Field::Background).is_some_and(|value| value != "false") {
        return Err(ApiError::UnsupportedParameter("background"));
    }
    if given(Field::Conversation).is_some() {
        return Err(ApiError::UnsupportedParameter("conversation"));
    }
    given(Field::PreviousResponseId)
        .map(|id| serde_json::from_str(id).map_err(|_| ApiError::PreviousResponseNotFound))
        .transpose()
}

/// The id of the response in an answer or a stream event.
pub(super) fn id(data: &[u8]) -> Option<Cow<'_, str>> {
    #[derive(Deserialize)]
    struct Named<'a> {
        #[serde(borrow)]
        id: Option<Cow<'a, str>>,
    }
    #[derive(Deserialize)]
    struct Answer<'a> {
        #[serde(borrow)]
        response: Option<Named<'a>>,
        #[serde(borrow)]
        id: Option<Cow<'a, str>>,
    }

    let answer: Answer<'_> = serde_json::from_slice(data).ok()?;
    answer.response.map_or(answer.id, |response| response.id)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::Api;

    #[test]
    fn only_own_responses_can_be_continued() {
        let responses = Responses::default();
        let [seven, eight] = [7, 8].map(|id| EndpointKey { global: false, id });
        assert!(responses.insert("resp_1", 1, seven, 5));
        assert_eq!(responses.get("resp_1", 1), Some((seven, 5)));
        assert_eq!(responses.get("resp_1", 2), None);
        assert_eq!(responses.get("resp_2", 1), None);
        assert!(!responses.insert("resp_1", 2, eight, 6));
        assert_eq!(responses.get("resp_1", 2), None, "it is taken");
        assert_eq!(responses.get("resp_1", 1), Some((seven, 5)));
        assert!(responses.insert("resp_1", 1, eight, 7));
        assert_eq!(responses.get("resp_1", 1), Some((eight, 7)));
        let long = "x".repeat(MAX_ID + 1);
        assert!(!responses.insert(&long, 1, seven, 5));
        assert_eq!(responses.get(&long, 1), None, "too long to keep");
    }

    #[test]
    fn stored_state_is_used_only_through_the_previous_response() {
        for (fields, expected) in [
            (r#""n":1"#, Ok(None)),
            (r#""previous_response_id":null"#, Ok(None)),
            (r#""background":false,"conversation":null"#, Ok(None)),
            (r#""background":null"#, Ok(None)),
            (r#""previous_response_id":"r\u0031""#, Ok(Some("r1"))),
            (
                r#""previous_response_id":7"#,
                Err("previous_response_not_found"),
            ),
            (r#""background":true"#, Err("unsupported_parameter")),
            (r#""background":"true""#, Err("unsupported_parameter")),
            (r#""conversation":"conv_1""#, Err("unsupported_parameter")),
            (
                r#""conversation":{"id":"conv_1"}"#,
                Err("unsupported_parameter"),
            ),
        ] {
            let json = bytes::Bytes::from(format!(r#"{{"model":"m",{fields}}}"#));
            let body = Body::parse(&json, Api::Responses).unwrap_or_else(|e| panic!("{e}"));
            let previous = previous_id(&body);
            let previous = previous.as_ref().map(Option::as_deref);
            assert_eq!(
                previous.map_err(|e| e.status_and_code().1),
                expected,
                "{fields}"
            );
        }
    }

    #[test]
    fn ids_are_found_in_answers_and_events() {
        for (json, expected) in [
            (r#"{"id":"r","output":[{"id":"item"}]}"#, Some("r")),
            (
                r#"{"type":"response.created","response":{"id":"r"}}"#,
                Some("r"),
            ),
            (
                r#"{"type":"response.output_text.delta","item_id":"i"}"#,
                None,
            ),
            ("[DONE]", None),
        ] {
            assert_eq!(id(json.as_bytes()).as_deref(), expected, "{json}");
        }
    }
}
