//! Base64 helpers. Payloads use unpadded base64url; SSH keys use standard base64.

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE_NO_PAD};

pub use base64::DecodeError;

/// Encodes bytes as unpadded base64url.
pub fn b64url_encode(bytes: &[u8]) -> String {
    URL_SAFE_NO_PAD.encode(bytes)
}

/// Decodes base64url, with or without padding.
pub fn b64url_decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    URL_SAFE_NO_PAD.decode(text.trim().trim_end_matches('='))
}

/// Encodes bytes as standard base64 without padding (OpenSSH fingerprints).
pub fn b64_encode_no_pad(bytes: &[u8]) -> String {
    STANDARD_NO_PAD.encode(bytes)
}

/// Decodes standard base64, with or without padding (OpenSSH public keys).
pub fn b64_decode(text: &str) -> Result<Vec<u8>, DecodeError> {
    let text = text.trim();
    STANDARD
        .decode(text)
        .or_else(|_| STANDARD_NO_PAD.decode(text.trim_end_matches('=')))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_safe_round_trip_without_padding() {
        let bytes = [0xfb, 0xff, 0x00, 0x10];
        let text = b64url_encode(&bytes);
        assert_eq!(text, "-_8AEA");
        assert_eq!(b64url_decode(&text).unwrap(), bytes);
        assert_eq!(b64url_decode("-_8AEA==").unwrap(), bytes);
    }

    #[test]
    fn standard_accepts_both_paddings() {
        assert_eq!(b64_decode("aGk=").unwrap(), b"hi");
        assert_eq!(b64_decode("aGk").unwrap(), b"hi");
        assert_eq!(b64_encode_no_pad(b"hi"), "aGk");
    }
}
