//! `gatekeeper.toml`.

use std::{
    fmt,
    fs::File,
    io::Write as _,
    net::{Ipv4Addr, SocketAddr},
    num::NonZeroU32,
    path::{Path, PathBuf},
    str::FromStr,
};

use anyhow::Context as _;
use gk_proto::invite;
use jiff::tz::TimeZone;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Config {
    #[serde(default = "default::listen")]
    pub listen: SocketAddr,
    /// Relative to the folder of the config file; [`Config::resolved`] resolves it.
    #[serde(default = "default::data_dir")]
    pub data_dir: PathBuf,
    /// What invites tell clients to connect to.
    pub public_address: PublicAddress,
    /// IANA name.
    #[serde(default = "default::timezone")]
    pub timezone: String,
    #[serde(default)]
    pub extra_allowed_hosts: Vec<String>,
    #[serde(default = "default::max_body_mib")]
    pub max_body_mib: NonZeroU32,
    /// See [`Self::upload_memory_bytes`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upload_memory_mib: Option<NonZeroU32>,
    #[serde(default = "default::session_idle_minutes")]
    pub session_idle_minutes: NonZeroU32,
    /// Where audit entries and requests are exported to, relative to `data_dir`;
    /// [`Config::resolved`] resolves it. `None`, written as `""`, turns the export off.
    #[serde(default = "default::audit_file", with = "empty_is_none")]
    pub audit_file: Option<PathBuf>,
    #[serde(default = "default::audit_file_max_mib")]
    pub audit_file_max_mib: NonZeroU32,
    #[serde(default = "default::audit_file_keep")]
    pub audit_file_keep: NonZeroU32,
}

mod default {
    use super::{Ipv4Addr, NonZeroU32, PathBuf, SocketAddr};

    pub(super) fn listen() -> SocketAddr {
        (Ipv4Addr::UNSPECIFIED, 2222).into()
    }
    pub(super) fn data_dir() -> PathBuf {
        "data".into()
    }
    pub(super) fn timezone() -> String {
        "UTC".to_owned()
    }
    pub(super) const fn max_body_mib() -> NonZeroU32 {
        const { NonZeroU32::new(64).unwrap() }
    }
    pub(super) const fn session_idle_minutes() -> NonZeroU32 {
        const { NonZeroU32::new(60).unwrap() }
    }
    #[expect(
        clippy::unnecessary_wraps,
        reason = "serde needs the type of the field"
    )]
    pub(super) fn audit_file() -> Option<PathBuf> {
        Some("audit.jsonl".into())
    }
    pub(super) const fn audit_file_max_mib() -> NonZeroU32 {
        const { NonZeroU32::new(100).unwrap() }
    }
    pub(super) const fn audit_file_keep() -> NonZeroU32 {
        const { NonZeroU32::new(10).unwrap() }
    }
}

mod empty_is_none {
    use serde::{Deserialize as _, Deserializer, Serialize as _, Serializer};

    use super::{Path, PathBuf};

    #[expect(clippy::ref_option, reason = "the signature serde calls")]
    pub(super) fn serialize<S: Serializer>(
        path: &Option<PathBuf>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        path.as_deref()
            .unwrap_or_else(|| Path::new(""))
            .serialize(serializer)
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<PathBuf>, D::Error> {
        let path = PathBuf::deserialize(deserializer)?;
        Ok((!path.as_os_str().is_empty()).then_some(path))
    }
}

impl Config {
    /// The defaults with the one value that has none.
    pub fn new(public_address: PublicAddress) -> Self {
        Self {
            listen: default::listen(),
            data_dir: default::data_dir(),
            public_address,
            timezone: default::timezone(),
            extra_allowed_hosts: Vec::new(),
            max_body_mib: default::max_body_mib(),
            upload_memory_mib: None,
            session_idle_minutes: default::session_idle_minutes(),
            audit_file: default::audit_file(),
            audit_file_max_mib: default::audit_file_max_mib(),
            audit_file_keep: default::audit_file_keep(),
        }
    }

    #[expect(
        clippy::disallowed_methods,
        reason = "only CLI commands read the config, before any server task exists"
    )]
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let context = || format!("reading the config {}", path.display());
        let text = std::fs::read_to_string(path).with_context(context)?;
        let config: Self = toml::from_str(&text).with_context(context)?;
        TimeZone::get(&config.timezone).with_context(context)?;
        if let Some(memory) = config.upload_memory_mib
            && memory < config.max_body_mib
        {
            return Err(anyhow::anyhow!(
                "upload_memory_mib ({memory}) must be at least max_body_mib ({})",
                config.max_body_mib,
            ))
            .with_context(context);
        }
        Ok(config.resolved(path))
    }

    /// Largest permitted request body, in bytes.
    pub fn max_body_bytes(&self) -> u64 {
        u64::from(self.max_body_mib.get()) << 20
    }

    /// Server-wide budget for request bodies in memory, in bytes. Unless it is set, a tenant's half
    /// has room for two of the largest bodies.
    pub fn upload_memory_bytes(&self) -> u64 {
        let mib = self.upload_memory_mib.map_or_else(
            || 2048.max(4 * u64::from(self.max_body_mib.get())),
            |mib| mib.get().into(),
        );
        mib << 20
    }

    /// The config as it applies when it is stored in `file`.
    #[must_use]
    pub fn resolved(mut self, file: &Path) -> Self {
        if let Some(folder) = file.parent() {
            self.data_dir = folder.join(&self.data_dir);
        }
        self.audit_file = self.audit_file.map(|file| self.data_dir.join(file));
        self
    }

    /// Creates the file; never overwrites one.
    #[expect(
        clippy::disallowed_types,
        reason = "only `gatekeeper init` writes the config; no server runs in that process"
    )]
    pub fn save(&self, path: &Path) -> anyhow::Result<()> {
        let text = toml::to_string_pretty(self).context("rendering the config")?;
        File::create_new(path)
            .and_then(|mut file| file.write_all(text.as_bytes()))
            .with_context(|| format!("creating the config {}", path.display()))
    }
}

/// `host:port`; an IPv6 host is written in brackets and stored without them.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct PublicAddress {
    pub host: String,
    pub port: u16,
}

/// What [`PublicAddress`] accepts, for people.
pub const ADDRESS_RULE: &str =
    "The public address must be host:port, for example gate.example.com:2222.";

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
#[error("{ADDRESS_RULE}")]
pub struct InvalidAddress;

impl FromStr for PublicAddress {
    type Err = InvalidAddress;

    fn from_str(address: &str) -> Result<Self, InvalidAddress> {
        let (host, port) = address.rsplit_once(':').ok_or(InvalidAddress)?;
        let bracketed = host
            .strip_prefix('[')
            .and_then(|host| host.strip_suffix(']'));
        let host = bracketed.unwrap_or(host);
        let port = port.parse().map_err(|_| InvalidAddress)?;
        if !invite::is_valid_address(host, port) || (bracketed.is_none() && host.contains(':')) {
            return Err(InvalidAddress);
        }
        Ok(Self {
            host: host.to_owned(),
            port,
        })
    }
}

impl fmt::Display for PublicAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let Self { host, port } = self;
        if host.contains(':') {
            write!(f, "[{host}]:{port}")
        } else {
            write!(f, "{host}:{port}")
        }
    }
}

impl TryFrom<String> for PublicAddress {
    type Error = InvalidAddress;

    fn try_from(address: String) -> Result<Self, InvalidAddress> {
        address.parse()
    }
}

impl From<PublicAddress> for String {
    fn from(address: PublicAddress) -> Self {
        address.to_string()
    }
}

#[cfg(test)]
#[expect(clippy::disallowed_methods, reason = "tests without a runtime")]
mod tests {
    use super::*;

    fn load(text: &str) -> anyhow::Result<Config> {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("gatekeeper.toml");
        std::fs::write(&path, text).expect("writable");
        Config::load(&path)
    }

    #[test]
    fn a_saved_config_loads_with_the_documented_defaults() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("gatekeeper.toml");
        let config = Config::new("gate.example:2222".parse().expect("valid"));
        config.save(&path).expect("new file");
        assert!(config.save(&path).is_err(), "an existing config is kept");

        let minimal = dir.path().join("minimal.toml");
        std::fs::write(&minimal, r#"public_address = "gate.example:2222""#).expect("writable");
        let above_0 = |n| NonZeroU32::new(n).expect("above 0");
        let expected = Config {
            listen: "0.0.0.0:2222".parse().expect("valid"),
            data_dir: dir.path().join("data"),
            public_address: PublicAddress {
                host: "gate.example".to_owned(),
                port: 2222,
            },
            timezone: "UTC".to_owned(),
            extra_allowed_hosts: Vec::new(),
            max_body_mib: above_0(64),
            upload_memory_mib: None,
            session_idle_minutes: above_0(60),
            audit_file: Some(dir.path().join("data").join("audit.jsonl")),
            audit_file_max_mib: above_0(100),
            audit_file_keep: above_0(10),
        };
        let saved = std::fs::read_to_string(&path).expect("readable");
        assert!(
            !saved.contains("upload_memory_mib"),
            "init does not write upload_memory_mib"
        );
        for path in [path, minimal] {
            let loaded = Config::load(&path).expect("valid");
            assert_eq!(loaded, expected, "{}", path.display());
            assert_eq!(loaded.upload_memory_bytes(), 2048 << 20);
        }
        for (lines, mib) in [
            ("max_body_mib = 512", 2048),
            ("max_body_mib = 513", 2052),
            ("upload_memory_mib = 64", 64),
        ] {
            let config = load(&format!("public_address = \"gate.example:2222\"\n{lines}"));
            let memory = config.expect(lines).upload_memory_bytes();
            assert_eq!(memory, mib << 20, "{lines}");
        }
    }

    #[test]
    fn an_empty_audit_file_turns_the_export_off() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("gatekeeper.toml");
        let mut config = Config::new("gate.example:2222".parse().expect("valid"));
        config.audit_file = None;
        config.save(&path).expect("new file");
        assert_eq!(Config::load(&path).expect("valid").audit_file, None);
        let off = "public_address = \"gate.example:2222\"\naudit_file = \"\"";
        assert_eq!(load(off).expect("valid").audit_file, None);
    }

    #[test]
    fn wrong_configs_are_refused() {
        for text in [
            "",
            r#"public_address = "gate.example""#,
            "public_address = \"gate.example:2222\"\ntimezone = \"Mars/Base\"",
            "public_address = \"gate.example:2222\"\nmax_body = 1",
            "public_address = \"gate.example:2222\"\nmax_body_mib = 0",
            "public_address = \"gate.example:2222\"\nupload_memory_mib = 0",
            "public_address = \"gate.example:2222\"\nsession_idle_minutes = 0",
            "public_address = \"gate.example:2222\"\naudit_file_keep = 0",
        ] {
            assert!(load(text).is_err(), "{text:?}");
        }
        for text in [
            "public_address = \"gate.example:2222\"\nupload_memory_mib = 32",
            "public_address = \"gate.example:2222\"\nmax_body_mib = 128\nupload_memory_mib = 64",
        ] {
            let error = format!("{:#}", load(text).expect_err(text));
            assert!(
                error.contains("upload_memory_mib") && error.contains("max_body_mib"),
                "{text:?}: {error}"
            );
        }
    }

    #[test]
    fn public_addresses() {
        for (text, host) in [
            ("gate.example:2222", "gate.example"),
            ("192.0.2.1:2222", "192.0.2.1"),
            ("[2001:db8::1]:2222", "2001:db8::1"),
        ] {
            let address: PublicAddress = text.parse().expect(text);
            assert_eq!(
                (address.host.as_str(), address.port),
                (host, 2222),
                "{text}"
            );
            assert_eq!(address.to_string(), text);
        }
        for text in [
            "",
            "gate.example",
            ":2222",
            "[]:2222",
            "gate .example:2222",
            "gate.example:0",
            "gate.example:65536",
            "2001:db8::1:2222",
        ] {
            assert!(text.parse::<PublicAddress>().is_err(), "{text:?}");
        }
    }
}
