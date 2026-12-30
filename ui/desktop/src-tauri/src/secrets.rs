//! Passphrases: how they are held in memory, and the ones remembered in the system's keychain.

use keyring::{Entry, Error};
use serde::Deserialize;
use zeroize::Zeroizing;

const SERVICE: &str = "GateKeeper";

/// A passphrase or an invite from the front end, wiped from memory when dropped. Has no `Debug`
/// and no `Serialize`, so it cannot reach a log line or a reply.
#[derive(Deserialize)]
#[serde(transparent)]
pub struct Secret(Zeroizing<String>);

impl Secret {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// Remembers the passphrase of the connection `id`. Blocks, like everything here.
pub fn store(id: &str, passphrase: &Secret) -> Result<(), Error> {
    entry(id)?.set_password(passphrase.as_str())
}

/// The remembered passphrase of the connection `id`. Without a usable keychain there is none, and
/// the user is asked instead.
pub fn read(id: &str) -> Option<Secret> {
    match entry(id).and_then(|entry| entry.get_password()) {
        Ok(passphrase) => Some(Secret(Zeroizing::new(passphrase))),
        Err(Error::NoEntry) => None,
        Err(error) => {
            // The error's data can hold the secret, so only its kind and text are logged.
            tracing::warn!(%error, "the keychain could not be read");
            None
        }
    }
}

pub fn forget(id: &str) -> Result<(), Error> {
    match entry(id)?.delete_credential() {
        Err(Error::NoEntry) => Ok(()),
        result => result,
    }
}

#[cfg(not(test))]
fn entry(id: &str) -> Result<Entry, Error> {
    Entry::new(SERVICE, id)
}

/// A connection whose passphrase no test may ask the keychain for.
#[cfg(test)]
pub const NEVER_ASKED: &str = "never-asked";

/// Tests share a keychain in memory; not every system that runs them has one.
#[cfg(test)]
fn entry(id: &str) -> Result<Entry, Error> {
    static KEYCHAIN: std::sync::Once = std::sync::Once::new();
    assert_ne!(id, NEVER_ASKED, "the keychain was asked");
    KEYCHAIN.call_once(|| {
        keyring_core::set_default_store(keyring_core::mock::Store::new().expect("in memory"));
    });
    keyring_core::Entry::new(SERVICE, id).map(|inner| Entry { inner })
}
