//! `.envsift/keys.lock`: the pinned public keys of every member.
//!
//! envsift only encrypts to pinned keys. A key that changes on GitHub is not used until someone
//! re-pins it with `envsift team add`, and `envsift team status` warns about the difference.

use std::fmt::Write as _;

use serde::Deserialize;

use super::config::toml_string;
use crate::error::{Error, Result};
use crate::keys::{KeyType, PublicKey};

/// File name inside `.envsift`.
pub const FILE: &str = "keys.lock";

/// Format version written to the file.
pub const VERSION: u32 = 1;

/// One pinned key.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct PinnedKey {
    /// Member name.
    pub member: String,
    /// Key type.
    #[serde(rename = "type")]
    pub key_type: KeyType,
    /// `SHA256:...` fingerprint.
    pub fingerprint: String,
    /// The public key (`ssh-ed25519 AAAA...` or `age1...`).
    pub key: String,
    /// Where the key came from: `github`, `gist`, `age` or `local`.
    pub source: String,
    /// When the key was pinned (ISO 8601).
    pub added_at: String,
}

impl PinnedKey {
    /// The parsed public key.
    pub fn public_key(&self) -> Result<PublicKey> {
        PublicKey::parse(&self.key).map_err(|problem| Error::InvalidTeamFile {
            file: FILE.to_owned(),
            reason: format!("key of {}: {problem}", self.member),
        })
    }
}

/// The parsed file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct KeysLock {
    keys: Vec<PinnedKey>,
}

#[derive(Deserialize)]
struct RawLock {
    #[serde(default)]
    version: Option<u32>,
    #[serde(default, rename = "key")]
    keys: Vec<PinnedKey>,
}

impl KeysLock {
    /// Parses `keys.lock` and checks that every fingerprint matches its key.
    pub fn parse(text: &str, file: &str) -> Result<Self> {
        let invalid = |reason: String| Error::InvalidTeamFile {
            file: file.to_owned(),
            reason,
        };
        let raw: RawLock = toml::from_str(text).map_err(|error| invalid(error.to_string()))?;
        if let Some(version) = raw.version.filter(|version| *version != VERSION) {
            return Err(invalid(format!("unsupported version {version}")));
        }
        for pinned in &raw.keys {
            let key = pinned.public_key()?;
            if key.fingerprint() != pinned.fingerprint || key.key_type() != pinned.key_type {
                return Err(invalid(format!(
                    "the fingerprint of a key of {} does not match the key",
                    pinned.member
                )));
            }
        }
        Ok(Self { keys: raw.keys })
    }

    /// The file text.
    pub fn render(&self) -> String {
        let mut text = String::from(
            "# Pinned public keys of team members. envsift only encrypts to these keys.\n\
             # `envsift team status` warns when a member's keys on GitHub changed.\n",
        );
        let _ = writeln!(text, "version = {VERSION}");
        for pinned in &self.keys {
            text.push_str("\n[[key]]\n");
            for (name, value) in [
                ("member", pinned.member.as_str()),
                ("type", pinned.key_type.as_str()),
                ("fingerprint", pinned.fingerprint.as_str()),
                ("key", pinned.key.as_str()),
                ("source", pinned.source.as_str()),
                ("added_at", pinned.added_at.as_str()),
            ] {
                let _ = writeln!(text, "{name} = {}", toml_string(value));
            }
        }
        text
    }

    /// Every pinned key.
    pub fn keys(&self) -> &[PinnedKey] {
        &self.keys
    }

    /// Keys pinned for `member`.
    pub fn keys_of(&self, member: &str) -> Vec<&PinnedKey> {
        self.keys
            .iter()
            .filter(|key| key.member == member)
            .collect()
    }

    /// Public keys pinned for `member`.
    pub fn recipients_of(&self, member: &str) -> Result<Vec<PublicKey>> {
        self.keys_of(member)
            .into_iter()
            .map(PinnedKey::public_key)
            .collect()
    }

    /// Replaces the keys of `member`. Keys that were already pinned keep their `added_at`.
    pub fn pin(&mut self, member: &str, keys: &[(PublicKey, String)], added_at: &str) {
        let previous: Vec<PinnedKey> = self
            .keys
            .iter()
            .filter(|key| key.member == member)
            .cloned()
            .collect();
        self.remove_member(member);
        for (key, source) in keys {
            let added = previous
                .iter()
                .find(|old| old.fingerprint == key.fingerprint())
                .map_or(added_at, |old| old.added_at.as_str());
            self.keys.push(PinnedKey {
                member: member.to_owned(),
                key_type: key.key_type(),
                fingerprint: key.fingerprint().to_owned(),
                key: key.text().to_owned(),
                source: source.clone(),
                added_at: added.to_owned(),
            });
        }
        self.keys
            .sort_by(|a, b| a.member.cmp(&b.member).then(a.added_at.cmp(&b.added_at)));
    }

    /// Removes every key of `member`.
    pub fn remove_member(&mut self, member: &str) {
        self.keys.retain(|key| key.member != member);
    }
}

#[cfg(test)]
mod tests {
    use ssh_key::private::Ed25519Keypair;

    use super::*;

    fn key(seed: u8) -> PublicKey {
        let private = ssh_key::PrivateKey::from(Ed25519Keypair::from_seed(&[seed; 32]));
        PublicKey::parse(&private.public_key().to_openssh().unwrap()).unwrap()
    }

    #[test]
    fn pins_and_round_trips() {
        let mut lock = KeysLock::default();
        lock.pin("bob", &[(key(2), "github".into())], "2026-01-02T00:00:00Z");
        lock.pin(
            "alice",
            &[(key(1), "github".into())],
            "2026-01-01T00:00:00Z",
        );
        let text = lock.render();
        let parsed = KeysLock::parse(&text, FILE).unwrap();
        assert_eq!(parsed, lock);
        assert_eq!(parsed.keys()[0].member, "alice");
        assert_eq!(parsed.recipients_of("bob").unwrap(), vec![key(2)]);
    }

    #[test]
    fn repinning_keeps_the_original_date_of_unchanged_keys() {
        let mut lock = KeysLock::default();
        lock.pin(
            "alice",
            &[(key(1), "github".into())],
            "2026-01-01T00:00:00Z",
        );
        let keys = [(key(1), "github".into()), (key(3), "github".into())];
        lock.pin("alice", &keys, "2026-06-01T00:00:00Z");
        let dates: Vec<&str> = lock
            .keys_of("alice")
            .iter()
            .map(|key| key.added_at.as_str())
            .collect();
        assert_eq!(dates, ["2026-01-01T00:00:00Z", "2026-06-01T00:00:00Z"]);
    }

    #[test]
    fn detects_edited_fingerprints() {
        let mut lock = KeysLock::default();
        lock.pin(
            "alice",
            &[(key(1), "github".into())],
            "2026-01-01T00:00:00Z",
        );
        let real = key(1).fingerprint().to_owned();
        let edited = lock.render().replace(&real, key(2).fingerprint());
        assert!(KeysLock::parse(&edited, FILE).is_err());
        let swapped = lock.render().replace(key(1).text(), key(2).text());
        assert!(KeysLock::parse(&swapped, FILE).is_err());
    }

    #[test]
    fn removes_members() {
        let mut lock = KeysLock::default();
        lock.pin(
            "alice",
            &[(key(1), "github".into())],
            "2026-01-01T00:00:00Z",
        );
        lock.remove_member("alice");
        assert_eq!(lock.keys(), &[] as &[PinnedKey]);
        assert!(KeysLock::parse("version = 3", FILE).is_err());
    }
}
