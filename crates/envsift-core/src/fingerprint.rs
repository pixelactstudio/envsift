//! Salted value fingerprints.
//!
//! A fingerprint is `hex(HMAC-SHA256(salt, value))[0..16]` with a random 32 byte salt per
//! report. The salt is never stored, so fingerprints only compare values within one report.

use std::fmt;

use hmac::{Hmac, Mac};
use sha2::Sha256;

/// Number of hex characters in a fingerprint.
pub const FINGERPRINT_LEN: usize = 16;

/// Number of random bytes in a report salt.
pub const SALT_LEN: usize = 32;

const HEX: &[u8; 16] = b"0123456789abcdef";

/// The salt could not be generated.
#[derive(Debug, thiserror::Error)]
#[error("could not generate a random salt: {0}")]
pub struct FingerprintError(String);

/// Makes salted fingerprints. Equal values get equal fingerprints from the same instance only.
#[derive(Clone)]
pub struct Fingerprinter {
    mac: Hmac<Sha256>,
}

impl Fingerprinter {
    /// A fingerprinter with a fresh random salt from the operating system.
    pub fn new() -> Result<Self, FingerprintError> {
        let mut salt = [0_u8; SALT_LEN];
        getrandom::fill(&mut salt).map_err(|error| FingerprintError(error.to_string()))?;
        Ok(Self::with_salt(&salt))
    }

    /// A fingerprinter with a known salt. Use it in tests only: a fixed salt makes fingerprints
    /// comparable across reports.
    pub fn with_salt(salt: &[u8; SALT_LEN]) -> Self {
        let mac = match Hmac::<Sha256>::new_from_slice(salt) {
            Ok(mac) => mac,
            Err(error) => unreachable!("HMAC accepts keys of any length: {error}"),
        };
        Self { mac }
    }

    /// The fingerprint of `value`: 16 lowercase hex characters.
    pub fn fingerprint(&self, value: &str) -> String {
        let mut mac = self.mac.clone();
        mac.update(value.as_bytes());
        let digest = mac.finalize().into_bytes();
        let mut text = String::with_capacity(FINGERPRINT_LEN);
        for byte in digest.iter().take(FINGERPRINT_LEN / 2) {
            text.push(char::from(HEX[usize::from(byte >> 4)]));
            text.push(char::from(HEX[usize::from(byte & 0x0f)]));
        }
        text
    }
}

impl fmt::Debug for Fingerprinter {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.write_str("Fingerprinter(salt hidden)")
    }
}

/// Returns true when `text` has the fingerprint format (16 lowercase hex characters).
pub fn is_fingerprint(text: &str) -> bool {
    let is_lower_hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    text.len() == FINGERPRINT_LEN && text.bytes().all(is_lower_hex)
}

#[cfg(test)]
mod tests {
    use std::fmt::Write as _;

    use super::*;

    #[test]
    fn recognises_fingerprints() {
        assert!(is_fingerprint("0123456789abcdef"));
        assert!(!is_fingerprint("0123456789ABCDEF"));
        assert!(!is_fingerprint("0123"));
    }

    #[test]
    fn is_stable_within_a_salt() {
        let fingerprinter = Fingerprinter::with_salt(&[7; SALT_LEN]);
        let first = fingerprinter.fingerprint("value");
        assert!(is_fingerprint(&first));
        assert_eq!(first, fingerprinter.fingerprint("value"));
        assert_ne!(first, fingerprinter.fingerprint("other value"));
    }

    #[test]
    fn differs_across_salts() {
        let first = Fingerprinter::with_salt(&[1; SALT_LEN]).fingerprint("value");
        let second = Fingerprinter::with_salt(&[2; SALT_LEN]).fingerprint("value");
        assert_ne!(first, second);
    }

    #[test]
    fn matches_hmac_sha256() {
        // RFC 4231 test case 2 uses the key "Jefe", which is not 32 bytes, so compare against the
        // same construction with a known 32 byte key instead.
        let salt = [0x0b; SALT_LEN];
        let mut mac = Hmac::<Sha256>::new_from_slice(&salt).unwrap();
        mac.update(b"Hi There");
        let digest = mac.finalize().into_bytes();
        let mut expected = String::new();
        for byte in &digest[..8] {
            write!(expected, "{byte:02x}").unwrap();
        }
        let fingerprint = Fingerprinter::with_salt(&salt).fingerprint("Hi There");
        assert_eq!(fingerprint, expected);
    }

    #[test]
    fn random_salts_differ() {
        let first = Fingerprinter::new().unwrap().fingerprint("value");
        let second = Fingerprinter::new().unwrap().fingerprint("value");
        assert_ne!(first, second);
        assert!(format!("{:?}", Fingerprinter::new().unwrap()).contains("hidden"));
    }
}
