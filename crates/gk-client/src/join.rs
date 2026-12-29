//! Redeeming an invite.

use std::{net::IpAddr, path::Path};

use gk_proto::{
    JOIN_HOST, JOIN_USER,
    invite::{Invite, InviteFor},
    join::{JoinReply, JoinRequest},
    login,
};
use http::Method;
use uuid::Uuid;

use crate::{
    ClientError,
    http::exchange,
    keys::{create_key, file_error},
    profile::{Profile, key_path},
    session::{Server, Session},
};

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

/// Creates a key, registers it with `invite` and returns the profile for it, which the caller
/// saves. After an error no key file is left. An empty passphrase counts as none; an admin invite
/// needs one.
pub async fn join(
    invite: &Invite,
    new: NewProfile<'_>,
    passphrase: Option<&str>,
) -> Result<Profile, ClientError> {
    let passphrase = passphrase.filter(|passphrase| !passphrase.is_empty());
    let InviteFor::Person { username, is_admin } = &invite.kind;
    if *is_admin && passphrase.is_none() {
        return Err(ClientError::PassphraseRequired);
    }
    let id = Uuid::new_v4().to_string();
    let path = key_path(new.dir, &id);
    let (key, key_file) = tokio::task::spawn_blocking({
        let path = path.clone();
        let passphrase = passphrase.map(str::to_owned);
        move || create_key(path, passphrase.as_deref())
    })
    .await
    .map_err(|error| file_error(&path)(error.into()))??;

    let server = Server {
        host: &invite.host,
        port: invite.port,
        fingerprint: invite.fingerprint,
    };
    let session = Session::connect(server, JOIN_USER, key).await?;
    let request = JoinRequest {
        tenant: invite.tenant.clone(),
        code: invite.code,
        key_name: new.key_name.to_owned(),
    };
    let reply: JoinReply =
        exchange(&session, JOIN_HOST, Method::POST, "/join", Some(&request)).await?;
    if reply.login != login::format(&invite.tenant, username) || reply.is_admin != *is_admin {
        return Err(ClientError::UnexpectedReply);
    }

    key_file.keep();
    Ok(Profile {
        id,
        name: new.name.to_owned(),
        server_host: invite.host.clone(),
        server_port: invite.port,
        host_fingerprint: invite.fingerprint,
        username: reply.login,
        key_path: path,
        bind_addr: new.bind_addr,
        bind_port: new.bind_port,
        is_admin: reply.is_admin,
        connect_on_start: false,
    })
}
