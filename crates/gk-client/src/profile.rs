//! `client.toml`: the saved connections.

use std::{
    fs,
    io::{self, ErrorKind},
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    path::{Path, PathBuf},
};

use gk_proto::{login, private_file};
use russh::keys::ssh_key::Fingerprint;
use serde::{Deserialize, Serialize};

use crate::{ClientError, keys::file_error};

const FILE_NAME: &str = "client.toml";
const LOCK_NAME: &str = "client.lock";
const KEYS_DIR: &str = "keys";

/// One saved connection. Holds the path of its key, never the key or its passphrase.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Profile {
    pub id: String,
    pub name: String,
    pub server_host: String,
    pub server_port: u16,
    /// SHA-512 fingerprint of the server's host key.
    #[serde(with = "fingerprint_text")]
    pub host_fingerprint: Fingerprint,
    /// The whole login, such as `acme/alice`.
    pub username: String,
    pub key_path: PathBuf,
    pub bind_addr: IpAddr,
    pub bind_port: u16,
    pub is_admin: bool,
    pub connect_on_start: bool,
}

impl Profile {
    /// Whether the login is a service admin's, who may use no model and has no monthly limits.
    pub fn is_service(&self) -> bool {
        matches!(login::parse(&self.username), Some((login::SERVICE, _)))
    }

    /// How programs on this computer reach the tunnel that listens on `port`. The server answers
    /// to local names only, so a listener on all addresses is named by its loopback address.
    pub fn base_url(&self, port: u16) -> String {
        let host = match self.bind_addr {
            IpAddr::V4(Ipv4Addr::UNSPECIFIED) => Ipv4Addr::LOCALHOST.into(),
            IpAddr::V6(Ipv6Addr::UNSPECIFIED) => Ipv6Addr::LOCALHOST.into(),
            addr => addr,
        };
        format!("http://{}", SocketAddr::new(host, port))
    }
}

mod fingerprint_text {
    use russh::keys::ssh_key::Fingerprint;
    use serde::{Deserialize as _, Deserializer, Serializer, de::Error as _};

    pub(super) fn serialize<S: Serializer>(
        fingerprint: &Fingerprint,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        serializer.collect_str(fingerprint)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Fingerprint, D::Error> {
        String::deserialize(deserializer)?
            .parse()
            .map_err(D::Error::custom)
    }
}

/// `gatekeeper` in the user's configuration folder; `None` when the user has no home folder.
pub fn default_dir() -> Option<PathBuf> {
    directories::BaseDirs::new().map(|dirs| dirs.config_dir().join("gatekeeper"))
}

/// Where the key of the profile `id` is created.
pub(super) fn key_path(dir: &Path, id: &str) -> PathBuf {
    dir.join(KEYS_DIR).join(id)
}

/// The profiles in `client.toml`. The CLI and the desktop app may both have it open, so every
/// change holds a lock and starts from the file, not from the copy in memory.
pub struct Profiles {
    dir: PathBuf,
    file: File,
}

#[derive(Default, Serialize, Deserialize)]
struct File {
    #[serde(default, rename = "profile")]
    profiles: Vec<Profile>,
}

impl Profiles {
    /// Reads `client.toml` in `dir`. A missing file means there are no profiles.
    pub fn open(dir: &Path) -> Result<Self, ClientError> {
        Ok(Self {
            file: File::read(dir)?,
            dir: dir.to_owned(),
        })
    }

    pub fn list(&self) -> &[Profile] {
        &self.file.profiles
    }

    /// The local port to suggest for a new connection: the first from 8080 on that no saved
    /// connection has, for an admin connection from 8081, so both kinds can run side by side.
    pub fn free_port(&self, is_admin: bool) -> u16 {
        let first = if is_admin { 8081 } else { 8080 };
        (first..=u16::MAX)
            .find(|port| self.list().iter().all(|profile| profile.bind_port != *port))
            .unwrap_or(first)
    }

    /// Adds `profile`, or replaces the one with its id.
    pub fn save(&mut self, profile: Profile) -> Result<(), ClientError> {
        let _lock = lock(&self.dir)?;
        let mut file = File::read(&self.dir)?;
        match file.profiles.iter_mut().find(|p| p.id == profile.id) {
            Some(saved) => *saved = profile,
            None => file.profiles.push(profile),
        }
        self.replace(file)
    }

    /// Removes the profile `id` and its key, unless the key was not created here or another
    /// profile uses it. An unknown id is not an error.
    pub fn delete(&mut self, id: &str) -> Result<(), ClientError> {
        let _lock = lock(&self.dir)?;
        let mut file = File::read(&self.dir)?;
        let deleted = file.profiles.iter().position(|p| p.id == id);
        let deleted = deleted.map(|index| file.profiles.remove(index));
        self.replace(file)?;
        let Some(Profile { key_path, .. }) = deleted else {
            return Ok(());
        };
        if key_path.parent() != Some(&self.dir.join(KEYS_DIR))
            || self.list().iter().any(|p| p.key_path == key_path)
        {
            return Ok(());
        }
        match fs::remove_file(&key_path) {
            Err(error) if error.kind() != ErrorKind::NotFound => Err(file_error(&key_path)(error)),
            _ => Ok(()),
        }
    }

    fn replace(&mut self, file: File) -> Result<(), ClientError> {
        file.write(&self.dir)?;
        self.file = file;
        Ok(())
    }
}

/// Waits for other processes that change the profiles in `dir`; dropping the result lets them on.
#[expect(
    clippy::disallowed_types,
    reason = "synchronous profile API: no tunnel task calls it, only the CLI or a blocking pool"
)]
fn lock(dir: &Path) -> Result<fs::File, ClientError> {
    let path = dir.join(LOCK_NAME);
    let lock = || {
        fs::create_dir_all(dir)?;
        let file = fs::File::create(&path)?;
        file.lock()?;
        Ok(file)
    };
    lock().map_err(file_error(&path))
}

impl File {
    #[expect(
        clippy::disallowed_methods,
        reason = "synchronous profile API: no tunnel task calls it, only the CLI or a blocking pool"
    )]
    fn read(dir: &Path) -> Result<Self, ClientError> {
        let path = dir.join(FILE_NAME);
        match fs::read_to_string(&path) {
            Ok(text) => {
                toml::from_str(&text).map_err(|error| io::Error::new(ErrorKind::InvalidData, error))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(Self::default()),
            Err(error) => Err(error),
        }
        .map_err(file_error(&path))
    }

    fn write(&self, dir: &Path) -> Result<(), ClientError> {
        let path = dir.join(FILE_NAME);
        toml::to_string(self)
            .map_err(io::Error::other)
            .and_then(|text| private_file::replace(&path, text.as_bytes()))
            .map_err(file_error(&path))
    }
}

#[cfg(test)]
#[expect(clippy::disallowed_methods, reason = "tests without a runtime")]
mod tests {
    use super::*;

    fn profile(dir: &Path, id: &str) -> Profile {
        Profile {
            id: id.to_owned(),
            name: format!("Work \"{id}\""),
            server_host: "gate.example".to_owned(),
            server_port: 2222,
            host_fingerprint: Fingerprint::Sha512([7; 64]),
            username: "acme/alice".to_owned(),
            key_path: key_path(dir, id),
            bind_addr: "127.0.0.1".parse().expect("an address"),
            bind_port: 8080,
            is_admin: false,
            connect_on_start: true,
        }
    }

    fn names(dir: &Path) -> Vec<String> {
        let mut names: Vec<_> = fs::read_dir(dir)
            .expect("readable")
            .map(|entry| {
                entry
                    .expect("entry")
                    .file_name()
                    .into_string()
                    .expect("UTF-8")
            })
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_url_uses_a_name_the_server_accepts() {
        for (addr, expected) in [
            ("127.0.0.1", "http://127.0.0.1:9000"),
            ("0.0.0.0", "http://127.0.0.1:9000"),
            ("::", "http://[::1]:9000"),
            ("192.168.1.5", "http://192.168.1.5:9000"),
        ] {
            let profile = Profile {
                bind_addr: addr.parse().expect("an address"),
                ..profile(Path::new("unused"), "a")
            };
            assert_eq!(profile.base_url(9000), expected, "{addr}");
        }
    }

    #[test]
    fn profiles_survive_reopening_and_other_writers() {
        let temp = tempfile::tempdir().expect("temp dir");
        let dir = temp.path().join("not yet there");
        let mut first = Profiles::open(&dir).expect("no file is fine");
        assert_eq!(first.list(), []);
        let mut second = Profiles::open(&dir).expect("no file is fine");

        let (mut a, b) = (profile(&dir, "a"), profile(&dir, "b"));
        first.save(a.clone()).expect("saved");
        second.save(b.clone()).expect("saved");
        a.name = "Renamed".to_owned();
        first.save(a.clone()).expect("replaced");

        let expected = [a, b];
        assert_eq!(first.list(), expected);
        assert_eq!(Profiles::open(&dir).expect("readable").list(), expected);
        assert_eq!(
            names(&dir),
            ["client.lock", "client.toml"],
            "no temporary file is left"
        );
    }

    #[test]
    fn writers_at_the_same_moment_lose_nothing() {
        fn save_five(dir: &Path, writer: usize) {
            let mut profiles = Profiles::open(dir).expect("readable");
            for n in 0..5 {
                let profile = profile(dir, &format!("{writer}-{n}"));
                profiles.save(profile).expect("saved");
            }
        }

        let temp = tempfile::tempdir().expect("temp dir");
        let dir = temp.path();
        std::thread::scope(|scope| {
            for writer in 0..8 {
                scope.spawn(move || save_five(dir, writer));
            }
        });
        let saved = Profiles::open(dir).expect("readable");
        assert_eq!(saved.list().len(), 40);
    }

    #[test]
    fn deleting_removes_only_a_key_of_its_own() {
        let temp = tempfile::tempdir().expect("temp dir");
        let dir = temp.path();
        fs::create_dir(dir.join("keys")).expect("created");
        let mut profiles = Profiles::open(dir).expect("no file is fine");
        let outside = dir.join("id_mine");
        for (id, key) in [
            ("own", key_path(dir, "own")),
            ("shared", key_path(dir, "shared")),
            ("borrower", key_path(dir, "shared")),
            ("outside", outside.clone()),
        ] {
            fs::write(&key, "key").expect("writable");
            let profile = Profile {
                key_path: key,
                ..profile(dir, id)
            };
            profiles.save(profile).expect("saved");
        }
        for id in ["own", "shared", "outside", "unknown"] {
            profiles.delete(id).expect("deleted");
        }
        assert_eq!(names(&dir.join("keys")), ["shared"]);
        assert!(outside.exists());
        let left = Profiles::open(dir).expect("readable");
        assert_eq!(left.list().len(), 1);
        assert_eq!(left.list()[0].id, "borrower");
    }

    #[test]
    fn a_damaged_file_is_an_error_and_is_kept() {
        let temp = tempfile::tempdir().expect("temp dir");
        let mut profiles = Profiles::open(temp.path()).expect("no file is fine");
        let path = temp.path().join(FILE_NAME);
        fs::write(&path, "[[profile]]\nid = 1\n").expect("writable");
        assert!(Profiles::open(temp.path()).is_err());
        assert!(profiles.save(profile(temp.path(), "a")).is_err());
        assert_eq!(
            fs::read_to_string(&path).expect("readable"),
            "[[profile]]\nid = 1\n"
        );
    }
}
