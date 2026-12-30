//! Who sends a request: the key that a login accepted, or the unregistered key of a join-only
//! connection.

use std::{net::IpAddr, sync::Arc};

use gk_proto::crypto;
use http::Extensions;
use russh::keys::PublicKey;

use crate::{audit::Actor, realm::Realm};

/// Who sent a request: the key that authenticated its connection.
#[derive(Clone)]
pub struct Identity {
    /// Whose user it is, and in whose database the two ids are.
    pub realm: Realm,
    pub user_id: i64,
    /// Of a service admin the whole login, `service/<name>`.
    pub username: Arc<str>,
    pub key_id: i64,
    pub key_fingerprint: Arc<str>,
    pub is_admin_key: bool,
    pub conn_id: u64,
    pub ip: IpAddr,
    /// Cached `ip.to_string()`; must match `ip`.
    pub ip_str: Arc<str>,
}

/// The unregistered key behind a join-only connection. Never an [`Identity`].
#[derive(Clone)]
pub struct JoinPeer {
    pub key: Arc<PublicKey>,
    pub key_fingerprint: Arc<str>,
    pub ip: IpAddr,
}

impl JoinPeer {
    pub fn new(key: PublicKey, ip: IpAddr) -> Self {
        Self {
            key_fingerprint: crypto::fingerprint(&key).to_string().into(),
            key: Arc::new(key),
            ip,
        }
    }
}

impl<'a> From<&'a Identity> for Actor<'a> {
    fn from(identity: &'a Identity) -> Self {
        Self {
            user_id: identity.realm.user_id(identity.user_id),
            username: Some(&identity.username),
            key_fingerprint: Some(&identity.key_fingerprint),
            conn_id: Some(identity.conn_id),
            ip: Some(identity.ip),
        }
    }
}

impl<'a> From<&'a JoinPeer> for Actor<'a> {
    fn from(peer: &'a JoinPeer) -> Self {
        Self {
            key_fingerprint: Some(&peer.key_fingerprint),
            ip: Some(peer.ip),
            ..Self::default()
        }
    }
}

/// Who sent the request with these extensions.
pub fn actor(extensions: &Extensions) -> Actor<'_> {
    if let Some(identity) = extensions.get::<Identity>() {
        return identity.into();
    }
    extensions
        .get::<JoinPeer>()
        .map(Actor::from)
        .unwrap_or_default()
}
