//! The invite an admin hands to a user: `gk2_` + base64url of a small JSON object.

use std::borrow::Cow;

use aws_lc_rs::digest;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use russh::keys::ssh_key::Fingerprint;
use serde::{Deserialize, Serialize};

use crate::{display, login, username};

const PREFIX: &str = "gk2_";
/// Of invites from before there were tenants.
const OLD_PREFIX: &str = "gk1_";

/// Where to connect, whom to trust and the one-time code that registers a key.
///
/// Holds a secret, so it has no `Debug`.
pub struct Invite {
    pub host: String,
    pub port: u16,
    /// SHA-512 fingerprint of the server's host key.
    pub fingerprint: Fingerprint,
    /// The tenant's slug, or [`login::SERVICE`].
    pub tenant: String,
    pub code: [u8; 32],
    pub kind: InviteFor,
}

/// Whom an invite is for.
pub enum InviteFor {
    Person {
        username: String,
        is_admin: bool,
    },
    /// Whoever takes one of its seats, as a new user who says who they are.
    Seat,
}

/// Never carries the input, because that contains the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InviteError {
    #[error("this is not a GateKeeper invite: it must start with {PREFIX}")]
    Prefix,
    #[error("this invite is from an older version of GateKeeper, ask for a new one")]
    Old,
    #[error("the invite is damaged or incomplete, copy it again")]
    Malformed,
}

#[derive(Serialize, Deserialize)]
struct Wire<'a> {
    #[serde(rename = "h")]
    host: Cow<'a, str>,
    #[serde(rename = "p")]
    port: u16,
    #[serde(rename = "f")]
    fingerprint: Cow<'a, str>,
    #[serde(rename = "t")]
    tenant: Cow<'a, str>,
    #[serde(rename = "c")]
    code: Cow<'a, str>,
    /// With `is_admin` for one person, without both for seats.
    #[serde(rename = "u", skip_serializing_if = "Option::is_none")]
    username: Option<Cow<'a, str>>,
    #[serde(rename = "a", skip_serializing_if = "Option::is_none")]
    is_admin: Option<bool>,
}

impl Invite {
    /// Whether it registers an admin key.
    pub const fn is_admin(&self) -> bool {
        matches!(self.kind, InviteFor::Person { is_admin: true, .. })
    }

    /// The login that it is for; `None` if it is for whoever takes a seat.
    pub fn login(&self) -> Option<String> {
        match &self.kind {
            InviteFor::Person { username, .. } => Some(login::format(&self.tenant, username)),
            InviteFor::Seat => None,
        }
    }

    #[expect(
        clippy::expect_used,
        reason = "strings, a number and a flag always serialise"
    )]
    pub fn encode(&self) -> String {
        let (username, is_admin) = match &self.kind {
            InviteFor::Person { username, is_admin } => (Some(username.into()), Some(*is_admin)),
            InviteFor::Seat => (None, None),
        };
        let json = serde_json::to_vec(&Wire {
            host: self.host.as_str().into(),
            port: self.port,
            fingerprint: self.fingerprint.to_string().into(),
            tenant: self.tenant.as_str().into(),
            code: URL_SAFE_NO_PAD.encode(self.code).into(),
            username,
            is_admin,
        })
        .expect("strings, a number and a flag always serialise");
        let mut invite = PREFIX.to_owned();
        URL_SAFE_NO_PAD.encode_string(json, &mut invite);
        invite
    }

    /// Reads a pasted invite; surrounding white space is ignored.
    pub fn decode(invite: &str) -> Result<Self, InviteError> {
        let invite = invite.trim();
        if invite.starts_with(OLD_PREFIX) {
            return Err(InviteError::Old);
        }
        let encoded = invite.strip_prefix(PREFIX).ok_or(InviteError::Prefix)?;
        Self::from_json(encoded).ok_or(InviteError::Malformed)
    }

    fn from_json(encoded: &str) -> Option<Self> {
        let json = URL_SAFE_NO_PAD.decode(encoded).ok()?;
        let wire: Wire<'_> = serde_json::from_slice(&json).ok()?;
        let fingerprint: Fingerprint = wire.fingerprint.parse().ok()?;
        if !fingerprint.is_sha512()
            || !(wire.tenant == login::SERVICE || username::is_valid_slug(&wire.tenant))
            || !is_valid_address(&wire.host, wire.port)
        {
            return None;
        }
        let kind = match (wire.username, wire.is_admin) {
            (Some(username), Some(is_admin)) if username::is_valid(&username) => {
                InviteFor::Person {
                    username: username.into_owned(),
                    is_admin,
                }
            }
            (None, None) => InviteFor::Seat,
            _ => return None,
        };
        Some(Self {
            host: wire.host.into_owned(),
            port: wire.port,
            fingerprint,
            tenant: wire.tenant.into_owned(),
            code: URL_SAFE_NO_PAD
                .decode(wire.code.as_bytes())
                .ok()?
                .try_into()
                .ok()?,
            kind,
        })
    }
}

/// Whether an invite can carry the address: something to connect to that is safe to print.
pub fn is_valid_address(host: &str, port: u16) -> bool {
    let is_bad = |c: char| display::is_unsafe(c) || c.is_whitespace();
    port != 0 && !host.is_empty() && !host.contains(is_bad)
}

/// What the server stores instead of the code: its SHA-384.
pub fn code_hash(code: &[u8; 32]) -> [u8; 48] {
    let mut hash = [0; 48];
    hash.copy_from_slice(digest::digest(&digest::SHA384, code).as_ref());
    hash
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA512: &str = "SHA512:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const SHA256: &str = "SHA256:AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA";
    const CODE: &str = "BwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwc"; // 32 bytes of 7

    fn invite(json: &str) -> String {
        format!("gk2_{}", URL_SAFE_NO_PAD.encode(json))
    }

    fn json(port: &str, fingerprint: &str, username: &str, code: &str) -> String {
        format!(
            r#"{{"h":"gate.example","p":{port},"f":"{fingerprint}","t":"acme","c":"{code}","u":"{username}","a":true}}"#
        )
    }

    #[test]
    fn encodes_the_documented_format_and_reads_it_back() {
        let person = json("2222", SHA512, "alice", CODE);
        let expected = invite(&person);
        let decoded = Invite::decode(&format!(" {expected}\n")).expect("a valid invite");
        assert_eq!(decoded.host, "gate.example");
        assert_eq!(decoded.port, 2222);
        assert_eq!(decoded.fingerprint.to_string(), SHA512);
        assert_eq!(decoded.tenant, "acme");
        assert_eq!(decoded.code, [7; 32]);
        assert!(
            matches!(&decoded.kind, InviteFor::Person { username, is_admin: true } if username == "alice")
        );
        assert!(decoded.is_admin());
        assert_eq!(decoded.login().as_deref(), Some("acme/alice"));
        assert_eq!(decoded.encode(), expected);

        let expected = invite(&person.replace(r#","u":"alice","a":true"#, ""));
        let decoded = Invite::decode(&expected).expect("a valid seat code");
        assert!(matches!(decoded.kind, InviteFor::Seat));
        assert!(!decoded.is_admin());
        assert_eq!(decoded.login(), None);
        assert_eq!(decoded.encode(), expected);
    }

    #[test]
    fn malformed_invites_are_errors() {
        let good = invite(&json("2222", SHA512, "alice", CODE));
        let with_host =
            |host| invite(&json("2222", SHA512, "alice", CODE).replace("gate.example", host));
        let of_tenant = |slug| invite(&json("2222", SHA512, "alice", CODE).replace("acme", slug));
        let without = |field| invite(&json("2222", SHA512, "alice", CODE).replace(field, ""));
        assert!(Invite::decode(&of_tenant("service")).is_ok());
        for end in 0..good.len() {
            assert!(Invite::decode(&good[..end]).is_err(), "cut at {end}");
        }
        for (case, input, error) in [
            (
                "other prefix",
                good.replacen("gk2_", "gk3_", 1),
                InviteError::Prefix,
            ),
            (
                "from before tenants",
                format!(" {}", good.replacen("gk2_", "gk1_", 1)),
                InviteError::Old,
            ),
            ("no slug", of_tenant("-acme"), InviteError::Malformed),
            ("reserved slug", of_tenant("join"), InviteError::Malformed),
            ("no prefix", good[4..].to_owned(), InviteError::Prefix),
            ("not base64", "gk2_!!!".to_owned(), InviteError::Malformed),
            ("not JSON", invite("hello"), InviteError::Malformed),
            (
                "missing field",
                invite(r#"{"h":"gate.example","p":2222}"#),
                InviteError::Malformed,
            ),
            (
                "a flag without a username",
                without(r#","u":"alice""#),
                InviteError::Malformed,
            ),
            (
                "a username without a flag",
                without(r#","a":true"#),
                InviteError::Malformed,
            ),
            (
                "port too large",
                invite(&json("65536", SHA512, "alice", CODE)),
                InviteError::Malformed,
            ),
            (
                "port 0",
                invite(&json("0", SHA512, "alice", CODE)),
                InviteError::Malformed,
            ),
            ("no host", with_host(""), InviteError::Malformed),
            ("blank host", with_host(" "), InviteError::Malformed),
            (
                "escape sequence in the host",
                with_host(r"a\u001b[2Jb"),
                InviteError::Malformed,
            ),
            (
                "invisible character in the host",
                with_host("gate\u{200b}.example"),
                InviteError::Malformed,
            ),
            (
                "reordered host",
                with_host("\u{202e}gate.example"),
                InviteError::Malformed,
            ),
            (
                "SHA-256 fingerprint",
                invite(&json("2222", SHA256, "alice", CODE)),
                InviteError::Malformed,
            ),
            (
                "reserved username",
                invite(&json("2222", SHA512, "join", CODE)),
                InviteError::Malformed,
            ),
            (
                "short code",
                invite(&json("2222", SHA512, "alice", "BwcH")),
                InviteError::Malformed,
            ),
        ] {
            assert_eq!(Invite::decode(&input).err(), Some(error), "{case}");
        }
    }

    #[test]
    fn code_hash_is_sha384() {
        // head -c 32 /dev/zero | openssl dgst -sha384 -binary | basenc --base64url
        assert_eq!(
            URL_SAFE_NO_PAD.encode(code_hash(&[0; 32])),
            "o4__S6JsFeSsnN6MAxA6yJCA_UdUX96URsjxknKeq3vQOk1cMYf3X-KnGw7lCkpA"
        );
    }
}
