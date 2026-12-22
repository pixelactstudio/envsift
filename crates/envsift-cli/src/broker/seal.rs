//! Sealed records in the state directory: grants, approvals and the trusted policy.
//!
//! Each file is one line with a seal (HMAC-SHA256 with a key from the state directory) and the
//! record as JSON. A record that was written or changed by hand has no valid seal and is ignored.
//! The key can be read by programs of the same user, so this stops shortcuts, not an attacker.

use std::fs;
use std::io::{self, ErrorKind, Write as _};
use std::path::Path;

use hmac::{Hmac, Mac};
use serde::Serialize;
use serde::de::DeserializeOwned;
use sha2::Sha256;
use tempfile::NamedTempFile;
use uuid::Uuid;

use super::hex;
use crate::error::CliError;
use crate::share::failed;
use crate::share::files::write_private;

/// File name of the key inside the state directory.
const KEY_FILE: &str = "seal.key";
const KEY_LEN: usize = 32;

/// Writes and reads sealed records.
#[derive(Clone)]
pub struct Seal {
    mac: Hmac<Sha256>,
}

impl Seal {
    /// Loads the key from `state`, or makes one.
    pub fn open(state: &Path) -> Result<Self, CliError> {
        let path = state.join(KEY_FILE);
        let key = match fs::read(&path) {
            Err(error) if error.kind() == ErrorKind::NotFound => create_key(state, &path),
            read => read,
        };
        let key =
            key.map_err(|error| CliError::io(format!("opening {}", path.display()), error))?;
        if key.len() != KEY_LEN {
            return Err(failed(
                "seal_key",
                format!("{} is damaged; delete it to start again", path.display()),
            ));
        }
        let mac = Hmac::<Sha256>::new_from_slice(&key)
            .map_err(|error| failed("seal_key", format!("reading the seal key: {error}")))?;
        Ok(Self { mac })
    }

    /// Writes `record` as the only content of `path`. `kind` keeps one kind of record from being
    /// used as another.
    pub fn write<T: Serialize>(&self, path: &Path, kind: &str, record: &T) -> Result<(), CliError> {
        let body = serde_json::to_string(record)?;
        let text = format!("{}\n{body}\n", self.code(kind, &body));
        write_private(path, text.as_bytes())
    }

    /// Reads a record; `None` when it is missing, damaged or not sealed by envsift.
    pub fn read<T: DeserializeOwned>(&self, path: &Path, kind: &str) -> Option<T> {
        let text = fs::read_to_string(path).ok()?;
        let (code, body) = text.split_once('\n')?;
        let body = body.trim_end_matches('\n');
        if code != self.code(kind, body) {
            return None;
        }
        serde_json::from_str(body).ok()
    }

    fn code(&self, kind: &str, body: &str) -> String {
        let mut mac = self.mac.clone();
        mac.update(kind.as_bytes());
        mac.update(&[0]);
        mac.update(body.as_bytes());
        hex(&mac.finalize().into_bytes())
    }
}

/// Makes the key, or returns the one of another process that was faster.
fn create_key(state: &Path, path: &Path) -> io::Result<Vec<u8>> {
    let mut key = Vec::with_capacity(KEY_LEN);
    key.extend_from_slice(Uuid::new_v4().as_bytes());
    key.extend_from_slice(Uuid::new_v4().as_bytes());
    fs::create_dir_all(state)?;
    // Only the owner can read temporary files, and the key appears complete or not at all.
    let mut file = NamedTempFile::new_in(state)?;
    file.write_all(&key)?;
    match file.persist_noclobber(path) {
        Ok(_) => Ok(key),
        Err(error) if error.error.kind() == ErrorKind::AlreadyExists => fs::read(path),
        Err(error) => Err(error.error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_only_what_it_sealed() {
        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("nested").join("record");
        let seal = Seal::open(state.path()).unwrap();
        seal.write(&path, "grant", &["production"]).unwrap();
        // Every envsift process uses the same key.
        let seal = Seal::open(state.path()).unwrap();
        let read = |path: &Path, kind: &str| seal.read::<Vec<String>>(path, kind);
        assert_eq!(read(&path, "grant").unwrap(), ["production"]);
        assert_eq!(read(&path, "approval"), None);
        assert_eq!(read(&state.path().join("missing"), "grant"), None);

        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.replace("production", "staging")).unwrap();
        assert_eq!(read(&path, "grant"), None);
        fs::write(&path, "[\"production\"]").unwrap();
        assert_eq!(read(&path, "grant"), None);

        // Another state directory has another key.
        let other = tempfile::tempdir().unwrap();
        fs::write(&path, text).unwrap();
        let other = Seal::open(other.path()).unwrap();
        assert_eq!(other.read::<Vec<String>>(&path, "grant"), None);
    }

    #[cfg(unix)]
    #[test]
    fn only_the_owner_can_read_the_files() {
        use std::os::unix::fs::PermissionsExt;

        let state = tempfile::tempdir().unwrap();
        let path = state.path().join("record");
        let seal = Seal::open(state.path()).unwrap();
        seal.write(&path, "grant", &1).unwrap();
        for path in [path, state.path().join(KEY_FILE)] {
            let mode = fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "{}", path.display());
        }
    }

    #[test]
    fn a_damaged_key_is_an_error() {
        let state = tempfile::tempdir().unwrap();
        fs::write(state.path().join(KEY_FILE), "short").unwrap();
        let error = Seal::open(state.path()).err().unwrap();
        assert!(error.to_string().contains("seal.key"), "{error}");
    }
}
