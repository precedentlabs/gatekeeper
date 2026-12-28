//! What every connection and request shares.

use std::sync::Arc;

use russh::keys::ssh_key::Fingerprint;

use crate::{audit::Audit, config::Config, conns::Conns, db::Db, seal::Cipher};

pub struct AppState {
    pub config: Config,
    pub db: Arc<Db>,
    pub audit: Audit,
    pub conns: Arc<Conns>,
    pub cipher: Cipher,
    /// Of the SSH host key; every invite carries it.
    pub host_fingerprint: Fingerprint,
}
