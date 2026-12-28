//! Redeeming an invite. The only place where the client speaks HTTP.

use std::{
    net::{IpAddr, Ipv4Addr},
    path::Path,
    time::Duration,
};

use bytes::Bytes;
use gk_proto::{
    JOIN_HOST, JOIN_USER,
    invite::Invite,
    join::{JoinReply, JoinRequest},
};
use http::{
    HeaderValue, Method, Request, StatusCode, Uri,
    header::{CONTENT_TYPE, HOST},
};
use http_body_util::{BodyExt as _, Full, Limited};
use hyper::client::conn::http1;
use hyper_util::rt::TokioIo;
use serde::Deserialize;
use tokio::time::timeout;
use tokio_util::task::AbortOnDropHandle;
use uuid::Uuid;

use crate::{
    ClientError,
    keys::{create_key, file_error},
    profile::{Profile, key_path},
    session::{Server, Session},
};

const REPLY_TIMEOUT: Duration = Duration::from_secs(20);
const MAX_REPLY_BYTES: usize = 64 * 1024;

/// What the user chooses when joining.
pub struct NewProfile<'a> {
    /// The folder given to [`Profiles::open`](crate::profile::Profiles::open); the key is created there.
    pub dir: &'a Path,
    pub name: &'a str,
    /// What the server calls the key in its lists, for example the name of this computer.
    pub key_name: &'a str,
    pub bind_addr: IpAddr,
    /// `None` takes [`Profile::default_port`].
    pub bind_port: Option<u16>,
}

#[derive(Deserialize)]
struct Refusal {
    error: RefusalDetail,
}

#[derive(Deserialize)]
struct RefusalDetail {
    code: String,
    message: String,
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
    if invite.is_admin && passphrase.is_none() {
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
        code: invite.code,
        key_name: new.key_name.to_owned(),
    };
    let reply = timeout(REPLY_TIMEOUT, redeem(&session, &request))
        .await
        .map_err(|_| ClientError::Timeout)??;
    if reply.username != invite.username || reply.is_admin != invite.is_admin {
        return Err(ClientError::UnexpectedReply);
    }

    key_file.keep();
    Ok(Profile {
        id,
        name: new.name.to_owned(),
        server_host: invite.host.clone(),
        server_port: invite.port,
        host_fingerprint: invite.fingerprint,
        username: reply.username,
        key_path: path,
        bind_addr: new.bind_addr,
        bind_port: new
            .bind_port
            .unwrap_or_else(|| Profile::default_port(reply.is_admin)),
        is_admin: reply.is_admin,
        connect_on_start: false,
    })
}

async fn redeem(session: &Session, request: &JoinRequest) -> Result<JoinReply, ClientError> {
    let channel = session
        .open(JOIN_HOST, (Ipv4Addr::LOCALHOST, 0).into())
        .await?;
    let (mut sender, connection) = http1::handshake(TokioIo::new(channel.into_stream())).await?;
    let _connection = AbortOnDropHandle::new(tokio::spawn(connection));

    let mut post = Request::new(Full::new(encode(request)));
    *post.method_mut() = Method::POST;
    *post.uri_mut() = Uri::from_static("/join");
    // The server's guard admits local names only.
    let headers = post.headers_mut();
    headers.insert(HOST, HeaderValue::from_static("localhost"));
    headers.insert(CONTENT_TYPE, HeaderValue::from_static("application/json"));

    let (head, body) = sender.send_request(post).await?.into_parts();
    let body = Limited::new(body, MAX_REPLY_BYTES)
        .collect()
        .await
        .map_err(|_| ClientError::UnexpectedReply)?
        .to_bytes();
    if head.status == StatusCode::OK {
        return serde_json::from_slice(&body).map_err(|_| ClientError::UnexpectedReply);
    }
    match serde_json::from_slice(&body) {
        Ok(Refusal {
            error: RefusalDetail { code, message },
        }) => Err(ClientError::InviteRefused { code, message }),
        Err(_) => Err(ClientError::UnexpectedReply),
    }
}

#[expect(clippy::expect_used, reason = "numbers and a string always serialise")]
fn encode(request: &JoinRequest) -> Bytes {
    serde_json::to_vec(request)
        .expect("numbers and a string always serialise")
        .into()
}
