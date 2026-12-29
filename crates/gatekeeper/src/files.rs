//! The data folder: its keys and databases, and the paths of all of them.

use std::{fs, io, path::PathBuf};

use anyhow::Context as _;
use gk_proto::{crypto, private_file};
use jiff::Timestamp;
use rusqlite::Transaction;
use russh::keys::{PrivateKey, ssh_key::LineEnding};

use crate::{
    audit::Actor,
    config::Config,
    db::{Db, Schema},
    error::ApiError,
    realm::Realm,
    seal::MasterKey,
    store::tenants::{self, TenantUpdate},
};

/// The tenant that a new server has from the start.
pub struct FirstTenant<'a> {
    pub slug: &'a str,
    pub name: &'a str,
}

fn tenants_folder(config: &Config) -> PathBuf {
    config.data_dir.join("tenants")
}

pub(crate) fn tenant_folder(config: &Config, id: i64) -> PathBuf {
    tenants_folder(config).join(id.to_string())
}

pub fn database_path(config: &Config, realm: Realm) -> PathBuf {
    match realm {
        Realm::Service => config.data_dir.join("service.db"),
        Realm::Tenant(id) => tenant_folder(config, id).join("tenant.db"),
    }
}

/// The only database of versions before there were tenants.
fn old_database_path(config: &Config) -> PathBuf {
    config.data_dir.join("gatekeeper.db")
}

/// What keeps a new server from being created in the data folder: the data of another one. The ids of
/// tenants start again, so [`create_tenant`] would replace theirs.
pub fn existing_data(config: &Config) -> Option<PathBuf> {
    let paths = [
        database_path(config, Realm::Service),
        old_database_path(config),
        tenants_folder(config),
    ];
    paths.into_iter().find(|path| path.exists())
}

fn host_key_path(config: &Config) -> PathBuf {
    config.data_dir.join("host.key")
}

fn master_key_path(config: &Config) -> PathBuf {
    config.data_dir.join("master.key")
}

/// Creates the data folder with new keys, the service's database and the first tenant. Never
/// replaces a key.
pub fn create(config: &Config, first: &FirstTenant<'_>) -> anyhow::Result<()> {
    let folder = &config.data_dir;
    fs::create_dir_all(folder).with_context(|| format!("creating {}", folder.display()))?;
    MasterKey::create(&master_key_path(config))?;
    let host_key = crypto::generate_key()
        .and_then(|key| key.to_openssh(LineEnding::LF))
        .context("generating the host key")?;
    let path = host_key_path(config);
    private_file::create(&path, host_key.as_bytes())
        .with_context(|| format!("creating the host key {}", path.display()))?;
    let &FirstTenant { slug, name } = first;
    let terms = TenantUpdate::new(name, false);
    let service = database_path(config, Realm::Service);
    Db::create(&service, Schema::Service, |transaction| {
        let by = (Timestamp::now(), Actor::default());
        create_tenant(config, transaction, by, slug, &terms)?;
        Ok(())
    })
}

/// Adds the tenant to the service's database and creates its own.
///
/// Returns the id. The caller commits and then calls
/// [`Tenants::open`](crate::tenants::Tenants::open). Without a commit the row is gone and the id
/// free again, so a folder that is there already is left from such a time.
pub fn create_tenant(
    config: &Config,
    transaction: &Transaction<'_>,
    (now, actor): (Timestamp, Actor<'_>),
    slug: &str,
    terms: &TenantUpdate,
) -> Result<i64, ApiError> {
    let id = tenants::create(transaction, now, actor, slug, terms)?;
    remove_tenant(config, id)?;
    let folder = tenant_folder(config, id);
    fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    let path = database_path(config, Realm::Tenant(id));
    Db::create(&path, Schema::Tenant, |_| Ok(()))?;
    Ok(id)
}

/// Removes the folder of a tenant, if there is one.
pub(crate) fn remove_tenant(config: &Config, id: i64) -> anyhow::Result<()> {
    let folder = tenant_folder(config, id);
    match fs::remove_dir_all(&folder) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => {
            Err(error).with_context(|| format!("removing {}", folder.display()))
        }
        _ => Ok(()),
    }
}

pub fn host_key(config: &Config) -> anyhow::Result<PrivateKey> {
    let path = host_key_path(config);
    let context = || format!("loading the host key {}", path.display());
    let key = private_file::read(&path).with_context(context)?;
    PrivateKey::from_openssh(key).with_context(context)
}

pub(crate) fn master_key(config: &Config) -> anyhow::Result<MasterKey> {
    MasterKey::load(&master_key_path(config))
}

/// Opens the database of the realm, which [`create`] or [`create_tenant`] made.
pub fn database(config: &Config, realm: Realm) -> anyhow::Result<Db> {
    let old = old_database_path(config);
    anyhow::ensure!(
        !old.exists(),
        "{} is from a version of GateKeeper without tenants, which cannot be taken over; set up a \
         new data folder with `gatekeeper init`",
        old.display()
    );
    let path = database_path(config, realm);
    let advice = match realm {
        Realm::Service => "run `gatekeeper init` first",
        Realm::Tenant(_) => "restore it from a backup",
    };
    anyhow::ensure!(
        path.is_file(),
        "there is no database at {}, {advice}",
        path.display()
    );
    Db::open(&path)
}
