//! `.envsift/<environment>.env`: header lines, wrapped data keys and encrypted values.
//!
//! ```text
//! # envsift:v1 env=development
//! # envsift:key alice <base64url(age file with the data key)>
//! # envsift:key bob <...>
//! API_KEY=enc:v1:<base64url(nonce || ciphertext)>
//! ```

use std::collections::BTreeMap;
use std::fmt::Write as _;

use zeroize::Zeroizing;

use super::config::is_valid_member_name;
use super::datakey::{DataKey, VALUE_PREFIX};
use crate::error::{Error, Result};
use crate::identity::Identities;
use crate::keys::PublicKey;

/// Whether an env file can have a variable with this name (dotenv allows `-` and `.`).
fn is_valid_name(name: &str) -> bool {
    let is_valid = |c: char| c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.');
    !name.is_empty() && name.chars().all(is_valid)
}

/// Start of the first line.
pub const HEADER_PREFIX: &str = "# envsift:v1 env=";
/// Start of a wrapped key line.
pub const KEY_LINE_PREFIX: &str = "# envsift:key ";

/// A member who can read an environment, with the keys to wrap its data key for.
pub type Reader = (String, Vec<PublicKey>);

/// One environment file.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EnvFile {
    /// Environment name.
    pub env: String,
    /// Wrapped data key per member.
    pub wrapped: BTreeMap<String, String>,
    /// Encrypted values (`enc:v1:...`) in file order.
    pub values: Vec<(String, String)>,
}

impl EnvFile {
    /// An empty file for `env`.
    pub fn new(env: &str) -> Self {
        Self {
            env: env.to_owned(),
            ..Self::default()
        }
    }

    /// Parses the file of `env`. `file` names it in errors.
    pub fn parse(text: &str, env: &str, file: &str) -> Result<Self> {
        let invalid = |line: usize, reason: &str| Error::InvalidTeamFile {
            file: file.to_owned(),
            reason: format!("line {}: {reason}", line + 1),
        };
        let mut parsed = Self::new(env);
        let mut saw_header = false;
        for (number, raw) in text.lines().enumerate() {
            let line = raw.trim();
            if line.is_empty() {
                continue;
            }
            if let Some(name) = line.strip_prefix(HEADER_PREFIX) {
                if name.trim() != env {
                    return Err(invalid(number, "this file belongs to another environment"));
                }
                saw_header = true;
            } else if let Some(rest) = line.strip_prefix(KEY_LINE_PREFIX) {
                let (member, wrapped) = rest
                    .trim()
                    .split_once(' ')
                    .ok_or_else(|| invalid(number, "expected `# envsift:key <member> <key>`"))?;
                if !is_valid_member_name(member) {
                    return Err(invalid(number, "invalid member name"));
                }
                parsed
                    .wrapped
                    .insert(member.to_owned(), wrapped.trim().to_owned());
            } else if !line.starts_with('#') {
                let (name, value) = line
                    .split_once('=')
                    .ok_or_else(|| invalid(number, "expected NAME=enc:v1:..."))?;
                let name = name.trim();
                let value = value.trim();
                if !is_valid_name(name) || !value.starts_with(VALUE_PREFIX) {
                    return Err(invalid(number, "expected NAME=enc:v1:..."));
                }
                parsed.set_encrypted(name, value.to_owned());
            }
        }
        if !saw_header {
            return Err(invalid(0, "missing `# envsift:v1 env=<name>` header"));
        }
        Ok(parsed)
    }

    /// The file text.
    pub fn render(&self) -> String {
        let mut text = format!("{HEADER_PREFIX}{}\n", self.env);
        for (member, wrapped) in &self.wrapped {
            let _ = writeln!(text, "{KEY_LINE_PREFIX}{member} {wrapped}");
        }
        text.push_str(
            "# Encrypted by envsift. Change values with `envsift team set`, `unset` or `edit`.\n",
        );
        for (name, value) in &self.values {
            let _ = writeln!(text, "{name}={value}");
        }
        text
    }

    /// Variable names in file order.
    pub fn names(&self) -> Vec<&str> {
        self.values.iter().map(|(name, _)| name.as_str()).collect()
    }

    /// Sets or replaces an encrypted value.
    pub fn set_encrypted(&mut self, name: &str, encrypted: String) {
        if let Some(slot) = self
            .values
            .iter_mut()
            .find(|(existing, _)| existing == name)
        {
            slot.1 = encrypted;
        } else {
            self.values.push((name.to_owned(), encrypted));
        }
    }

    /// Removes a value. Returns whether it existed.
    pub fn remove(&mut self, name: &str) -> bool {
        let before = self.values.len();
        self.values.retain(|(existing, _)| existing != name);
        self.values.len() != before
    }

    /// Unwraps the data key with the first wrapped copy `identities` can open.
    pub fn unlock(&self, identities: &Identities) -> Result<DataKey> {
        let mut last_error = None;
        for wrapped in self.wrapped.values() {
            match DataKey::unwrap(wrapped, identities) {
                Ok(key) => return Ok(key),
                Err(Error::NoMatchingKey) => {}
                Err(error) => last_error = Some(error),
            }
        }
        Err(last_error.unwrap_or_else(|| {
            Error::Team(format!(
                "none of your keys can open `{}`. Ask a member to run `envsift team add <you> \
                 --env {}`",
                self.env, self.env
            ))
        }))
    }

    /// Encrypts and stores one value.
    pub fn set_value(&mut self, key: &DataKey, name: &str, value: &str) -> Result<()> {
        let encrypted = key.encrypt_value(&self.env, name, value)?;
        self.set_encrypted(name, encrypted);
        Ok(())
    }

    /// Decrypts every value, in file order.
    pub fn decrypt_all(&self, key: &DataKey) -> Result<Vec<(String, Zeroizing<String>)>> {
        self.values
            .iter()
            .map(|(name, encrypted)| {
                key.decrypt_value(&self.env, name, encrypted)
                    .map(|value| (name.clone(), value))
            })
            .collect()
    }

    /// Wraps `key` for one member.
    pub fn wrap_for(
        &mut self,
        member: &str,
        key: &DataKey,
        recipients: &[PublicKey],
    ) -> Result<()> {
        if recipients.is_empty() {
            return Err(Error::Team(format!("{member} has no pinned keys")));
        }
        self.wrapped
            .insert(member.to_owned(), key.wrap(recipients)?);
        Ok(())
    }

    /// A complete file: every value encrypted with `key`, the key wrapped for every reader.
    pub fn seal(
        env: &str,
        values: &[(String, Zeroizing<String>)],
        key: &DataKey,
        readers: &[Reader],
    ) -> Result<Self> {
        let mut file = Self::new(env);
        for (name, value) in values {
            file.set_value(key, name, value)?;
        }
        for (member, recipients) in readers {
            file.wrap_for(member, key, recipients)?;
        }
        Ok(file)
    }
}

/// Rotates the data key: decrypts with `old`, re-encrypts everything with a new key and wraps
/// it only for `readers`. Anyone left out can no longer open the file, even with an old copy
/// of the previous key, because every value gets a new ciphertext.
pub fn rekey(file: &EnvFile, old: &DataKey, readers: &[Reader]) -> Result<(EnvFile, DataKey)> {
    let values = file.decrypt_all(old)?;
    let key = DataKey::generate();
    let sealed = EnvFile::seal(&file.env, &values, &key, readers)?;
    Ok((sealed, key))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::identity::{self, NewIdentity, no_passphrase};

    fn person() -> (NewIdentity, Identities, PublicKey) {
        let identity = identity::generate();
        let mut identities = Identities::new();
        let text = identity::identity_file_text(&identity);
        identities.add_text(&text, "id", &no_passphrase()).unwrap();
        let public = PublicKey::parse(&identity.public).unwrap();
        (identity, identities, public)
    }

    fn values(items: &[(&str, &str)]) -> Vec<(String, Zeroizing<String>)> {
        items
            .iter()
            .map(|(name, value)| ((*name).to_owned(), Zeroizing::new((*value).to_owned())))
            .collect()
    }

    #[test]
    fn seals_parses_and_opens() {
        let (_alice, alice_ids, alice_key) = person();
        let key = DataKey::generate();
        let readers = vec![("alice".to_owned(), vec![alice_key])];
        let input = values(&[
            ("API_KEY", "plaintext-marker-4f1c9e"),
            ("DATABASE_URL", "postgres://x"),
        ]);
        let file = EnvFile::seal("development", &input, &key, &readers).unwrap();
        let text = file.render();
        assert!(text.starts_with("# envsift:v1 env=development\n# envsift:key alice "));
        assert!(!text.contains("plaintext-marker-4f1c9e"));

        let parsed = EnvFile::parse(&text, "development", "development.env").unwrap();
        assert_eq!(parsed, file);
        let unlocked = parsed.unlock(&alice_ids).unwrap();
        assert_eq!(parsed.decrypt_all(&unlocked).unwrap(), input);
    }

    #[test]
    fn rejects_files_of_other_environments_and_bad_lines() {
        let file = EnvFile::new("production");
        let text = file.render();
        assert!(EnvFile::parse(&text, "development", "x").is_err());
        assert!(EnvFile::parse("A=enc:v1:x", "development", "x").is_err());
        let header = "# envsift:v1 env=development\n";
        assert!(EnvFile::parse(&format!("{header}A=plain"), "development", "x").is_err());
        assert!(EnvFile::parse(&format!("{header}# envsift:key a"), "development", "x").is_err());
        assert!(EnvFile::parse(header, "development", "x").is_ok());
    }

    #[test]
    fn moved_values_fail_to_decrypt() {
        let (_alice, alice_ids, alice_key) = person();
        let key = DataKey::generate();
        let readers = vec![("alice".to_owned(), vec![alice_key])];
        let input = values(&[("A", "value-a"), ("B", "value-b")]);
        let file = EnvFile::seal("development", &input, &key, &readers).unwrap();
        let swapped = file
            .render()
            .replace("A=enc", "TMP=enc")
            .replace("B=enc", "A=enc")
            .replace("TMP=enc", "B=enc");
        let parsed = EnvFile::parse(&swapped, "development", "x").unwrap();
        let key = parsed.unlock(&alice_ids).unwrap();
        assert!(parsed.decrypt_all(&key).is_err());
    }

    #[test]
    fn rekey_locks_out_removed_members() {
        let (_alice, alice_ids, alice_key) = person();
        let (_bob, bob_ids, bob_key) = person();
        let old_key = DataKey::generate();
        let both = vec![
            ("alice".to_owned(), vec![alice_key.clone()]),
            ("bob".to_owned(), vec![bob_key]),
        ];
        let input = values(&[("SECRET", "s3")]);
        let file = EnvFile::seal("production", &input, &old_key, &both).unwrap();
        assert!(file.unlock(&bob_ids).is_ok());

        let only_alice = vec![("alice".to_owned(), vec![alice_key])];
        let (rotated, new_key) = rekey(&file, &old_key, &only_alice).unwrap();
        assert_ne!(new_key, old_key);
        assert!(!rotated.wrapped.contains_key("bob"));
        assert!(rotated.unlock(&bob_ids).is_err());
        // Bob's copy of the old key no longer opens the new ciphertexts.
        assert!(rotated.decrypt_all(&old_key).is_err());
        let unlocked = rotated.unlock(&alice_ids).unwrap();
        assert_eq!(rotated.decrypt_all(&unlocked).unwrap(), input);
    }

    #[test]
    fn unlock_without_access_explains_what_to_do() {
        let (_alice, _alice_ids, alice_key) = person();
        let (_bob, bob_ids, _bob_key) = person();
        let readers = vec![("alice".to_owned(), vec![alice_key])];
        let file = EnvFile::seal("staging", &[], &DataKey::generate(), &readers).unwrap();
        let error = file.unlock(&bob_ids).unwrap_err();
        assert!(error.to_string().contains("envsift team add"), "{error}");
    }

    #[test]
    fn set_and_remove() {
        let key = DataKey::generate();
        let mut file = EnvFile::new("development");
        file.set_value(&key, "A", "1").unwrap();
        file.set_value(&key, "B", "2").unwrap();
        file.set_value(&key, "A", "3").unwrap();
        assert_eq!(file.names(), ["A", "B"]);
        assert!(file.remove("A"));
        assert!(!file.remove("A"));
        assert!(file.wrap_for("x", &key, &[]).is_err());
    }

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(16))]
        #[test]
        fn envelope_round_trips(
            entries in proptest::collection::btree_map("[A-Z_][A-Z0-9_]{0,12}", any::<String>(), 0..6),
        ) {
            let (_alice, alice_ids, alice_key) = person();
            let readers = vec![("alice".to_owned(), vec![alice_key])];
            let input: Vec<(String, Zeroizing<String>)> = entries
                .into_iter()
                .map(|(name, value)| (name, Zeroizing::new(value)))
                .collect();
            let file = EnvFile::seal("development", &input, &DataKey::generate(), &readers).unwrap();
            let parsed = EnvFile::parse(&file.render(), "development", "x").unwrap();
            let key = parsed.unlock(&alice_ids).unwrap();
            prop_assert_eq!(parsed.decrypt_all(&key).unwrap(), input);
        }
    }
}
