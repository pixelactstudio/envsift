//! The per-environment data key and the value cipher.
//!
//! Each environment has a random 32-byte data key. Values are encrypted with
//! XChaCha20-Poly1305 under that key, with a random 24-byte nonce and the associated data
//! `envsift:v1:<environment>:<VARIABLE>`, so a ciphertext cannot be moved to another variable
//! or environment without failing to decrypt. The data key itself is wrapped (age-encrypted)
//! for every member who can read the environment.

use chacha20poly1305::aead::{Aead, KeyInit, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use rand_core::{OsRng, RngCore};
use zeroize::Zeroizing;

use crate::encoding::{b64url_decode, b64url_encode};
use crate::error::{Error, Result};
use crate::identity::Identities;
use crate::keys::PublicKey;
use crate::seal;

/// Prefix of an encrypted value in `.envsift/<environment>.env`.
pub const VALUE_PREFIX: &str = "enc:v1:";

const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;

/// Additional authenticated data that binds a ciphertext to its environment and variable.
pub fn associated_data(environment: &str, variable: &str) -> String {
    format!("envsift:v1:{environment}:{variable}")
}

/// A 32-byte data key. Wiped from memory when dropped.
#[derive(Clone, PartialEq, Eq)]
pub struct DataKey(Zeroizing<[u8; KEY_LEN]>);

impl std::fmt::Debug for DataKey {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DataKey(..)")
    }
}

impl DataKey {
    /// A new random key.
    pub fn generate() -> Self {
        let mut bytes = Zeroizing::new([0u8; KEY_LEN]);
        OsRng.fill_bytes(bytes.as_mut_slice());
        Self(bytes)
    }

    /// A key from exactly 32 bytes.
    pub fn from_bytes(bytes: &[u8]) -> Result<Self> {
        let array: [u8; KEY_LEN] = bytes
            .try_into()
            .map_err(|_| Error::Decrypt("the data key has the wrong length".into()))?;
        Ok(Self(Zeroizing::new(array)))
    }

    /// Encrypts the key to `recipients` and returns base64url of the age file.
    pub fn wrap(&self, recipients: &[PublicKey]) -> Result<String> {
        let age = seal::encrypt(recipients, self.0.as_slice())?;
        Ok(b64url_encode(&age))
    }

    /// Decrypts a key wrapped with [`DataKey::wrap`].
    pub fn unwrap(wrapped: &str, identities: &Identities) -> Result<Self> {
        let age = b64url_decode(wrapped)
            .map_err(|_| Error::Decrypt("a wrapped data key is not base64url".into()))?;
        let bytes = seal::decrypt(identities, &age)?;
        Self::from_bytes(&bytes)
    }

    fn cipher(&self) -> Result<XChaCha20Poly1305> {
        XChaCha20Poly1305::new_from_slice(self.0.as_slice())
            .map_err(|_| Error::Encrypt("invalid data key".into()))
    }

    /// Encrypts one value: `enc:v1:<base64url(nonce || ciphertext)>`.
    pub fn encrypt_value(&self, environment: &str, variable: &str, value: &str) -> Result<String> {
        let mut nonce = [0u8; NONCE_LEN];
        OsRng.fill_bytes(&mut nonce);
        let aad = associated_data(environment, variable);
        let payload = Payload {
            msg: value.as_bytes(),
            aad: aad.as_bytes(),
        };
        let ciphertext = self
            .cipher()?
            .encrypt(&XNonce::from(nonce), payload)
            .map_err(|_| Error::Encrypt(format!("could not encrypt {variable}")))?;
        let mut blob = Vec::with_capacity(NONCE_LEN + ciphertext.len());
        blob.extend_from_slice(&nonce);
        blob.extend_from_slice(&ciphertext);
        Ok(format!("{VALUE_PREFIX}{}", b64url_encode(&blob)))
    }

    /// Decrypts a value written by [`DataKey::encrypt_value`] for the same environment and
    /// variable.
    pub fn decrypt_value(
        &self,
        environment: &str,
        variable: &str,
        text: &str,
    ) -> Result<Zeroizing<String>> {
        let fail = |reason: &str| Error::Decrypt(format!("{variable} in {environment}: {reason}"));
        let encoded = text
            .trim()
            .strip_prefix(VALUE_PREFIX)
            .ok_or_else(|| fail("not an envsift encrypted value"))?;
        let blob = b64url_decode(encoded).map_err(|_| fail("not base64url"))?;
        if blob.len() < NONCE_LEN + 16 {
            return Err(fail("too short"));
        }
        let (nonce, ciphertext) = blob.split_at(NONCE_LEN);
        let nonce: [u8; NONCE_LEN] = nonce.try_into().map_err(|_| fail("too short"))?;
        let aad = associated_data(environment, variable);
        let payload = Payload {
            msg: ciphertext,
            aad: aad.as_bytes(),
        };
        let plaintext = Zeroizing::new(
            self.cipher()?
                .decrypt(&XNonce::from(nonce), payload)
                .map_err(|_| fail("wrong key, or the value was changed or moved"))?,
        );
        let text = std::str::from_utf8(&plaintext).map_err(|_| fail("not UTF-8"))?;
        Ok(Zeroizing::new(text.to_owned()))
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn binds_environment_and_variable() {
        assert_eq!(
            associated_data("production", "DATABASE_URL"),
            "envsift:v1:production:DATABASE_URL"
        );
    }

    #[test]
    fn values_round_trip() {
        let key = DataKey::generate();
        let encrypted = key.encrypt_value("dev", "API_KEY", "abc").unwrap();
        assert!(encrypted.starts_with(VALUE_PREFIX));
        assert_eq!(
            key.decrypt_value("dev", "API_KEY", &encrypted)
                .unwrap()
                .as_str(),
            "abc"
        );
    }

    #[test]
    fn same_value_encrypts_differently() {
        let key = DataKey::generate();
        let first = key.encrypt_value("dev", "A", "same").unwrap();
        let second = key.encrypt_value("dev", "A", "same").unwrap();
        assert_ne!(first, second);
    }

    #[test]
    fn swapping_values_between_variables_fails() {
        let key = DataKey::generate();
        let a = key.encrypt_value("dev", "A", "value-a").unwrap();
        let b = key.encrypt_value("dev", "B", "value-b").unwrap();
        assert!(key.decrypt_value("dev", "B", &a).is_err());
        assert!(key.decrypt_value("dev", "A", &b).is_err());
        assert!(key.decrypt_value("prod", "A", &a).is_err());
    }

    #[test]
    fn other_keys_and_tampering_fail() {
        let key = DataKey::generate();
        let encrypted = key.encrypt_value("dev", "A", "value").unwrap();
        assert!(
            DataKey::generate()
                .decrypt_value("dev", "A", &encrypted)
                .is_err()
        );
        let mut blob = b64url_decode(encrypted.strip_prefix(VALUE_PREFIX).unwrap()).unwrap();
        blob[30] ^= 0x01;
        let tampered = format!("{VALUE_PREFIX}{}", b64url_encode(&blob));
        assert!(key.decrypt_value("dev", "A", &tampered).is_err());
        assert!(key.decrypt_value("dev", "A", "plain").is_err());
        assert!(key.decrypt_value("dev", "A", "enc:v1:AAAA").is_err());
    }

    #[test]
    fn wraps_for_recipients() {
        let identity = crate::identity::generate();
        let recipient = PublicKey::parse(&identity.public).unwrap();
        let key = DataKey::generate();
        let wrapped = key.wrap(&[recipient]).unwrap();
        let mut identities = Identities::new();
        let text = crate::identity::identity_file_text(&identity);
        let prompt = crate::identity::no_passphrase();
        identities.add_text(&text, "id", &prompt).unwrap();
        assert_eq!(DataKey::unwrap(&wrapped, &identities).unwrap(), key);
        assert!(DataKey::from_bytes(&[1, 2, 3]).is_err());
        assert!(!format!("{key:?}").contains('1'));
    }

    proptest! {
        #[test]
        fn any_value_round_trips(
            env in "[a-z]{1,10}",
            var in "[A-Z_][A-Z0-9_]{0,20}",
            value in any::<String>(),
        ) {
            let key = DataKey::generate();
            let encrypted = key.encrypt_value(&env, &var, &value).unwrap();
            let decrypted = key.decrypt_value(&env, &var, &encrypted).unwrap();
            prop_assert_eq!(decrypted.as_str(), value.as_str());
        }
    }
}
