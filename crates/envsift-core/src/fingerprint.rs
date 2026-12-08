//! Salted value fingerprints.
//!
//! A fingerprint is `hex(HMAC-SHA256(salt, value))[0..16]` with a random 32 byte salt per
//! report. The salt is never stored, so fingerprints only compare values within one report.

/// Number of hex characters in a fingerprint.
pub const FINGERPRINT_LEN: usize = 16;

/// Number of random bytes in a report salt.
pub const SALT_LEN: usize = 32;

/// Returns true when `text` has the fingerprint format (16 lowercase hex characters).
pub fn is_fingerprint(text: &str) -> bool {
    let is_lower_hex = |byte: u8| matches!(byte, b'0'..=b'9' | b'a'..=b'f');
    text.len() == FINGERPRINT_LEN && text.bytes().all(is_lower_hex)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognises_fingerprints() {
        assert!(is_fingerprint("0123456789abcdef"));
        assert!(!is_fingerprint("0123456789ABCDEF"));
        assert!(!is_fingerprint("0123"));
    }
}
