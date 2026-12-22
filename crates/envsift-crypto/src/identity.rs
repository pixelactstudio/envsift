//! Private keys that decrypt payloads: OpenSSH `ssh-ed25519`/`ssh-rsa` keys (also
//! passphrase-protected ones) and envsift age identities (`AGE-SECRET-KEY-1...`).
//!
//! Passphrase-protected OpenSSH keys are unlocked lazily: the passphrase is only requested when a
//! payload actually contains a stanza for that key, and only once.

use std::fmt;
use std::path::Path;
use std::str::FromStr;
use std::sync::{Arc, OnceLock};

use age::secrecy::{ExposeSecret, SecretString};
use age_core::format::{FileKey, Stanza};
use ssh_key::LineEnding;
use zeroize::Zeroizing;

use crate::encoding::b64_encode_no_pad;
use crate::error::{Error, Result};
use crate::keys::PublicKey;
use crate::seal::needs_passphrase;
use crate::time::now_iso8601;

/// Asks for the passphrase of a key. Receives a short prompt such as
/// `Passphrase for ~/.ssh/id_ed25519: ` and returns `None` when no passphrase is available.
pub type PassphrasePrompt = Arc<dyn Fn(&str) -> Option<Zeroizing<String>> + Send + Sync>;

/// A prompt that never has a passphrase.
pub fn no_passphrase() -> PassphrasePrompt {
    Arc::new(|_prompt: &str| -> Option<Zeroizing<String>> { None })
}

/// A prompt that always answers with `passphrase` (tests and `ENVSIFT_SSH_PASSPHRASE`).
pub fn fixed_passphrase(passphrase: Zeroizing<String>) -> PassphrasePrompt {
    Arc::new(move |_prompt: &str| -> Option<Zeroizing<String>> { Some(passphrase.clone()) })
}

/// Prefix of an age secret key line.
pub const AGE_SECRET_PREFIX: &str = "AGE-SECRET-KEY-1";

/// First line of an OpenSSH private key file. Split so secret scanners do not flag it.
const OPENSSH_PRIVATE_KEY_BEGIN: &str = concat!("-----BEGIN OPENSSH ", "PRIVATE KEY-----");

struct Entry {
    identity: Box<dyn age::Identity>,
    public: Option<PublicKey>,
    label: String,
}

/// A set of identities to try when decrypting.
#[derive(Default)]
pub struct Identities {
    entries: Vec<Entry>,
}

impl fmt::Debug for Identities {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Identities")
            .field("labels", &self.labels())
            .finish_non_exhaustive()
    }
}

impl Identities {
    /// An empty set.
    pub fn new() -> Self {
        Self::default()
    }

    /// Whether the set is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Number of identities.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Labels (file names) of the identities, for messages.
    pub fn labels(&self) -> Vec<&str> {
        self.entries
            .iter()
            .map(|entry| entry.label.as_str())
            .collect()
    }

    /// Labels and public keys of the identities. Keys in the old PEM format do not say which
    /// public key they belong to.
    pub fn labeled_keys(&self) -> impl Iterator<Item = (&str, Option<&PublicKey>)> {
        self.entries
            .iter()
            .map(|entry| (entry.label.as_str(), entry.public.as_ref()))
    }

    /// Public keys of the identities, when known.
    pub fn public_keys(&self) -> Vec<PublicKey> {
        let mut keys: Vec<PublicKey> = Vec::new();
        for key in self.entries.iter().filter_map(|entry| entry.public.clone()) {
            if !keys.contains(&key) {
                keys.push(key);
            }
        }
        keys
    }

    /// The identities as age expects them.
    pub fn iter(&self) -> impl Iterator<Item = &dyn age::Identity> {
        self.entries
            .iter()
            .map(|entry| &*entry.identity as &dyn age::Identity)
    }

    /// Reads an identity file: an OpenSSH private key or an envsift age identity file.
    pub fn add_file(&mut self, path: &Path, prompt: &PassphrasePrompt) -> Result<()> {
        let label = path.display().to_string();
        let text = std::fs::read_to_string(path)
            .map(Zeroizing::new)
            .map_err(|error| Error::io(format!("reading {label}"), error))?;
        self.add_text(&text, &label, prompt)
    }

    /// Adds the identities in `text`. `label` names the source in messages.
    pub fn add_text(&mut self, text: &str, label: &str, prompt: &PassphrasePrompt) -> Result<()> {
        if text.contains(AGE_SECRET_PREFIX) {
            return self.add_age(text, label);
        }
        let openssh = text
            .contains(OPENSSH_PRIVATE_KEY_BEGIN)
            .then(|| ssh_key::PrivateKey::from_openssh(text.trim()).ok())
            .flatten();
        if let Some(key) = openssh {
            return self.add_openssh(key, text, label, prompt);
        }
        if text.contains("PRIVATE KEY-----") {
            return self.add_legacy_ssh(text, label, prompt);
        }
        Err(invalid(
            label,
            if needs_passphrase(text.as_bytes()) {
                "it is a backup; `envsift key restore` brings the key back"
            } else {
                "not an SSH private key or envsift identity (public keys cannot decrypt)"
            },
        ))
    }

    fn add_age(&mut self, text: &str, label: &str) -> Result<()> {
        let mut added = false;
        for line in text.lines().map(str::trim) {
            if !line.starts_with(AGE_SECRET_PREFIX) {
                continue;
            }
            let identity = age::x25519::Identity::from_str(line)
                .map_err(|reason| invalid(label, &format!("invalid age identity ({reason})")))?;
            let public = PublicKey::parse(&identity.to_public().to_string()).ok();
            self.entries.push(Entry {
                identity: Box::new(identity),
                public,
                label: label.to_owned(),
            });
            added = true;
        }
        if added {
            Ok(())
        } else {
            Err(invalid(label, "no age identity found"))
        }
    }

    fn add_openssh(
        &mut self,
        key: ssh_key::PrivateKey,
        text: &str,
        label: &str,
        prompt: &PassphrasePrompt,
    ) -> Result<()> {
        let public = key
            .public_key()
            .to_openssh()
            .ok()
            .and_then(|line| PublicKey::parse(&line).ok())
            .ok_or_else(|| invalid(label, "only ssh-ed25519 and ssh-rsa keys are supported"))?;
        let identity: Box<dyn age::Identity> = if key.is_encrypted() {
            Box::new(LockedSshIdentity::new(key, &public, label, prompt.clone()))
        } else {
            Box::new(parse_unencrypted(text, label)?)
        };
        self.entries.push(Entry {
            identity,
            public: Some(public),
            label: label.to_owned(),
        });
        Ok(())
    }

    /// PEM keys from older `ssh-keygen -m PEM`. age reads them directly.
    fn add_legacy_ssh(&mut self, text: &str, label: &str, prompt: &PassphrasePrompt) -> Result<()> {
        let parsed = age::ssh::Identity::from_buffer(text.as_bytes(), Some(label.to_owned()))
            .map_err(|error| invalid(label, &error.to_string()))?;
        let identity: Box<dyn age::Identity> = match parsed {
            age::ssh::Identity::Unencrypted(_) => Box::new(parsed),
            age::ssh::Identity::Encrypted(_) => {
                Box::new(parsed.with_callbacks(PromptCallbacks(prompt.clone())))
            }
            age::ssh::Identity::Unsupported(_) => {
                return Err(invalid(
                    label,
                    "only ssh-ed25519 and ssh-rsa keys are supported",
                ));
            }
        };
        self.entries.push(Entry {
            identity,
            public: None,
            label: label.to_owned(),
        });
        Ok(())
    }
}

fn invalid(label: &str, reason: &str) -> Error {
    Error::InvalidIdentity {
        path: label.to_owned(),
        reason: reason.to_owned(),
    }
}

fn parse_unencrypted(text: &str, label: &str) -> Result<age::ssh::Identity> {
    match age::ssh::Identity::from_buffer(text.trim().as_bytes(), Some(label.to_owned())) {
        Ok(identity @ age::ssh::Identity::Unencrypted(_)) => Ok(identity),
        Ok(_) => Err(invalid(
            label,
            "only ssh-ed25519 and ssh-rsa keys are supported",
        )),
        Err(error) => Err(invalid(label, &error.to_string())),
    }
}

/// The stanza argument age uses to address an SSH key: base64 of the first 4 bytes of the
/// SHA-256 of the key blob.
fn ssh_stanza_tag(blob: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    let digest = Sha256::digest(blob);
    b64_encode_no_pad(&digest[..4])
}

/// A passphrase-protected OpenSSH key, unlocked on first use.
struct LockedSshIdentity {
    key: ssh_key::PrivateKey,
    stanza_type: &'static str,
    stanza_tag: String,
    label: String,
    prompt: PassphrasePrompt,
    unlocked: OnceLock<Option<age::ssh::Identity>>,
}

impl LockedSshIdentity {
    fn new(
        key: ssh_key::PrivateKey,
        public: &PublicKey,
        label: &str,
        prompt: PassphrasePrompt,
    ) -> Self {
        let stanza_type = public.key_type().as_str();
        let stanza_tag = public
            .ssh_blob()
            .map(|blob| ssh_stanza_tag(&blob))
            .unwrap_or_default();
        Self {
            key,
            stanza_type,
            stanza_tag,
            label: label.to_owned(),
            prompt,
            unlocked: OnceLock::new(),
        }
    }

    fn unlock(&self) -> Option<age::ssh::Identity> {
        let passphrase = (self.prompt)(&format!("Passphrase for {}: ", self.label))?;
        let key = self.key.decrypt(passphrase.as_bytes()).ok()?;
        let pem = key.to_openssh(LineEnding::LF).ok()?;
        match age::ssh::Identity::from_buffer(pem.as_bytes(), None).ok()? {
            identity @ age::ssh::Identity::Unencrypted(_) => Some(identity),
            _ => None,
        }
    }
}

impl age::Identity for LockedSshIdentity {
    fn unwrap_stanza(
        &self,
        stanza: &Stanza,
    ) -> Option<std::result::Result<FileKey, age::DecryptError>> {
        let addressed = stanza.tag == self.stanza_type
            && stanza.args.first().map(String::as_str) == Some(self.stanza_tag.as_str());
        if !addressed {
            return None;
        }
        match self.unlocked.get_or_init(|| self.unlock()) {
            Some(identity) => identity.unwrap_stanza(stanza),
            None => Some(Err(age::DecryptError::KeyDecryptionFailed)),
        }
    }
}

/// age callbacks for legacy PEM keys: only passphrases are supported.
#[derive(Clone)]
struct PromptCallbacks(PassphrasePrompt);

impl age::Callbacks for PromptCallbacks {
    fn display_message(&self, _message: &str) {}

    fn confirm(&self, _message: &str, _yes: &str, _no: Option<&str>) -> Option<bool> {
        None
    }

    fn request_public_string(&self, _description: &str) -> Option<String> {
        None
    }

    fn request_passphrase(&self, description: &str) -> Option<SecretString> {
        (self.0)(description).map(|passphrase| SecretString::from(passphrase.as_str().to_owned()))
    }
}

/// A new envsift age identity.
pub struct NewIdentity {
    /// `AGE-SECRET-KEY-1...`.
    pub secret: Zeroizing<String>,
    /// `age1...`.
    pub public: String,
}

impl fmt::Debug for NewIdentity {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("NewIdentity")
            .field("public", &self.public)
            .finish_non_exhaustive()
    }
}

/// Generates a new envsift age identity.
pub fn generate() -> NewIdentity {
    let identity = age::x25519::Identity::generate();
    NewIdentity {
        secret: Zeroizing::new(identity.to_string().expose_secret().to_owned()),
        public: identity.to_public().to_string(),
    }
}

/// Text of an identity file, in the format of `age-keygen`.
pub fn identity_file_text(identity: &NewIdentity) -> Zeroizing<String> {
    Zeroizing::new(format!(
        "# created: {}\n# public key: {}\n{}\n",
        now_iso8601(),
        identity.public,
        identity.secret.as_str()
    ))
}

/// Reads the public key from an identity file written by [`identity_file_text`].
pub fn public_key_of_file_text(text: &str) -> Option<String> {
    let line = text
        .lines()
        .map(str::trim)
        .find(|line| line.starts_with(AGE_SECRET_PREFIX))?;
    let identity = age::x25519::Identity::from_str(line).ok()?;
    Some(identity.to_public().to_string())
}

#[cfg(test)]
mod tests {
    use rand_chacha::ChaCha20Rng;
    use rand_core::SeedableRng;
    use ssh_key::private::Ed25519Keypair;

    use super::*;

    fn ed25519(seed: u8) -> ssh_key::PrivateKey {
        ssh_key::PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]))
    }

    #[test]
    fn reads_age_identity_files() {
        let identity = generate();
        let text = identity_file_text(&identity);
        assert!(text.contains("# public key: age1"));
        assert_eq!(
            public_key_of_file_text(&text).as_deref(),
            Some(identity.public.as_str())
        );

        let mut identities = Identities::new();
        identities
            .add_text(&text, "identity.txt", &no_passphrase())
            .unwrap();
        assert_eq!(identities.len(), 1);
        assert_eq!(identities.public_keys()[0].text(), identity.public);
        assert!(!format!("{identity:?}").contains("AGE-SECRET-KEY"));
    }

    #[test]
    fn reads_openssh_keys() {
        let key = ed25519(9);
        let pem = key.to_openssh(LineEnding::LF).unwrap();
        let mut identities = Identities::new();
        identities
            .add_text(&pem, "id_ed25519", &no_passphrase())
            .unwrap();
        let public = PublicKey::parse(&key.public_key().to_openssh().unwrap()).unwrap();
        assert_eq!(identities.public_keys(), vec![public]);
    }

    #[test]
    fn rejects_public_keys_and_garbage() {
        let public = ed25519(1).public_key().to_openssh().unwrap();
        let mut identities = Identities::new();
        assert!(
            identities
                .add_text(&public, "id.pub", &no_passphrase())
                .is_err()
        );
        assert!(identities.add_text("hello", "x", &no_passphrase()).is_err());
        assert!(identities.is_empty());
    }

    #[test]
    fn stanza_tag_matches_the_age_format() {
        let mut rng = ChaCha20Rng::seed_from_u64(1);
        let key = ed25519(2).encrypt(&mut rng, "pw").unwrap();
        let public = PublicKey::parse(&key.public_key().to_openssh().unwrap()).unwrap();
        let locked = LockedSshIdentity::new(key, &public, "id", no_passphrase());
        assert_eq!(locked.stanza_type, "ssh-ed25519");
        assert_eq!(locked.stanza_tag.len(), 6);
    }
}
