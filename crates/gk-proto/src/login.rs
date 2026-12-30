//! Login names, `<realm>/<name>`: a tenant's slug or [`SERVICE`], and a username in that realm.

use crate::username;

/// The realm of the service admins. No tenant has it as its slug.
pub const SERVICE: &str = "service";

/// The realm and the name in `login`; `None` unless both follow the username rule.
pub fn parse(login: &str) -> Option<(&str, &str)> {
    let (realm, name) = login.split_once('/')?;
    (username::is_valid(realm) && username::is_valid(name)).then_some((realm, name))
}

/// The login of `name` in `realm`.
pub fn format(realm: &str, name: &str) -> String {
    format!("{realm}/{name}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_login_is_two_usernames() {
        let longest = "a".repeat(32);
        let too_long = "a".repeat(33);
        for (login, expected) in [
            ("acme/alice".to_owned(), Some(("acme", "alice"))),
            ("service/anna".to_owned(), Some((SERVICE, "anna"))),
            (
                format!("{longest}/{longest}"),
                Some((longest.as_str(), longest.as_str())),
            ),
            (format!("{too_long}/alice"), None),
            (format!("acme/{too_long}"), None),
            (String::new(), None),
            ("alice".to_owned(), None),
            ("/alice".to_owned(), None),
            ("acme/".to_owned(), None),
            ("acme//alice".to_owned(), None),
            ("acme/alice/bob".to_owned(), None),
            ("join/alice".to_owned(), None),
            ("acme/join".to_owned(), None),
            ("Acme/alice".to_owned(), None),
        ] {
            assert_eq!(parse(&login), expected, "{login:?}");
        }
    }

    #[test]
    fn a_formatted_login_parses_back() {
        assert_eq!(parse(&format("acme", "alice")), Some(("acme", "alice")));
    }
}
