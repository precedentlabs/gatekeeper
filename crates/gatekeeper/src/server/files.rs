//! The data folder: its keys and database, and the paths of all of them.

use std::{fs, path::PathBuf};

use anyhow::Context as _;
use gk_proto::{crypto, private_file};
use russh::keys::{PrivateKey, ssh_key::LineEnding};

use crate::{
    config::Config,
    db::{Db, Schema},
    seal::Cipher,
};

pub fn database_path(config: &Config) -> PathBuf {
    config.data_dir.join("gatekeeper.db")
}

fn host_key_path(config: &Config) -> PathBuf {
    config.data_dir.join("host.key")
}

pub(super) fn master_key_path(config: &Config) -> PathBuf {
    config.data_dir.join("master.key")
}

/// Creates the data folder with new keys and an empty database. Never replaces a key.
pub fn create(config: &Config) -> anyhow::Result<()> {
    let folder = &config.data_dir;
    fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
    Cipher::create_key(&master_key_path(config))?;
    let host_key = crypto::generate_key()
        .and_then(|key| key.to_openssh(LineEnding::LF))
        .context("generating the host key")?;
    let path = host_key_path(config);
    private_file::create(&path, host_key.as_bytes())
        .with_context(|| format!("creating the host key {}", path.display()))?;
    Db::open(&database_path(config), Schema::Tenant).map(drop)
}

pub fn host_key(config: &Config) -> anyhow::Result<PrivateKey> {
    let path = host_key_path(config);
    let context = || format!("loading the host key {}", path.display());
    let key = private_file::read(&path).with_context(context)?;
    PrivateKey::from_openssh(key).with_context(context)
}

/// Opens the database that [`create`] made.
pub fn database(config: &Config) -> anyhow::Result<Db> {
    let path = database_path(config);
    anyhow::ensure!(
        path.is_file(),
        "there is no database at {}, run `gatekeeper init` first",
        path.display()
    );
    Db::open(&path, Schema::Tenant)
}
