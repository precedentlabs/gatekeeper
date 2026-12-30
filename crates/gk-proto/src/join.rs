//! The bodies and answers of `POST /join/preview`, which says what an invite leads to, and of
//! `POST /join`, which redeems it.

use serde::{Deserialize, Serialize};

/// No `Debug`: `code` is a secret.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PreviewRequest {
    /// As in [`JoinRequest`], like the code.
    pub tenant: String,
    pub code: [u8; 32],
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Preview {
    /// The name of the tenant; `None` is the service.
    pub organization: Option<String>,
}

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
    /// Who takes the seat; `None` for an invite that names its user.
    #[serde(deserialize_with = "Option::deserialize")] // a plain `Option` may be missing
    pub person: Option<Person>,
}

/// The user that a seat code creates.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Person {
    pub first_name: String,
    pub last_name: String,
    pub username: String,
}

#[derive(Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct JoinReply {
    /// `<realm>/<name>`, what to log in as from now on.
    pub login: String,
    pub is_admin: bool,
}
