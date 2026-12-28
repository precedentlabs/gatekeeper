//! Private key files: OpenSSH format, encrypted when there is a passphrase.

use std::{
    fs,
    io::{self, ErrorKind},
    path::{Path, PathBuf},
    sync::Arc,
};

use gk_proto::{
    crypto::{self, KEY_ALGORITHM},
    private_file,
};
use russh::keys::{PrivateKey, ssh_key::LineEnding};

use crate::{ClientError, profile::Profile};

/// Reads and decrypts the key of `profile`. Deriving the key from the passphrase takes a while:
/// call it where blocking is allowed.
pub fn load_key(
    profile: &Profile,
    passphrase: Option<&str>,
) -> Result<Arc<PrivateKey>, ClientError> {
    let path = &profile.key_path;
    let pem = private_file::read(path).map_err(file_error(path))?;
    let key = PrivateKey::from_openssh(pem)
        .map_err(|error| file_error(path)(io::Error::new(ErrorKind::InvalidData, error)))?;
    if key.algorithm() != KEY_ALGORITHM {
        let error = format!("not an {KEY_ALGORITHM} key");
        return Err(file_error(path)(io::Error::new(
            ErrorKind::InvalidData,
            error,
        )));
    }
    if !key.is_encrypted() {
        return Ok(Arc::new(key));
    }
    let passphrase = passphrase.ok_or(ClientError::PassphraseRequired)?;
    key.decrypt(passphrase)
        .map(Arc::new)
        .map_err(|_| ClientError::WrongPassphrase)
}

/// Creates a key and its file at `path`. Blocks like [`load_key`].
pub(super) fn create_key(
    path: PathBuf,
    passphrase: Option<&str>,
) -> Result<(Arc<PrivateKey>, NewKeyFile), ClientError> {
    let encode = || {
        let key = crypto::generate_key()?;
        let pem = match passphrase {
            Some(passphrase) => key
                .encrypt(&mut rand::rng(), passphrase)?
                .to_openssh(LineEnding::LF)?,
            None => key.to_openssh(LineEnding::LF)?,
        };
        Ok((key, pem))
    };
    let created = encode()
        .map_err(|error: russh::keys::ssh_key::Error| io::Error::other(error))
        .and_then(|(key, pem)| {
            path.parent().map_or(Ok(()), fs::create_dir_all)?;
            private_file::create(&path, pem.as_bytes())?;
            Ok(key)
        });
    match created {
        Ok(key) => Ok((Arc::new(key), NewKeyFile(Some(path)))),
        Err(error) => Err(file_error(&path)(error)),
    }
}

/// A key file that no profile uses yet: deleted on drop unless it is kept.
pub(super) struct NewKeyFile(Option<PathBuf>);

impl NewKeyFile {
    pub(super) fn keep(mut self) {
        self.0 = None;
    }
}

impl Drop for NewKeyFile {
    fn drop(&mut self) {
        if let Some(path) = &self.0
            && let Err(error) = fs::remove_file(path)
        {
            tracing::warn!(path = %path.display(), %error, "an unused key file was left behind");
        }
    }
}

pub(super) fn file_error(path: &Path) -> impl FnOnce(io::Error) -> ClientError {
    |error| ClientError::File {
        path: path.to_owned(),
        error,
    }
}
