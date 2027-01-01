//! The data folder: its keys and databases, and the paths of all of them.

use std::{
    fs, io,
    path::{Path, PathBuf},
    time::Duration,
};

use anyhow::Context as _;
use gk_proto::{crypto, private_file};
use jiff::Timestamp;
use rusqlite::{Connection, OpenFlags, Transaction};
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
/// tenants start again, so [`create_tenant`] would meet their folders.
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
/// free again, so an existing folder without a database or with an empty or schema-only one is
/// replaced; one with users, audit entries or an unreadable database refuses creation.
pub fn create_tenant(
    config: &Config,
    transaction: &Transaction<'_>,
    (now, actor): (Timestamp, Actor<'_>),
    slug: &str,
    terms: &TenantUpdate,
) -> Result<i64, ApiError> {
    let id = tenants::create(transaction, now, actor, slug, terms)?;
    let folder = tenant_folder(config, id);
    let path = database_path(config, Realm::Tenant(id));
    let reason = match holds_data(&path) {
        Ok(false) => None,
        Ok(true) => Some("contains users or audit entries".to_owned()),
        Err(error) => Some(format!("{error:#}")),
    };
    if let Some(reason) = reason {
        tracing::error!(
            path = %folder.display(),
            reason,
            "refusing to replace a tenant folder that may hold data; stop the server and restore \
             the matching service.db, or move the folder away"
        );
        return Err(ApiError::TenantFolderInUse);
    }
    remove_tenant(config, id)?;
    fs::create_dir_all(&folder).with_context(|| format!("creating {}", folder.display()))?;
    Db::create(&path, Schema::Tenant, |_| Ok(()))?;
    Ok(id)
}

/// Whether `path` holds users or audit entries. Returns `Ok(false)` when no database exists yet or
/// it is empty or schema-only; any error means it could not be read and must be kept.
fn holds_data(path: &Path) -> anyhow::Result<bool> {
    if !path.try_exists()? {
        return Ok(false);
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )?;
    conn.busy_timeout(Duration::ZERO)?;
    let has_objects: bool =
        conn.query_row("SELECT EXISTS(SELECT 1 FROM sqlite_schema)", [], |row| {
            row.get(0)
        })?;
    if !has_objects {
        return Ok(false);
    }
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM user) OR EXISTS(SELECT 1 FROM audit_event)",
        [],
        |row| row.get(0),
    )?)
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

#[cfg(test)]
#[expect(clippy::disallowed_methods, reason = "tests without a runtime")]
mod tests {
    use rusqlite::TransactionBehavior;

    use super::*;
    use crate::server::testing::{self, Log};

    const ADD_USER: &str =
        "INSERT INTO user (username, display_name, enabled, created_at) VALUES ('bob', '', 1, 0)";

    #[test]
    fn holds_data_handles_empty_folder_uncheckpointed_wal_and_locked_db() {
        let dir = tempfile::tempdir().expect("tempdir");

        // A folder without a database is a leftover.
        let empty_dir = dir.path().join("no-db");
        fs::create_dir(&empty_dir).expect("mkdir");
        assert!(!holds_data(&empty_dir.join("tenant.db")).expect("no db"));

        // A row that exists only in a detached -wal (without -shm) is seen without changing files.
        let wal_db = dir.path().join("wal.db");
        Db::create(&wal_db, Schema::Tenant, |_| Ok(())).expect("create");
        let writer = Connection::open(&wal_db).expect("open");
        writer
            .pragma_update(None, "wal_autocheckpoint", 0)
            .expect("disable autocheckpoint");
        writer.execute(ADD_USER, []).expect("insert");
        let wal_file = dir.path().join("wal.db-wal");
        assert!(
            wal_file.metadata().expect("wal").len() > 0,
            "row should live in the WAL"
        );
        let detached = dir.path().join("detached");
        fs::create_dir(&detached).expect("mkdir");
        let detached_db = detached.join("tenant.db");
        let detached_wal = detached.join("tenant.db-wal");
        fs::copy(&wal_db, &detached_db).expect("copy db");
        fs::copy(&wal_file, &detached_wal).expect("copy wal");
        drop(writer);
        let before_db = fs::read(&detached_db).expect("read db");
        let before_wal = fs::read(&detached_wal).expect("read wal");
        assert!(holds_data(&detached_db).expect("reads wal"));
        assert_eq!(fs::read(&detached_db).expect("read db"), before_db);
        assert_eq!(fs::read(&detached_wal).expect("read wal"), before_wal);

        // An exclusively locked database cannot be read and is refused.
        let locked = dir.path().join("locked.db");
        Db::create(&locked, Schema::Tenant, |_| Ok(())).expect("create");
        let mut holder = Connection::open(&locked).expect("open");
        holder
            .pragma_update(None, "locking_mode", "EXCLUSIVE")
            .expect("exclusive locking mode");
        let _tx = holder
            .transaction_with_behavior(TransactionBehavior::Exclusive)
            .expect("exclusive lock");
        assert!(holds_data(&locked).is_err());
    }

    #[test]
    fn create_tenant_logs_the_folder_when_refusing_to_replace_data() {
        let dir = tempfile::tempdir().expect("tempdir");
        let config = testing::config(&dir);
        let folder = tenant_folder(&config, 2);
        fs::create_dir_all(&folder).expect("mkdir");
        let db = database_path(&config, Realm::Tenant(2));
        Db::create(&db, Schema::Tenant, |t| {
            t.execute(ADD_USER, [])?;
            Ok(())
        })
        .expect("seed tenant 2");

        let mut service = Connection::open(database_path(&config, Realm::Service)).expect("open");
        let tx = service.transaction().expect("tx");
        let (log, _guard) = Log::capture();
        let by = (Timestamp::now(), Actor::default());
        let result = create_tenant(&config, &tx, by, "b", &TenantUpdate::new("b", true));
        assert!(matches!(result, Err(ApiError::TenantFolderInUse)));
        let text = log.text();
        assert!(
            text.contains(&folder.display().to_string()),
            "log should name the folder: {text}"
        );
    }
}
