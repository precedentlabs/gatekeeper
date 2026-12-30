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

/// Puts `contents` at `path` in one step, with the access that [`create`] gives: after an error or
/// a crash the file there is the old one or the new one.
pub fn replace(path: &Path, contents: &[u8]) -> io::Result<()> {
    let new = path.with_added_extension(format!("{:016x}", rand::random::<u64>()));
    create(&new, contents)?;
    fs::rename(&new, path).inspect_err(|_| {
        // The rename error is the one to report.
        let _ = fs::remove_file(&new);
    })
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

    #[test]
    #[expect(clippy::disallowed_methods, reason = "a test without a runtime")]
    fn replaces_privately_or_not_at_all() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("settings");
        replace(&path, b"first").expect("no file yet");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let open = fs::Permissions::from_mode(0o644);
            fs::set_permissions(&path, open).expect("own file");
        }
        replace(&path, b"second").expect("replaced");
        // `read` refuses a file that others can access.
        assert_eq!(read(&path).expect("private"), b"second");

        // No system takes the longer name of the new file, so writing it fails.
        let long = dir.path().join("n".repeat(250));
        create(&long, b"old").expect("new file");
        replace(&long, b"new").expect_err("the name is too long");
        assert_eq!(read(&long).expect("readable"), b"old");

        // The new file is written, but cannot take the place of a folder.
        let folder = dir.path().join("folder");
        fs::create_dir(&folder).expect("created");
        replace(&folder, b"new").expect_err("a folder is in the way");

        let mut names: Vec<_> = fs::read_dir(dir.path())
            .expect("readable")
            .map(|entry| entry.expect("entry").path())
            .collect();
        names.sort();
        assert_eq!(names, [folder, long, path], "no temporary file is left");
    }
}
