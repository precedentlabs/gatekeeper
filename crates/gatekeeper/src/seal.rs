//! Upstream API keys at rest: `v1:` + base64url(nonce || ciphertext || tag), AES-256-GCM with the
//! endpoint id as associated data. There is no plaintext form.

use std::path::Path;

use anyhow::Context as _;
use aws_lc_rs::aead::{AES_256_GCM, Aad, NONCE_LEN, Nonce, RandomizedNonceKey};
use base64::{Engine as _, engine::general_purpose::URL_SAFE_NO_PAD};
use gk_proto::private_file;

const PREFIX: &str = "v1:";

/// Seals and opens API keys with the key in `master.key`.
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

    pub fn seal(&self, endpoint_id: i64, api_key: &str) -> anyhow::Result<String> {
        let mut ciphertext = api_key.as_bytes().to_vec();
        let nonce = self
            .0
            .seal_in_place_append_tag(aad(endpoint_id), &mut ciphertext)
            .context("sealing an API key")?;
        let mut sealed = PREFIX.to_owned();
        URL_SAFE_NO_PAD.encode_string(
            [nonce.as_ref().as_slice(), &ciphertext].concat(),
            &mut sealed,
        );
        Ok(sealed)
    }

    /// Fails when `sealed` was changed, belongs to another endpoint or was never sealed.
    pub fn open(&self, endpoint_id: i64, sealed: &str) -> anyhow::Result<String> {
        self.try_open(endpoint_id, sealed).with_context(|| {
            format!("the stored API key of endpoint {endpoint_id} cannot be opened")
        })
    }

    fn try_open(&self, endpoint_id: i64, sealed: &str) -> Option<String> {
        let mut bytes = URL_SAFE_NO_PAD.decode(sealed.strip_prefix(PREFIX)?).ok()?;
        let (nonce, ciphertext) = bytes.split_at_mut_checked(NONCE_LEN)?;
        let nonce = Nonce::try_assume_unique_for_key(nonce).ok()?;
        let api_key = self
            .0
            .open_in_place(nonce, aad(endpoint_id), ciphertext)
            .ok()?;
        String::from_utf8(api_key.to_vec()).ok()
    }
}

fn aad(endpoint_id: i64) -> Aad<[u8; 8]> {
    Aad::from(endpoint_id.to_be_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    const API_KEY: &str = "sk-upstream";

    fn cipher() -> Cipher {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("master.key");
        Cipher::create_key(&path).expect("new key");
        Cipher::load(&path).expect("loads the new key")
    }

    #[test]
    fn seals_and_opens() {
        let cipher = cipher();
        let sealed = cipher.seal(7, API_KEY).expect("seals");
        assert_ne!(
            sealed,
            cipher.seal(7, API_KEY).expect("seals"),
            "nonces repeat"
        );
        assert_eq!(cipher.open(7, &sealed).expect("opens"), API_KEY);
    }

    #[test]
    fn opens_nothing_else() {
        let cipher = cipher();
        let sealed = cipher.seal(7, API_KEY).expect("seals");
        cipher.open(8, &sealed).expect_err("another endpoint");
        self::cipher()
            .open(7, &sealed)
            .expect_err("another master key");
        cipher.open(7, API_KEY).expect_err("plain text");
        cipher
            .open(7, &sealed[PREFIX.len()..])
            .expect_err("no prefix");
        cipher.open(7, "v1:AAAA").expect_err("shorter than a nonce");

        let bytes = URL_SAFE_NO_PAD
            .decode(&sealed[PREFIX.len()..])
            .expect("base64url");
        for at in 0..bytes.len() {
            let mut bytes = bytes.clone();
            bytes[at] ^= 1;
            let changed = format!("{PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
            assert!(cipher.open(7, &changed).is_err(), "byte {at} changed");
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
