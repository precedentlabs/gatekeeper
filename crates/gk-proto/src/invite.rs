//! The invite an admin hands to a user: `gk1_` + base64url of a small JSON object.

use std::borrow::Cow;

use aws_lc_rs::digest;
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use russh::keys::ssh_key::Fingerprint;
use serde::{Deserialize, Serialize};

use crate::{display, username};

const PREFIX: &str = "gk1_";

/// Where to connect, whom to trust and the one-time code that registers a key.
///
/// Holds a secret, so it has no `Debug`.
pub struct Invite {
    pub host: String,
    pub port: u16,
    /// SHA-512 fingerprint of the server's host key.
    pub fingerprint: Fingerprint,
    pub username: String,
    pub code: [u8; 32],
    pub is_admin: bool,
}

/// Never carries the input, because that contains the code.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum InviteError {
    #[error("this is not a GateKeeper invite: it must start with {PREFIX}")]
    Prefix,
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
    #[serde(rename = "u")]
    username: Cow<'a, str>,
    #[serde(rename = "c")]
    code: Cow<'a, str>,
    #[serde(rename = "a")]
    is_admin: bool,
}

impl Invite {
    #[expect(
        clippy::expect_used,
        reason = "strings, a number and a flag always serialise"
    )]
    pub fn encode(&self) -> String {
        let json = serde_json::to_vec(&Wire {
            host: self.host.as_str().into(),
            port: self.port,
            fingerprint: self.fingerprint.to_string().into(),
            username: self.username.as_str().into(),
            code: URL_SAFE_NO_PAD.encode(self.code).into(),
            is_admin: self.is_admin,
        })
        .expect("strings, a number and a flag always serialise");
        let mut invite = PREFIX.to_owned();
        URL_SAFE_NO_PAD.encode_string(json, &mut invite);
        invite
    }

    /// Reads a pasted invite; surrounding white space is ignored.
    pub fn decode(invite: &str) -> Result<Self, InviteError> {
        let encoded = invite
            .trim()
            .strip_prefix(PREFIX)
            .ok_or(InviteError::Prefix)?;
        Self::from_json(encoded).ok_or(InviteError::Malformed)
    }

    fn from_json(encoded: &str) -> Option<Self> {
        let json = URL_SAFE_NO_PAD.decode(encoded).ok()?;
        let wire: Wire<'_> = serde_json::from_slice(&json).ok()?;
        let fingerprint: Fingerprint = wire.fingerprint.parse().ok()?;
        if !fingerprint.is_sha512()
            || !username::is_valid(&wire.username)
            || !is_valid_address(&wire.host, wire.port)
        {
            return None;
        }
        Some(Self {
            host: wire.host.into_owned(),
            port: wire.port,
            fingerprint,
            username: wire.username.into_owned(),
            code: URL_SAFE_NO_PAD
                .decode(wire.code.as_bytes())
                .ok()?
                .try_into()
                .ok()?,
            is_admin: wire.is_admin,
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
        format!("gk1_{}", URL_SAFE_NO_PAD.encode(json))
    }

    fn json(port: &str, fingerprint: &str, username: &str, code: &str) -> String {
        format!(
            r#"{{"h":"gate.example","p":{port},"f":"{fingerprint}","u":"{username}","c":"{code}","a":true}}"#
        )
    }

    #[test]
    fn encodes_the_documented_format_and_reads_it_back() {
        let expected = invite(&json("2222", SHA512, "alice", CODE));
        let decoded = Invite::decode(&format!(" {expected}\n")).expect("a valid invite");
        assert_eq!(decoded.host, "gate.example");
        assert_eq!(decoded.port, 2222);
        assert_eq!(decoded.fingerprint.to_string(), SHA512);
        assert_eq!(decoded.username, "alice");
        assert_eq!(decoded.code, [7; 32]);
        assert!(decoded.is_admin);
        assert_eq!(decoded.encode(), expected);
    }

    #[test]
    fn malformed_invites_are_errors() {
        let good = invite(&json("2222", SHA512, "alice", CODE));
        let with_host =
            |host| invite(&json("2222", SHA512, "alice", CODE).replace("gate.example", host));
        for end in 0..good.len() {
            assert!(Invite::decode(&good[..end]).is_err(), "cut at {end}");
        }
        for (case, input, error) in [
            (
                "other prefix",
                good.replacen("gk1_", "gk2_", 1),
                InviteError::Prefix,
            ),
            ("no prefix", good[4..].to_owned(), InviteError::Prefix),
            ("not base64", "gk1_!!!".to_owned(), InviteError::Malformed),
            ("not JSON", invite("hello"), InviteError::Malformed),
            (
                "missing field",
                invite(r#"{"h":"gate.example","p":2222}"#),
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
