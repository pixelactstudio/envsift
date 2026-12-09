//! Telling encrypted private keys from unencrypted ones without reading the key material.

use envsift_crypto::encoding::b64_decode;

/// First line of an OpenSSH private key.
const OPENSSH_BEGIN: &str = "-----BEGIN OPENSSH PRIVATE KEY-----"; // gitleaks:allow

/// First line of an encrypted PKCS#8 key.
const PKCS8_ENCRYPTED_BEGIN: &str = "-----BEGIN ENCRYPTED PRIVATE KEY-----"; // gitleaks:allow

/// Magic bytes at the start of an OpenSSH key blob.
const OPENSSH_MAGIC: &[u8] = b"openssh-key-v1\0";

/// Base64 characters needed to reach the cipher name (magic, length and a long cipher name).
const HEADER_CHARS: usize = 80;

/// Whether a private key file is protected by a passphrase.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeyState {
    /// Protected by a passphrase.
    Encrypted,
    /// Anyone who can read the file can use the key.
    Unencrypted,
}

/// The state of the private key in `text`, or `None` when it holds no private key.
pub fn key_state(text: &str) -> Option<KeyState> {
    if text.contains(OPENSSH_BEGIN) {
        return openssh_state(text);
    }
    if text.contains(PKCS8_ENCRYPTED_BEGIN) {
        return Some(KeyState::Encrypted);
    }
    let pem = text
        .lines()
        .any(|line| line.starts_with("-----BEGIN") && line.ends_with("PRIVATE KEY-----"));
    if !pem {
        return None;
    }
    // Traditional PEM keys carry `Proc-Type: 4,ENCRYPTED` when they have a passphrase.
    if text.contains("ENCRYPTED") {
        Some(KeyState::Encrypted)
    } else {
        Some(KeyState::Unencrypted)
    }
}

/// Reads the cipher name of an OpenSSH key: `none` means no passphrase.
fn openssh_state(text: &str) -> Option<KeyState> {
    let body: String = text
        .lines()
        .skip_while(|line| !line.contains(OPENSSH_BEGIN))
        .skip(1)
        .take_while(|line| !line.starts_with("-----END"))
        .flat_map(str::chars)
        .filter(|character| !character.is_whitespace())
        .take(HEADER_CHARS)
        .collect();
    let usable = body.len() - body.len() % 4;
    let bytes = b64_decode(&body[..usable]).ok()?;
    let rest = bytes.strip_prefix(OPENSSH_MAGIC)?;
    let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?);
    let length = usize::try_from(length).ok()?;
    let cipher = rest.get(4..4 + length)?;
    if cipher == b"none" {
        Some(KeyState::Unencrypted)
    } else {
        Some(KeyState::Encrypted)
    }
}

#[cfg(test)]
mod tests {
    use envsift_crypto::encoding::b64_encode_no_pad;

    use super::*;

    fn openssh(cipher: &str) -> String {
        let mut blob = OPENSSH_MAGIC.to_vec();
        let length = u32::try_from(cipher.len()).unwrap();
        blob.extend_from_slice(&length.to_be_bytes());
        blob.extend_from_slice(cipher.as_bytes());
        blob.extend_from_slice(&[0; 64]);
        let body = b64_encode_no_pad(&blob);
        let (first, second) = body.split_at(40);
        let end = OPENSSH_BEGIN.replace("BEGIN", "END");
        format!("{OPENSSH_BEGIN}\n{first}\n{second}\n{end}\n")
    }

    #[test]
    fn reads_the_openssh_cipher() {
        assert_eq!(key_state(&openssh("none")), Some(KeyState::Unencrypted));
        assert_eq!(key_state(&openssh("aes256-ctr")), Some(KeyState::Encrypted));
        assert_eq!(key_state(&format!("{OPENSSH_BEGIN}\n!!\n")), None);
    }

    #[test]
    fn reads_pem_headers() {
        let rsa = format!("-----BEGIN RSA {} KEY-----\nAAAA\n", "PRIVATE");
        assert_eq!(key_state(&rsa), Some(KeyState::Unencrypted));
        let protected = format!("{rsa}Proc-Type: 4,ENCRYPTED\n");
        assert_eq!(key_state(&protected), Some(KeyState::Encrypted));
        let pkcs8 = format!("{PKCS8_ENCRYPTED_BEGIN}\nAAAA\n");
        assert_eq!(key_state(&pkcs8), Some(KeyState::Encrypted));
        assert_eq!(key_state("ssh-ed25519 AAAA user@host"), None);
    }
}
