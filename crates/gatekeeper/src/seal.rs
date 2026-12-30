//! Upstream API keys and user tokens at rest: `v1:` + base64url(nonce || ciphertext || tag),
//! AES-256-GCM with the [`Realm`] and the [`Owner`] as associated data. There is no plaintext form.

use std::{fmt, path::Path, sync::Arc};

use anyhow::Context as _;
use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gk_proto::private_file;

use crate::realm::Realm;

const PREFIX: &str = "v1:";

/// The key in `master.key`.
pub struct MasterKey(Arc<RandomizedNonceKey>);

/// Seals and opens the API keys and user tokens of one realm with the [`MasterKey`]. What it seals
/// is of no use in the database of another realm.
#[derive(Clone)]
pub struct Cipher {
    key: Arc<RandomizedNonceKey>,
    realm: Realm,
}

impl MasterKey {
    /// Writes a new random key to `path`. Refuses to replace one: everything sealed with it would
    /// be lost.
    pub fn create(path: &Path) -> anyhow::Result<()> {
        private_file::create(path, &rand::random::<[u8; 32]>())
            .with_context(|| format!("creating the master key {}", path.display()))
    }

    /// Loads the key at `path`: exactly 32 bytes in a private file.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let context = || format!("loading the master key {}", path.display());
        let key = private_file::read(path).with_context(context)?;
        RandomizedNonceKey::new(&AES_256_GCM, &key)
            .map(|key| Self(Arc::new(key)))
            .with_context(|| format!("{}: it must be 32 bytes", context()))
    }

    pub fn cipher(&self, realm: Realm) -> Cipher {
        Cipher {
            key: Arc::clone(&self.0),
            realm,
        }
    }
}

impl Cipher {
    pub fn seal(&self, owner: Owner, plain: &str) -> anyhow::Result<String> {
        let mut ciphertext = plain.as_bytes().to_vec();
        let nonce = self
            .key
            .seal_in_place_append_tag(self.aad(owner), &mut ciphertext)
            .with_context(|| format!("sealing the {owner}"))?;
        let mut sealed = PREFIX.to_owned();
        URL_SAFE_NO_PAD.encode_string(
            [nonce.as_ref().as_slice(), &ciphertext].concat(),
            &mut sealed,
        );
        Ok(sealed)
    }

    /// Fails when `sealed` was changed, belongs to another owner or was never sealed.
    pub fn open(&self, owner: Owner, sealed: &str) -> anyhow::Result<String> {
        self.try_open(owner, sealed)
            .with_context(|| format!("the stored {owner} cannot be opened"))
    }

    fn try_open(&self, owner: Owner, sealed: &str) -> Option<String> {
        let mut bytes = URL_SAFE_NO_PAD.decode(sealed.strip_prefix(PREFIX)?).ok()?;
        let (nonce, ciphertext) = bytes.split_at_mut_checked(NONCE_LEN)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let aad = self.aad(owner);
        let plain = self.key.open_in_place(nonce, aad, ciphertext).ok()?;
        String::from_utf8(plain.to_vec()).ok()
    }

    fn aad(&self, owner: Owner) -> Aad<Vec<u8>> {
        let mut aad = match self.realm {
            Realm::Service => b"service".to_vec(),
            Realm::Tenant(id) => [b"tenant".as_slice(), &id.to_be_bytes()].concat(),
        };
        match owner {
            Owner::Endpoint(id) => aad.extend(id.to_be_bytes()),
            Owner::UserToken {
                user_id,
                provider_id,
            } => {
                aad.extend(b"user-token");
                aad.extend(user_id.to_be_bytes());
                aad.extend(provider_id.to_be_bytes());
            }
        }
        Aad::from(aad)
    }
}

/// Whose secret a sealed text is: it opens for this owner only.
#[derive(Clone, Copy)]
pub enum Owner {
    /// The API key of an endpoint.
    Endpoint(i64),
    UserToken {
        user_id: i64,
        provider_id: i64,
    },
}

/// Ids only: what a log line may say about a secret.
impl fmt::Display for Owner {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Endpoint(id) => write!(f, "API key of endpoint {id}"),
            Self::UserToken {
                user_id,
                provider_id,
            } => write!(f, "token of user {user_id} for provider {provider_id}"),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const API_KEY: &str = "sk-upstream";
    const ENDPOINT: Owner = Owner::Endpoint(7);
    const TOKEN: Owner = Owner::UserToken {
        user_id: 7,
        provider_id: 7,
    };

    const TENANT: Realm = Realm::Tenant(7);

    fn master_key() -> MasterKey {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("master.key");
        MasterKey::create(&path).expect("new key");
        MasterKey::load(&path).expect("loads the new key")
    }

    fn cipher() -> Cipher {
        master_key().cipher(TENANT)
    }

    #[test]
    fn seals_and_opens() {
        let cipher = cipher();
        for owner in [ENDPOINT, TOKEN] {
            let sealed = cipher.seal(owner, API_KEY).expect("seals");
            assert_ne!(
                sealed,
                cipher.seal(owner, API_KEY).expect("seals"),
                "nonces repeat for the {owner}"
            );
            assert_eq!(cipher.open(owner, &sealed).expect("opens"), API_KEY);
        }
    }

    #[test]
    fn stored_secrets_still_open() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("master.key");
        private_file::create(&path, &[7; 32]).expect("new file");
        let key = MasterKey::load(&path).expect("a valid key");
        let token = Owner::UserToken {
            user_id: 7,
            provider_id: 8,
        };
        // Made with another implementation of AES-GCM.
        for (realm, owner, sealed) in [
            (
                TENANT,
                ENDPOINT,
                "v1:AQEBAQEBAQEBAQEBBYqkwuDMmHy0tbHANGXdFfE8o2BJpXSmygIy",
            ),
            (
                TENANT,
                token,
                "v1:AgICAgICAgICAgICad_EciuYwVV_MetRx9b_6FzUtbIU-J-HCjJ6",
            ),
            (
                Realm::Service,
                ENDPOINT,
                "v1:AwMDAwMDAwMDAwMDVpWOdipbKjAfIS5RCK8LyW1CbiD9HR3LGEBC",
            ),
        ] {
            let opened = key
                .cipher(realm)
                .open(owner, sealed)
                .expect("stored before");
            assert_eq!(opened, API_KEY, "{realm:?}: {owner}");
        }
    }

    #[test]
    fn opens_nothing_else() {
        let cipher = cipher();
        let token = |user_id, provider_id| Owner::UserToken {
            user_id,
            provider_id,
        };
        for (sealed_for, opened_as, case) in [
            (ENDPOINT, Owner::Endpoint(8), "another endpoint"),
            (ENDPOINT, TOKEN, "a token with the same number"),
            (TOKEN, ENDPOINT, "an endpoint with the same number"),
            (TOKEN, token(8, 7), "another user"),
            (TOKEN, token(7, 8), "another provider"),
            (token(1, 2), token(2, 1), "user and provider swapped"),
        ] {
            let sealed = cipher.seal(sealed_for, API_KEY).expect("seals");
            cipher.open(opened_as, &sealed).expect_err(case);
        }
        let key = master_key();
        for owner in [ENDPOINT, TOKEN] {
            let sealed = key.cipher(TENANT).seal(owner, API_KEY).expect("seals");
            for realm in [Realm::Tenant(8), Realm::Service] {
                let opened = key.cipher(realm).open(owner, &sealed);
                opened.expect_err("another realm");
            }
        }
        let sealed = cipher.seal(ENDPOINT, API_KEY).expect("seals");
        self::cipher()
            .open(ENDPOINT, &sealed)
            .expect_err("another master key");
        cipher.open(ENDPOINT, API_KEY).expect_err("plain text");
        cipher
            .open(ENDPOINT, &sealed[PREFIX.len()..])
            .expect_err("no prefix");
        cipher
            .open(ENDPOINT, "v1:AAAA")
            .expect_err("shorter than a nonce");

        let bytes = URL_SAFE_NO_PAD
            .decode(&sealed[PREFIX.len()..])
            .expect("base64url");
        for at in 0..bytes.len() {
            let mut bytes = bytes.clone();
            bytes[at] ^= 1;
            let changed = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
            assert!(
                cipher.open(ENDPOINT, &changed).is_err(),
                "byte {at} changed"
            );
        }
    }

    #[test]
    fn the_master_key_is_strict() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("master.key");
        assert!(
            MasterKey::load(&path).is_err(),
            "a missing key is not replaced"
        );
        MasterKey::create(&path).expect("new key");
        assert!(MasterKey::create(&path).is_err(), "an existing key is kept");
        for length in [0, 16, 31, 33] {
            let path = dir.path().join(format!("{length}.key"));
            private_file::create(&path, &vec![1; length]).expect("new file");
            assert!(MasterKey::load(&path).is_err(), "{length} bytes");
        }
    }
}
