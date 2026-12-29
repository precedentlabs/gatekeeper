//! The body and answer of `POST /join`, which redeems an invite.

use serde::{Deserialize, Serialize};

/// Sent over a tunnel that the new key authenticated, so the key itself is not in here. No
/// `Debug`: `code` is a secret.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct JoinRequest {
    /// The slug from the invite, or [`login::SERVICE`](crate::login::SERVICE).
    pub tenant: String,
    /// The code of the [invite](crate::invite::Invite).
    pub code: [u8; 32],
    /// What the user calls the key, such as the name of the computer.
    pub key_name: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinReply {
    /// `<realm>/<name>`, what to log in as from now on.
    pub login: String,
    pub is_admin: bool,
}
