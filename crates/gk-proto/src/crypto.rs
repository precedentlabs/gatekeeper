//! The whole crypto requirement: post-quantum hybrids, P-384 or larger, AES-256.
//! Nothing may weaken it, so there is no setting, feature or fallback here.

use std::borrow::Cow;

use russh::{
    Preferred, cipher, compression, kex,
    keys::{
        Algorithm, HashAlg, PrivateKey, PublicKey,
        ssh_key::{self, Fingerprint},
    },
};

/// The only algorithm for host keys and user keys.
pub const KEY_ALGORITHM: Algorithm = Algorithm::MlDsa87P384;

/// The algorithms both ends of the tunnel offer.
pub fn preferred() -> Preferred {
    Preferred {
        kex: Cow::Borrowed(&[
            kex::MLKEM1024NISTP384_SHA384,
            kex::EXTENSION_SUPPORT_AS_CLIENT,
            kex::EXTENSION_SUPPORT_AS_SERVER,
            kex::EXTENSION_OPENSSH_STRICT_KEX_AS_CLIENT,
            kex::EXTENSION_OPENSSH_STRICT_KEX_AS_SERVER,
        ]),
        key: Cow::Borrowed(&[KEY_ALGORITHM]),
        host_key_certificates: Cow::Borrowed(&[]),
        cipher: Cow::Borrowed(&[cipher::AES_256_GCM]),
        mac: Preferred::DEFAULT.mac, // unused: AES-GCM authenticates on its own
        compression: Cow::Borrowed(&[compression::NONE]),
    }
}

/// Creates a host key or user key. Fails only when the key type is not compiled into `ssh-key`.
pub fn generate_key() -> ssh_key::Result<PrivateKey> {
    PrivateKey::random(&mut rand::rng(), KEY_ALGORITHM)
}

/// The SHA-512 fingerprint that identifies a key everywhere.
pub fn fingerprint(key: &PublicKey) -> Fingerprint {
    key.fingerprint(HashAlg::Sha512)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn names<T: AsRef<str>>(list: &[T]) -> Vec<&str> {
        list.iter().map(AsRef::as_ref).collect()
    }

    #[test]
    fn only_the_required_algorithms_are_offered() {
        let offered = preferred();
        assert_eq!(
            names(&offered.kex),
            [
                "mlkem1024nistp384-sha384",
                "ext-info-c",
                "ext-info-s",
                "kex-strict-c-v00@openssh.com",
                "kex-strict-s-v00@openssh.com",
            ]
        );
        let keys: Vec<_> = offered.key.iter().map(ToString::to_string).collect();
        assert_eq!(keys, ["ssh-mldsa87-p384"]);
        assert_eq!(names(&offered.cipher), ["aes256-gcm@openssh.com"]);
        assert_eq!(names(&offered.compression), ["none"]);
        assert!(offered.host_key_certificates.is_empty());
    }

    #[test]
    fn generated_keys_have_the_required_type_and_a_sha512_fingerprint() {
        let key = generate_key().expect("the key type is compiled in");
        assert_eq!(key.algorithm().as_str(), "ssh-mldsa87-p384");
        let fingerprint = fingerprint(key.public_key()).to_string();
        assert!(fingerprint.starts_with("SHA512:"), "{fingerprint}");
    }
}
