//! Files that hold a secret.

use std::{
    fs::{self, File, OpenOptions},
    io::{self, Read as _, Write as _},
    path::Path,
};

/// Creates `path` with `contents`, readable by the owner only (mode 0600) on Unix. On Windows the
/// file inherits the access list of its folder.
///
/// Fails with `AlreadyExists` when there is a file at `path`, which is left alone. After any other
/// error no partial file remains.
pub fn create(path: &Path, contents: &[u8]) -> io::Result<()> {
    let mut options = OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    let written = file.write_all(contents).and_then(|()| file.sync_all());
    drop(file);
    if written.is_err() {
        // The write error is the one to report.
        let _ = fs::remove_file(path);
    }
    written
}

/// Reads the secret at `path`. On Unix it fails with `PermissionDenied` when anyone but the owner
/// has access to the file.
#[expect(
    clippy::disallowed_types,
    reason = "synchronous by contract: for CLI commands, server start on the blocking pool and client keys"
)]
pub fn read(path: &Path) -> io::Result<Vec<u8>> {
    let mut file = File::open(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        if file.metadata()?.permissions().mode() & 0o077 != 0 {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                "other users have access to it, run chmod 600",
            ));
        }
    }
    let mut contents = Vec::new();
    file.read_to_end(&mut contents)?;
    Ok(contents)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg_attr(
        unix,
        expect(clippy::disallowed_methods, reason = "a test without a runtime")
    )]
    fn creates_once_and_never_overwrites() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("secret");
        create(&path, b"first").expect("new file");
        let again = create(&path, b"second").expect_err("the file exists");
        assert_eq!(again.kind(), io::ErrorKind::AlreadyExists);
        assert_eq!(read(&path).expect("readable"), b"first");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = fs::metadata(&path).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
            for mode in [0o640, 0o604] {
                fs::set_permissions(&path, fs::Permissions::from_mode(mode)).expect("own file");
                let error = read(&path).expect_err("others have access");
                assert_eq!(error.kind(), io::ErrorKind::PermissionDenied, "{mode:o}");
            }
        }
    }
}
