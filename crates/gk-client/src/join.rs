//! Looking at an invite and redeeming it.

use std::{io::ErrorKind, net::IpAddr, path::Path, sync::Arc, time::Duration};

use gk_proto::{
    JOIN_HOST, JOIN_USER, crypto, display,
    invite::{Invite, InviteFor},
    join::{JoinReply, JoinRequest, Person, Preview, PreviewRequest},
    login,
};
use http::Method;
use russh::keys::PrivateKey;
use tokio::time::{Instant, sleep};
use uuid::Uuid;

use crate::{
    ClientError,
    backoff::Backoff,
    http::exchange,
    keys::{create_key, file_error},
    profile::{Profile, key_path},
    session::{Server, Session},
};

/// How long to try again while the server has no place for another connection.
const RETRY_FOR: Duration = Duration::from_secs(15);

/// What the user chooses when joining.
pub struct NewProfile<'a> {
    /// The folder given to [`Profiles::open`](crate::profile::Profiles::open); the key is created there.
    pub dir: &'a Path,
    pub name: &'a str,
    /// What the server calls the key in its lists, for example the name of this computer.
    pub key_name: &'a str,
    pub bind_addr: IpAddr,
    pub bind_port: u16,
}

/// What a connection is called unless the user chooses a name.
pub fn default_name(invite: &Invite) -> String {
    if invite.tenant == login::SERVICE {
        return format!("{}-{}", invite.host, login::SERVICE);
    }
    match invite.kind {
        InviteFor::Person { is_admin: true, .. } => format!("{}-admin", invite.tenant),
        InviteFor::Person { .. } | InviteFor::Seat => invite.tenant.clone(),
    }
}

/// Asks the server what the invite leads to. Nothing is registered: the key is thrown away.
pub async fn look_up(invite: &Invite) -> Result<Preview, ClientError> {
    let key = crypto::generate_key().map_err(russh::Error::from)?;
    let session = connect(invite, &Arc::new(key)).await?;
    let request = PreviewRequest {
        tenant: invite.tenant.clone(),
        code: invite.code,
    };
    let path = "/join/preview";
    let preview: Preview =
        exchange(&session, JOIN_HOST, Method::POST, path, Some(&request)).await?;
    let name = preview.organization.as_deref().unwrap_or_default();
    if name.chars().count() > display::NAME_CHARS || name.contains(display::is_unsafe) {
        return Err(ClientError::UnexpectedReply);
    }
    Ok(preview)
}

/// Creates a key, registers it with `invite` and returns the profile for it, which the caller
/// saves.
///
/// After an error no key file is left. An empty passphrase counts as none; an admin invite needs
/// one. A seat code needs the `person` who takes the seat.
pub async fn join(
    invite: &Invite,
    new: NewProfile<'_>,
    person: Option<Person>,
    passphrase: Option<&str>,
) -> Result<Profile, ClientError> {
    let passphrase = passphrase.filter(|passphrase| !passphrase.is_empty());
    let (username, is_admin) = match (&invite.kind, &person) {
        (InviteFor::Person { username, is_admin }, _) => (username, *is_admin),
        (InviteFor::Seat, Some(person)) => (&person.username, false),
        (InviteFor::Seat, None) => return Err(ClientError::PersonRequired),
    };
    if is_admin && passphrase.is_none() {
        return Err(ClientError::PassphraseRequired);
    }
    let login = login::format(&invite.tenant, username);
    let id = Uuid::new_v4().to_string();
    let path = key_path(new.dir, &id);
    let (key, key_file) = tokio::task::spawn_blocking({
        let path = path.clone();
        let passphrase = passphrase.map(str::to_owned);
        move || create_key(path, passphrase.as_deref())
    })
    .await
    .map_err(|error| file_error(&path)(error.into()))??;

    let session = connect(invite, &key).await?;
    let request = JoinRequest {
        tenant: invite.tenant.clone(),
        code: invite.code,
        key_name: new.key_name.to_owned(),
        person,
    };
    // Sent once: unless the server refuses it, the invite or a seat may be used up.
    let reply = exchange(&session, JOIN_HOST, Method::POST, "/join", Some(&request)).await;
    match reply {
        Ok(JoinReply {
            login: joined,
            is_admin: is_admin_key,
        }) if joined == login && is_admin_key == is_admin => {}
        Err(refused @ ClientError::Refused { .. }) => return Err(refused),
        _ => return Err(ClientError::MaybeJoined),
    }

    key_file.keep();
    Ok(Profile {
        id,
        name: new.name.to_owned(),
        server_host: invite.host.clone(),
        server_port: invite.port,
        host_fingerprint: invite.fingerprint,
        username: login,
        key_path: path,
        bind_addr: new.bind_addr,
        bind_port: new.bind_port,
        is_admin,
        connect_on_start: false,
    })
}

/// Logs in to join. Tries again while the server drops the connection before that, as it does when
/// too many are waiting to log in.
async fn connect(invite: &Invite, key: &Arc<PrivateKey>) -> Result<Session, ClientError> {
    let server = Server {
        host: &invite.host,
        port: invite.port,
        fingerprint: invite.fingerprint,
    };
    let deadline = Instant::now() + RETRY_FOR;
    let mut backoff = Backoff::default();
    loop {
        let error = match Session::connect(server, JOIN_USER, Arc::clone(key)).await {
            Ok(session) => return Ok(session),
            Err(error) => error,
        };
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || !is_dropped(&error) {
            return Err(error);
        }
        let (_, delay_ms) = backoff.advance();
        sleep(Duration::from_millis(delay_ms).min(left)).await;
    }
}

/// Whether the server took the connection and closed it, other than one that cannot be reached.
fn is_dropped(error: &ClientError) -> bool {
    let ClientError::Connection(error) = error else {
        return false;
    };
    match &**error {
        russh::Error::IO(error) => matches!(
            error.kind(),
            ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::BrokenPipe
                | ErrorKind::NotConnected
                | ErrorKind::UnexpectedEof
        ),
        russh::Error::Disconnect
        | russh::Error::HUP
        | russh::Error::SendError
        | russh::Error::RecvError => true,
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use russh::keys::ssh_key::Fingerprint;

    use super::*;

    #[test]
    fn a_connection_is_called_after_its_tenant() {
        let person = |is_admin| InviteFor::Person {
            username: "alice".to_owned(),
            is_admin,
        };
        for (tenant, kind, expected) in [
            ("acme", person(false), "acme"),
            ("acme", person(true), "acme-admin"),
            ("acme", InviteFor::Seat, "acme"),
            ("service", person(true), "gate.example-service"),
        ] {
            let invite = Invite {
                host: "gate.example".to_owned(),
                port: 2222,
                fingerprint: Fingerprint::Sha512([0; 64]),
                tenant: tenant.to_owned(),
                code: [7; 32],
                kind,
            };
            assert_eq!(default_name(&invite), expected);
        }
    }
}
