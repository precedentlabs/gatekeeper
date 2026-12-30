//! The username rule.

use crate::{JOIN_USER, login};

/// [`is_valid`] in words, for people.
pub const RULE: &str = "A username has 1 to 32 characters: a-z, 0-9, dot, hyphen and underscore. \
                        The name join is reserved.";

/// Whether `name` is `[a-z0-9._-]{1,32}` and not the reserved `join`.
pub fn is_valid(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name != JOIN_USER
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
}

/// [`is_valid_slug`] in words, for people.
pub const SLUG_RULE: &str = "A short name has 1 to 32 characters: a-z, 0-9, dot, hyphen and \
                             underscore, with a letter or digit first. The names join and service \
                             are reserved.";

/// Whether `s` may name a tenant: a username that starts with a letter or digit, because it is a
/// segment of web addresses, and is not [`login::SERVICE`].
pub fn is_valid_slug(s: &str) -> bool {
    s.starts_with(|c: char| c.is_ascii_alphanumeric()) && s != login::SERVICE && is_valid(s)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn username_rule() {
        let longest = "a".repeat(32);
        let too_long = "a".repeat(33);
        for (name, valid) in [
            ("alice", true),
            ("a", true),
            ("a.b_c-9", true),
            ("joiner", true),
            (longest.as_str(), true),
            (too_long.as_str(), false),
            ("", false),
            ("join", false),
            ("Alice", false),
            ("al ice", false),
            ("al/ice", false),
            ("älice", false),
        ] {
            assert_eq!(is_valid(name), valid, "{name:?}");
        }
    }

    #[test]
    fn a_slug_is_a_username_fit_for_a_tenant_address() {
        for (slug, valid) in [
            ("acme", true),
            ("9-a.b_", true),
            ("services", true),
            ("", false),
            (".", false),
            ("..", false),
            ("-a", false),
            ("_a", false),
            ("service", false),
            ("join", false),
            ("Acme", false),
        ] {
            assert_eq!(is_valid_slug(slug), valid, "{slug:?}");
        }
    }
}
