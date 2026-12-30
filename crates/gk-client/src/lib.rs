//! Tunnel client: connection profiles, keys, the local listener and reconnecting. The CLI and the
//! desktop app both drive it.

pub mod backoff;
pub mod http;
pub mod join;
pub mod keys;
pub mod limits;
pub mod profile;
pub mod session;
pub mod tunnel;

use std::{io, net::SocketAddr, path::PathBuf};

/// Messages are written for the user of the CLI or the desktop app.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("{}: {error}", path.display())]
    File { path: PathBuf, error: io::Error },
    #[error("Port {0} is already in use")]
    PortInUse(u16),
    #[error("Cannot listen on {addr}: {error}")]
    Listen { addr: SocketAddr, error: io::Error },
    #[error("a passphrase is required")]
    PassphraseRequired,
    #[error("a seat code needs your first name, last name and username")]
    PersonRequired,
    #[error("the passphrase is wrong or the key file is damaged")]
    WrongPassphrase,
    #[error("the server's host key is not the one from the invite")]
    HostKeyMismatch,
    #[error("the server does not offer the required encryption; it may not be a GateKeeper server")]
    NoCommonAlgorithm,
    #[error("the server rejected this user name and key")]
    LoginRejected,
    #[error("the server did not answer in time")]
    Timeout,
    #[error("connection failed: {0}")]
    Connection(#[from] Box<russh::Error>),
    #[error("the request to the server failed: {0}")]
    Http(#[from] hyper::Error),
    /// The server's own error code and message, for example `invalid_invite`.
    #[error("{message}")]
    Refused { code: String, message: String },
    #[error("the server gave an unexpected answer")]
    UnexpectedReply,
    /// A join was sent, and it is not known what became of it.
    #[error(
        "the server's answer was lost; you may have joined already, ask your admin before you try \
         again"
    )]
    MaybeJoined,
}

impl ClientError {
    /// Whether the server refused the login name chosen for a seat code; another one can be tried.
    pub fn is_name_taken(&self) -> bool {
        matches!(self, Self::Refused { code, .. } if code == "name_taken")
    }
}

impl From<russh::Error> for ClientError {
    fn from(error: russh::Error) -> Self {
        Self::Connection(Box::new(error))
    }
}
