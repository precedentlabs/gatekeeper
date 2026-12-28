//! What every connection and request shares.

use std::sync::Arc;

use crate::{audit::Audit, config::Config, conns::Conns, db::Db, seal::Cipher};

pub struct AppState {
    pub config: Config,
    pub db: Arc<Db>,
    pub audit: Audit,
    pub conns: Arc<Conns>,
    pub cipher: Cipher,
}
