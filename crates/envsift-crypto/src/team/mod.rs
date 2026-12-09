//! Team mode: values encrypted with a per-environment data key, wrapped for every member.
//!
//! Committed files:
//!
//! ```text
//! .envsift/team.toml          members and the environments they can read
//! .envsift/keys.lock          pinned public keys per member
//! .envsift/<environment>.env  header lines + KEY=enc:v1:<base64url(nonce24 || ciphertext)>
//! ```

pub mod config;
pub mod datakey;
pub mod envfile;
pub mod lock;
pub mod offboard;

use std::fs;
use std::path::{Path, PathBuf};

pub use config::{Member, TeamConfig, is_valid_env_name, is_valid_member_name};
pub use datakey::{DataKey, VALUE_PREFIX, associated_data};
pub use envfile::{EnvFile, Reader, rekey};
pub use lock::{KeysLock, PinnedKey};
pub use offboard::{NoHints, OffboardingItem, RevokeHint, RevokeHints, offboarding_list};

use crate::error::{Error, Result};

/// Directory of the team files, relative to the project root.
pub const DIR: &str = ".envsift";

/// Environment used when a command gets no `--env`.
pub const DEFAULT_ENV: &str = "development";

/// The team files of one project.
#[derive(Debug, Clone)]
pub struct Team {
    root: PathBuf,
    /// Members.
    pub config: TeamConfig,
    /// Pinned keys.
    pub lock: KeysLock,
}

impl Team {
    /// Path of `.envsift` under `root`.
    pub fn dir_of(root: &Path) -> PathBuf {
        root.join(DIR)
    }

    /// Whether `root` has a `.envsift/team.toml`.
    pub fn exists(root: &Path) -> bool {
        Self::dir_of(root).join(config::FILE).is_file()
    }

    /// A team that is not saved yet.
    pub fn new(root: &Path, config: TeamConfig, lock: KeysLock) -> Self {
        Self {
            root: root.to_path_buf(),
            config,
            lock,
        }
    }

    /// Reads `team.toml` and `keys.lock`.
    pub fn load(root: &Path) -> Result<Self> {
        if !Self::exists(root) {
            return Err(Error::Team(
                "this project has no team files; run `envsift team init` first".into(),
            ));
        }
        let dir = Self::dir_of(root);
        let config_text = read(&dir.join(config::FILE))?;
        let config = TeamConfig::parse(&config_text, &display(config::FILE))?;
        let lock_path = dir.join(lock::FILE);
        let lock = if lock_path.is_file() {
            KeysLock::parse(&read(&lock_path)?, &display(lock::FILE))?
        } else {
            KeysLock::default()
        };
        Ok(Self::new(root, config, lock))
    }

    /// Project root.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Writes `team.toml` and `keys.lock`.
    pub fn save(&self) -> Result<()> {
        let dir = Self::dir_of(&self.root);
        fs::create_dir_all(&dir).map_err(|error| Error::io(format!("creating {DIR}"), error))?;
        write(&dir.join(config::FILE), &self.config.render())?;
        write(&dir.join(lock::FILE), &self.lock.render())
    }

    /// Path of the file of `env`.
    pub fn env_path(&self, env: &str) -> PathBuf {
        Self::dir_of(&self.root).join(format!("{env}.env"))
    }

    /// Environments that have a file, sorted.
    pub fn environments(&self) -> Result<Vec<String>> {
        let dir = Self::dir_of(&self.root);
        let entries =
            fs::read_dir(&dir).map_err(|error| Error::io(format!("reading {DIR}"), error))?;
        let mut names: Vec<String> = entries
            .filter_map(std::result::Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().into_string().ok()?;
                let env = name.strip_suffix(".env")?;
                is_valid_env_name(env).then(|| env.to_owned())
            })
            .collect();
        names.sort();
        Ok(names)
    }

    /// Whether `env` has a file.
    pub fn has_env(&self, env: &str) -> bool {
        is_valid_env_name(env) && self.env_path(env).is_file()
    }

    /// Reads the file of `env`.
    pub fn read_env(&self, env: &str) -> Result<EnvFile> {
        if !is_valid_env_name(env) {
            return Err(Error::Team(format!(
                "`{env}` is not a valid environment name"
            )));
        }
        let path = self.env_path(env);
        if !path.is_file() {
            return Err(Error::Team(format!(
                "there is no `{env}` environment; known: {}",
                self.environments()?.join(", ")
            )));
        }
        EnvFile::parse(&read(&path)?, env, &display(&format!("{env}.env")))
    }

    /// Writes the file of an environment.
    pub fn write_env(&self, file: &EnvFile) -> Result<()> {
        let dir = Self::dir_of(&self.root);
        fs::create_dir_all(&dir).map_err(|error| Error::io(format!("creating {DIR}"), error))?;
        write(&self.env_path(&file.env), &file.render())
    }

    /// Members who can read `env`, with their pinned keys.
    pub fn readers(&self, env: &str) -> Result<Vec<Reader>> {
        self.config
            .readers(env)
            .into_iter()
            .map(|member| {
                let keys = self.lock.recipients_of(&member.name)?;
                if keys.is_empty() {
                    return Err(Error::Team(format!(
                        "{} has no pinned keys in {}",
                        member.name,
                        display(lock::FILE)
                    )));
                }
                Ok((member.name.clone(), keys))
            })
            .collect()
    }
}

fn display(file: &str) -> String {
    format!("{DIR}/{file}")
}

fn read(path: &Path) -> Result<String> {
    fs::read_to_string(path)
        .map_err(|error| Error::io(format!("reading {}", path.display()), error))
}

fn write(path: &Path, text: &str) -> Result<()> {
    fs::write(path, text).map_err(|error| Error::io(format!("writing {}", path.display()), error))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::{self, Identities, no_passphrase};
    use crate::keys::PublicKey;

    #[test]
    fn saves_and_loads_a_team() {
        let root = tempfile::tempdir().unwrap();
        assert!(!Team::exists(root.path()));
        assert!(Team::load(root.path()).is_err());

        let identity = identity::generate();
        let public = PublicKey::parse(&identity.public).unwrap();
        let mut config = TeamConfig::default();
        config.upsert(Member {
            name: "alice".into(),
            envs: vec![DEFAULT_ENV.into()],
            age: None,
            github: false,
        });
        let mut lock = KeysLock::default();
        lock.pin("alice", &[(public, "local".into())], "2026-01-01T00:00:00Z");
        let team = Team::new(root.path(), config, lock);
        team.save().unwrap();

        let key = DataKey::generate();
        let readers = team.readers(DEFAULT_ENV).unwrap();
        let values = vec![("A".to_owned(), zeroize::Zeroizing::new("1".to_owned()))];
        let file = EnvFile::seal(DEFAULT_ENV, &values, &key, &readers).unwrap();
        team.write_env(&file).unwrap();

        let loaded = Team::load(root.path()).unwrap();
        assert_eq!(loaded.environments().unwrap(), [DEFAULT_ENV]);
        assert!(loaded.has_env(DEFAULT_ENV));
        assert!(!loaded.has_env("../x"));
        let read = loaded.read_env(DEFAULT_ENV).unwrap();
        let mut identities = Identities::new();
        let text = identity::identity_file_text(&identity);
        identities.add_text(&text, "id", &no_passphrase()).unwrap();
        let unlocked = read.unlock(&identities).unwrap();
        assert_eq!(read.decrypt_all(&unlocked).unwrap(), values);
        assert!(loaded.read_env("production").is_err());
    }
}
