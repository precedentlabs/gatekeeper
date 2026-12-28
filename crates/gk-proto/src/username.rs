//! The username rule.

use crate::JOIN_USER;

/// Whether `name` is `[a-z0-9._-]{1,32}` and not the reserved `join`.
pub fn is_valid(name: &str) -> bool {
    (1..=32).contains(&name.len())
        && name != JOIN_USER
        && name
            .bytes()
            .all(|b| matches!(b, b'a'..=b'z' | b'0'..=b'9' | b'.' | b'_' | b'-'))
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
}
