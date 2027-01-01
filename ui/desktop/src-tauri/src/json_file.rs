//! Small JSON files stored alongside `client.toml`.

use std::{
    io::{self, ErrorKind},
    path::Path,
};

use gk_proto::private_file;
use serde::{Serialize, de::DeserializeOwned};

/// Reads JSON from `path`, falling back to `T::default()` if the file is missing or unreadable.
/// Logs `lost_message` on any error other than `NotFound`.
#[expect(
    clippy::disallowed_methods,
    reason = "small config file read on startup or blocking pool"
)]
pub fn read<T: DeserializeOwned + Default>(path: &Path, lost_message: &str) -> T {
    let read = std::fs::read(path).and_then(|json| Ok(serde_json::from_slice(&json)?));
    read.unwrap_or_else(|error| {
        if error.kind() != ErrorKind::NotFound {
            tracing::warn!(%error, path = %path.display(), "{lost_message}");
        }
        T::default()
    })
}

/// Serialises `value` to JSON and replaces `path` atomically.
pub fn write<T: Serialize>(path: &Path, value: &T) -> io::Result<()> {
    let json = serde_json::to_vec(value)?;
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        std::fs::create_dir_all(parent)?;
    }
    private_file::replace(path, &json)
}

#[cfg(test)]
mod tests {
    use serde::Deserialize;

    use super::*;

    #[derive(Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
    struct Sample {
        enabled: bool,
    }

    #[test]
    fn write_creates_missing_parent_directories() {
        let dir = tempfile::tempdir().expect("temp dir");
        for (case, relative) in [
            ("existing parent", "prefs.json"),
            ("missing nested parent", "missing/nested/prefs.json"),
        ] {
            let path = dir.path().join(relative);
            let value = Sample { enabled: true };
            write(&path, &value).unwrap_or_else(|error| panic!("{case}: write failed: {error}"));
            assert_eq!(read::<Sample>(&path, "lost"), value, "{case}");
        }
    }
}
