//! Public keys envsift can encrypt to: `ssh-ed25519`, `ssh-rsa` and age X25519 (`age1...`).
//!
//! Fingerprints follow OpenSSH: `SHA256:` + unpadded base64 of the SHA-256 of the key blob, so
//! they match `ssh-keygen -lf` and GitHub's key settings page. age recipients have no blob, so
//! their fingerprint is the SHA-256 of the recipient text in the same notation.

use std::fmt;
use std::str::FromStr;

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::encoding::{b64_decode, b64_encode_no_pad};
use crate::error::{Error, Result};

/// Supported public key types.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum KeyType {
    /// OpenSSH Ed25519 key.
    #[serde(rename = "ssh-ed25519")]
    SshEd25519,
    /// OpenSSH RSA key (2048 bits or more).
    #[serde(rename = "ssh-rsa")]
    SshRsa,
    /// age X25519 recipient (`age1...`), for example from `envsift init`.
    #[serde(rename = "age")]
    Age,
}

impl KeyType {
    /// Name used in files and output.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::SshEd25519 => "ssh-ed25519",
            Self::SshRsa => "ssh-rsa",
            Self::Age => "age",
        }
    }

    /// Parses a name written by [`KeyType::as_str`].
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "ssh-ed25519" => Some(Self::SshEd25519),
            "ssh-rsa" => Some(Self::SshRsa),
            "age" => Some(Self::Age),
            _ => None,
        }
    }

    /// Whether this is an SSH key (as opposed to an age recipient).
    pub fn is_ssh(self) -> bool {
        matches!(self, Self::SshEd25519 | Self::SshRsa)
    }
}

impl fmt::Display for KeyType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Why a key line was not accepted.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KeyProblem {
    /// A valid key of a type envsift cannot encrypt to (for example ECDSA or security keys).
    Unsupported(String),
    /// Not a valid key.
    Invalid(String),
}

impl fmt::Display for KeyProblem {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Unsupported(kind) => write!(f, "{kind} keys are not supported"),
            Self::Invalid(reason) => f.write_str(reason),
        }
    }
}

/// A public key in canonical text form (`ssh-ed25519 AAAA...` without comment, or `age1...`).
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct PublicKey {
    key_type: KeyType,
    text: String,
    fingerprint: String,
}

impl PublicKey {
    /// Parses one key line. Comments after an SSH key are dropped.
    pub fn parse(line: &str) -> std::result::Result<Self, KeyProblem> {
        let line = line.trim();
        if line.starts_with("age1") {
            return parse_age(line);
        }
        let mut parts = line.split_whitespace();
        let (Some(kind), Some(blob)) = (parts.next(), parts.next()) else {
            return Err(KeyProblem::Invalid("expected `<type> <base64>`".into()));
        };
        let key_type = match kind {
            "ssh-ed25519" => KeyType::SshEd25519,
            "ssh-rsa" => KeyType::SshRsa,
            other
                if other.starts_with("ssh-")
                    || other.starts_with("ecdsa-")
                    || other.starts_with("sk-") =>
            {
                return Err(KeyProblem::Unsupported(other.to_owned()));
            }
            _ => return Err(KeyProblem::Invalid("unknown key format".into())),
        };
        let bytes = b64_decode(blob).map_err(|_| KeyProblem::Invalid("bad base64".into()))?;
        let text = format!("{kind} {blob}");
        if let Err(error) = age::ssh::Recipient::from_str(&text) {
            return Err(match error {
                age::ssh::ParseRecipientKeyError::RsaModulusTooSmall => {
                    KeyProblem::Unsupported("ssh-rsa below 2048 bits".into())
                }
                age::ssh::ParseRecipientKeyError::RsaModulusTooLarge => {
                    KeyProblem::Unsupported("ssh-rsa above 4096 bits".into())
                }
                age::ssh::ParseRecipientKeyError::Unsupported(kind) => {
                    KeyProblem::Unsupported(kind)
                }
                age::ssh::ParseRecipientKeyError::Ignore
                | age::ssh::ParseRecipientKeyError::Invalid(_) => {
                    KeyProblem::Invalid("not a valid SSH public key".into())
                }
            });
        }
        Ok(Self {
            key_type,
            fingerprint: fingerprint_of(&bytes),
            text,
        })
    }

    /// Key type.
    pub fn key_type(&self) -> KeyType {
        self.key_type
    }

    /// Canonical text form.
    pub fn text(&self) -> &str {
        &self.text
    }

    /// `SHA256:...` fingerprint.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The raw SSH key blob (wire format), for SSH keys.
    pub fn ssh_blob(&self) -> Option<Vec<u8>> {
        if !self.key_type.is_ssh() {
            return None;
        }
        let blob = self.text.split_whitespace().nth(1)?;
        b64_decode(blob).ok()
    }

    /// The age recipient for this key.
    pub fn to_recipient(&self) -> Result<Box<dyn age::Recipient>> {
        let recipient: Box<dyn age::Recipient> = match self.key_type {
            KeyType::Age => Box::new(
                age::x25519::Recipient::from_str(&self.text)
                    .map_err(|reason| self.invalid(reason))?,
            ),
            KeyType::SshEd25519 | KeyType::SshRsa => Box::new(
                age::ssh::Recipient::from_str(&self.text)
                    .map_err(|_| self.invalid("not a valid SSH public key"))?,
            ),
        };
        Ok(recipient)
    }

    fn invalid(&self, reason: &str) -> Error {
        Error::InvalidKey(format!("{}: {reason}", self.fingerprint))
    }
}

impl fmt::Display for PublicKey {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.text)
    }
}

fn parse_age(line: &str) -> std::result::Result<PublicKey, KeyProblem> {
    let text = line.split_whitespace().next().unwrap_or_default();
    age::x25519::Recipient::from_str(text)
        .map_err(|reason| KeyProblem::Invalid(format!("not a valid age recipient ({reason})")))?;
    Ok(PublicKey {
        key_type: KeyType::Age,
        fingerprint: fingerprint_of(text.as_bytes()),
        text: text.to_owned(),
    })
}

/// OpenSSH style SHA-256 fingerprint of some bytes.
pub fn fingerprint_of(bytes: &[u8]) -> String {
    format!("SHA256:{}", b64_encode_no_pad(&Sha256::digest(bytes)))
}

/// Keys that parsed, plus one warning per line that did not.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedKeys {
    /// Supported keys, without duplicates, in input order.
    pub keys: Vec<PublicKey>,
    /// Human readable warnings for skipped lines (never contain the key itself).
    pub warnings: Vec<String>,
}

/// Parses many key lines, skipping blank lines, comments and unsupported keys with warnings.
pub fn parse_keys<'a>(lines: impl IntoIterator<Item = &'a str>) -> ParsedKeys {
    let mut parsed = ParsedKeys::default();
    for line in lines {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        match PublicKey::parse(line) {
            Ok(key) => {
                if !parsed.keys.contains(&key) {
                    parsed.keys.push(key);
                }
            }
            Err(problem) => parsed.warnings.push(format!("skipped a key: {problem}")),
        }
    }
    parsed
}

#[cfg(test)]
mod tests {
    use ssh_key::private::Ed25519Keypair;

    use super::*;

    fn ed25519_line(seed: u8) -> String {
        let keypair = Ed25519Keypair::from_seed(&[seed; 32]);
        let private = ssh_key::PrivateKey::from(keypair);
        private.public_key().to_openssh().unwrap()
    }

    #[test]
    fn parses_ed25519_and_matches_ssh_key_fingerprint() {
        let line = format!("{} alice@laptop", ed25519_line(7));
        let key = PublicKey::parse(&line).unwrap();
        assert_eq!(key.key_type(), KeyType::SshEd25519);
        assert!(!key.text().contains("alice@laptop"));
        let expected = ssh_key::PublicKey::from_openssh(&line)
            .unwrap()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string();
        assert_eq!(key.fingerprint(), expected);
        assert!(key.ssh_blob().is_some());
        assert!(key.to_recipient().is_ok());
    }

    /// Public test vector from the age crate (a 2048-bit RSA key).
    const RSA_2048: &str = "ssh-rsa AAAAB3NzaC1yc2EAAAADAQABAAABAQDE7nIXTGNuaRBN9toI/wNALuQec8mvlt0iJ7o3OaD2UvoKHJ7S8rmIn4FiQDUed/Vac3OhUibei1k+TBmm16u2Rj3klgWZOIDgi8d4vXKI5N3YBhxr3jsQ+kz1c+iZ4z/tTtz306+4K46XViVMWwyyg9j82Jn41mOAy9vdeDIfQ5fLeaGqn5KwlT61GNkZ+ozWK/ZNlQIlNCcoXxhJULIs9XrtczWyVBAea1nlDo0WHODePxoJjmsNHrpQXn5mf9O83xs10qfTUjnRUt48jRmedFy4tcra3QGmSTQ3KZne+wXXSb0cIpXLGvZjQSPHgG1hc4r3uBpiSzvesGLv79XL alice@rust";

    #[test]
    fn parses_rsa_keys() {
        let key = PublicKey::parse(RSA_2048).unwrap();
        assert_eq!(key.key_type(), KeyType::SshRsa);
        let expected = ssh_key::PublicKey::from_openssh(RSA_2048)
            .unwrap()
            .fingerprint(ssh_key::HashAlg::Sha256)
            .to_string();
        assert_eq!(key.fingerprint(), expected);
        assert!(key.to_recipient().is_ok());
    }

    #[test]
    fn parses_age_recipients() {
        let identity = age::x25519::Identity::generate();
        let recipient = identity.to_public().to_string();
        let key = PublicKey::parse(&recipient).unwrap();
        assert_eq!(key.key_type(), KeyType::Age);
        assert_eq!(key.text(), recipient);
        assert!(key.fingerprint().starts_with("SHA256:"));
        assert!(key.ssh_blob().is_none());
        assert!(PublicKey::parse("age1notarecipient").is_err());
    }

    #[test]
    fn skips_unsupported_and_invalid_lines_with_warnings() {
        let good = ed25519_line(1);
        let lines = [
            good.as_str(),
            "",
            "# comment",
            "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTY=",
            "sk-ssh-ed25519@openssh.com AAAA",
            "ssh-ed25519 !!!",
            good.as_str(),
        ];
        let parsed = parse_keys(lines);
        assert_eq!(parsed.keys.len(), 1);
        assert_eq!(parsed.warnings.len(), 3);
        assert!(parsed.warnings[0].contains("ecdsa-sha2-nistp256"));
    }

    #[test]
    fn key_types_round_trip_names() {
        for kind in [KeyType::SshEd25519, KeyType::SshRsa, KeyType::Age] {
            assert_eq!(KeyType::parse(kind.as_str()), Some(kind));
        }
        assert_eq!(KeyType::parse("dsa"), None);
    }
}
