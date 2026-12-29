//! The rule for the secrets that are sent upstream: API keys and user tokens.

use http::HeaderValue;

use crate::error::ApiError;

/// Longest secret, in bytes.
const MAX_LEN: usize = 8192;

/// The secret without surrounding white space: not empty, at most [`MAX_LEN`] bytes, and valid in a
/// header value, the only place it ever goes.
pub(super) fn valid(text: &str) -> Result<&str, ApiError> {
    let text = text.trim();
    let is_valid = !text.is_empty() && text.len() <= MAX_LEN && HeaderValue::from_str(text).is_ok();
    is_valid.then_some(text).ok_or(ApiError::InvalidRequest(
        "A key or token is empty, too long or has characters that cannot be sent.",
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn secrets() {
        let longest = "k".repeat(MAX_LEN);
        let too_long = "k".repeat(MAX_LEN + 1);
        for (given, valid) in [
            (" sk-1 ", Some("sk-1")),
            ("sk with space", Some("sk with space")),
            (longest.as_str(), Some(longest.as_str())),
            (too_long.as_str(), None),
            ("", None),
            (" \t ", None),
            ("a\nb", None),
            ("a\rb", None),
            ("a\0b", None),
            ("a\u{7f}b", None),
        ] {
            assert_eq!(super::valid(given).ok(), valid, "{given:?}");
        }
    }
}
