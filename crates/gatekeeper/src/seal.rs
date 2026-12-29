//! Upstream API keys and user tokens at rest: `v1:` + base64url(nonce || ciphertext || tag),
//! AES-256-GCM with the [`Owner`] as associated data. There is no plaintext form.

use std::{fmt, path::Path};

use anyhow::Context as _;
use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gk_proto::private_file;

const PREFIX: &str = "v1:";

/// Seals and opens API keys and user tokens with the key in `master.key`.
pub struct Cipher(RandomizedNonceKey);

impl Cipher {
    /// Writes a new random key to `path`. Refuses to replace one: everything sealed with it would
    /// be lost.
    pub fn create_key(path: &Path) -> anyhow::Result<()> {
        private_file::create(path, &rand::random::<[u8; 32]>())
            .with_context(|| format!("creating the master key {}", path.display()))
    }

    /// Loads the key at `path`: exactly 32 bytes in a private file.
    pub fn load(path: &Path) -> anyhow::Result<Self> {
        let context = || format!("loading the master key {}", path.display());
        let key = private_file::read(path).with_context(context)?;
        RandomizedNonceKey::new(&AES_256_GCM, &key)
            .map(Self)
            .with_context(|| format!("{}: it must be 32 bytes", context()))
    }

    pub fn seal(&self, owner: Owner, plain: &str) -> anyhow::Result<String> {
        let mut ciphertext = plain.as_bytes().to_vec();
        let nonce = self
            .0
            .seal_in_place_append_tag(owner.aad(), &mut ciphertext)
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
        let plain = self.0.open_in_place(nonce, owner.aad(), ciphertext).ok()?;
        String::from_utf8(plain.to_vec()).ok()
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

impl Owner {
    /// An endpoint's is its id alone, as in v0.1.0: keys sealed then still open.
    fn aad(self) -> Aad<Vec<u8>> {
        Aad::from(match self {
            Self::Endpoint(id) => id.to_be_bytes().to_vec(),
            Self::UserToken {
                user_id,
                provider_id,
            } => [
                b"user-token".as_slice(),
                &user_id.to_be_bytes(),
                &provider_id.to_be_bytes(),
            ]
            .concat(),
        })
    }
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

    fn cipher() -> Cipher {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("master.key");
        Cipher::create_key(&path).expect("new key");
        Cipher::load(&path).expect("loads the new key")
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
        let cipher = Cipher::load(&path).expect("a valid key");
        let token = Owner::UserToken {
            user_id: 7,
            provider_id: 8,
        };
        for (owner, sealed, case) in [
            (
                ENDPOINT,
                "v1:qHq3UygRaKENG1A7ZTvD5kcu2P5lXjRBK00sxoNIbmJOKa9TtS8V",
                "sealed by v0.1.0",
            ),
            (
                token,
                "v1:vlJ4FhoekixkDybMKf5H1ruiI2Ac_ohynr0XRit3lvC92QMv2uwr",
                "a user token",
            ),
        ] {
            assert_eq!(cipher.open(owner, sealed).expect(case), API_KEY, "{case}");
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
            Cipher::load(&path).is_err(),
            "a missing key is not replaced"
        );
        Cipher::create_key(&path).expect("new key");
        assert!(
            Cipher::create_key(&path).is_err(),
            "an existing key is kept"
        );
        for length in [0, 16, 31, 33] {
            let path = dir.path().join(format!("{length}.key"));
            private_file::create(&path, &vec![1; length]).expect("new file");
            assert!(Cipher::load(&path).is_err(), "{length} bytes");
        }
    }
}
