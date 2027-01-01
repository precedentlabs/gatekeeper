//! Why a command failed, in words for the user.

use gk_client::ClientError;
use gk_proto::{invite::InviteError, username};
use serde::{Serialize, Serializer, ser::SerializeStruct as _};

#[derive(Debug, thiserror::Error)]
pub enum AppError {
    #[error(transparent)]
    Client(Box<ClientError>),
    #[error(transparent)]
    Invite(#[from] InviteError),
    #[error("{0}")]
    Invalid(&'static str),
    /// The login name typed for a seat code.
    #[error("{}", username::RULE)]
    LoginName,
    #[error("Anyone who can reach this address can use your models.")]
    AddressUnconfirmed,
    /// The server of an invite could not be reached; why is in the log.
    #[error(
        "The server {0} cannot be reached. Check your internet connection or ask whoever sent you \
         the invite."
    )]
    Unreachable(String),
    #[error("the passphrase of an admin connection is never remembered")]
    AdminPassphrase,
    #[error(
        "The invite is used up and the key is registered, but the connection could not be saved. \
         Ask for a new invite. The cause: {0}"
    )]
    JoinedUnsaved(Box<Self>),
    #[error("the system's keychain cannot be used: {0}")]
    Keychain(#[from] keyring::Error),
    #[error("this connection no longer exists")]
    UnknownConnection,
    #[error("the clipboard cannot be used: {0}")]
    Clipboard(#[from] tauri_plugin_clipboard_manager::Error),
    #[error("the browser could not be opened: {0}")]
    Browser(Box<tauri_plugin_opener::Error>),
    #[error("updating GateKeeper failed: {0}")]
    Update(Box<tauri_plugin_updater::Error>),
    #[error("an update is already being installed")]
    UpdateBusy,
    #[error("no update is pending — check for updates again")]
    NoUpdatePending,
    #[error(
        "this installation cannot update itself — download the new version from the release page"
    )]
    UpdateUnsupported,
    #[error("the update settings could not be saved: {0}")]
    Preferences(std::io::Error),
    #[error("an internal step failed: {0}")]
    Internal(#[from] tokio::task::JoinError),
}

impl From<ClientError> for AppError {
    fn from(error: ClientError) -> Self {
        Self::Client(Box::new(error))
    }
}

/// Boxed for its size on Linux.
impl From<tauri_plugin_opener::Error> for AppError {
    fn from(error: tauri_plugin_opener::Error) -> Self {
        Self::Browser(Box::new(error))
    }
}

/// Boxed for its size.
impl From<tauri_plugin_updater::Error> for AppError {
    fn from(error: tauri_plugin_updater::Error) -> Self {
        Self::Update(Box::new(error))
    }
}

impl AppError {
    /// A failure to ask, or to join, the server `host` of an invite.
    pub fn from_invite_server(host: &str, error: ClientError) -> Self {
        if matches!(error, ClientError::Connection(_) | ClientError::Timeout) {
            tracing::warn!(%error, host, "the server of an invite cannot be reached");
            return Self::Unreachable(host.to_owned());
        }
        error.into()
    }

    pub fn is_wrong_passphrase(&self) -> bool {
        matches!(self, Self::Client(error) if matches!(**error, ClientError::WrongPassphrase))
    }

    /// What the front end reacts to with more than the message.
    fn kind(&self) -> &'static str {
        match self {
            Self::AddressUnconfirmed => "address_unconfirmed",
            Self::Invalid(_) => "invalid",
            Self::LoginName => "login_name",
            Self::Client(error) if error.is_name_taken() => "login_name",
            Self::Client(error) if matches!(**error, ClientError::HostKeyMismatch) => {
                "host_key_mismatch"
            }
            _ => "other",
        }
    }
}

impl Serialize for AppError {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut reply = serializer.serialize_struct("AppError", 2)?;
        reply.serialize_field("kind", self.kind())?;
        reply.serialize_field("message", &self.to_string())?;
        reply.end()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_front_end_learns_which_failures_it_reacts_to() {
        let refused = |code: &str| {
            AppError::from(ClientError::Refused {
                code: code.to_owned(),
                message: "Refused.".to_owned(),
            })
        };
        for (error, expected) in [
            (AppError::LoginName, "login_name"),
            (refused("name_taken"), "login_name"),
            (refused("quota_reached"), "other"),
            (ClientError::HostKeyMismatch.into(), "host_key_mismatch"),
            (ClientError::MaybeJoined.into(), "other"),
            (AppError::AddressUnconfirmed, "address_unconfirmed"),
            (AppError::Invalid("Enter a name."), "invalid"),
            (AppError::UpdateBusy, "other"),
            (AppError::NoUpdatePending, "other"),
            (AppError::UpdateUnsupported, "other"),
            (
                AppError::Preferences(std::io::Error::other("disk")),
                "other",
            ),
        ] {
            let reply = serde_json::to_value(&error).expect("serialises");
            assert_eq!(reply["kind"], expected, "{error}");
        }
    }

    #[test]
    fn only_a_server_that_cannot_be_reached_is_said_to_be_so() {
        let unreachable = "The server gate.example cannot be reached. Check your internet \
                           connection or ask whoever sent you the invite.";
        let refused = std::io::Error::from(std::io::ErrorKind::ConnectionRefused);
        for (error, expected) in [
            (russh::Error::IO(refused).into(), unreachable),
            (ClientError::Timeout, unreachable),
            (
                ClientError::HostKeyMismatch,
                "the server's host key is not the one from the invite",
            ),
            // The invite may be used up, which trying again would not mend.
            (
                ClientError::MaybeJoined,
                "the server's answer was lost; you may have joined already, ask your admin before \
                 you try again",
            ),
        ] {
            let shown = AppError::from_invite_server("gate.example", error).to_string();
            assert_eq!(shown, expected);
        }
    }
}
