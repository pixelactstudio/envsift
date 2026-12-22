//! Secrets a person told `envsift exposed` to leave out. A secret is named by an id made from its
//! value with a salt of this machine, so the list does not say what the values are.

use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

use envsift_core::fingerprint::{Fingerprinter, SALT_LEN};
use envsift_core::time::{iso_from_unix, now_unix};
use uuid::Uuid;

use super::exposed::ScanOptions;
use crate::error::CliError;
use crate::share::files::write_private;

/// The list, in the config folder.
pub const FILE: &str = "ignored-secrets";

const HEADER: &str = "# Secrets that `envsift exposed` leaves out. Delete a line to see one \
                      again.\n# Keep this file to yourself: the salt below makes the ids.\n";

/// Characters of an id. An id hides a secret, so two secrets must practically never share one.
const ID_LEN: usize = 12;

/// The id of `value`, the same from run to run on this machine.
pub fn id(ids: &Fingerprinter, value: &str) -> String {
    let mut id = ids.fingerprint(value);
    id.truncate(ID_LEN);
    id
}

/// The list and the salt its ids are made with.
#[derive(Debug)]
pub struct IgnoreList {
    path: PathBuf,
    text: String,
    ids: Fingerprinter,
}

impl IgnoreList {
    /// The list in the folder `config`; `None` when nothing was saved there yet.
    pub fn read(config: &Path) -> Option<Self> {
        let path = config.join(FILE);
        let text = fs::read_to_string(&path).ok()?;
        let salt = text
            .lines()
            .find_map(|line| salt_of(line.strip_prefix("salt ")?))?;
        let ids = Fingerprinter::with_salt(&salt);
        Some(Self { path, text, ids })
    }

    /// The list in the folder `config`, started when there is none yet.
    pub fn open(config: &Path) -> Result<Self, CliError> {
        if let Some(list) = Self::read(config) {
            return Ok(list);
        }
        let path = config.join(FILE);
        let (first, second) = (Uuid::new_v4(), Uuid::new_v4());
        let text = format!("{HEADER}salt {}{}\n", first.simple(), second.simple());
        write_private(&path, text.as_bytes())?;
        let ids = Fingerprinter::with_salt(&join(first, second));
        Ok(Self { path, text, ids })
    }

    /// Gives the secrets of a search their ids, and leaves out those on the list.
    pub fn apply(&self, options: &mut ScanOptions) {
        options.ids = Some(self.ids.clone());
        options.ignored = self.ignored();
    }

    /// The ids on the list, each with the day it was put there.
    fn ignored(&self) -> HashMap<String, Option<String>> {
        let lines = self.text.lines().filter(|line| !line.starts_with('#'));
        let entries = lines.filter_map(|line| {
            let mut fields = line.split('\t');
            let id = fields.next()?.trim();
            // The label is for the person who reads the file.
            fields.next()?;
            let day = fields.next().map(|day| day.trim().to_owned());
            Some((id.to_owned(), day))
        });
        entries.collect()
    }

    /// Adds secrets by id, with the label that says which each is and the day.
    pub fn add<'a>(
        &mut self,
        secrets: impl IntoIterator<Item = (&'a str, &'a str)>,
    ) -> Result<(), CliError> {
        let now = iso_from_unix(now_unix());
        let today = now.get(..10).unwrap_or_default();
        for (id, label) in secrets {
            if !self.text.ends_with('\n') {
                self.text.push('\n');
            }
            self.text.push_str(id);
            self.text.push('\t');
            self.text.push_str(&label.replace(['\t', '\r', '\n'], " "));
            self.text.push('\t');
            self.text.push_str(today);
            self.text.push('\n');
        }
        write_private(&self.path, self.text.as_bytes())
    }
}

/// The salt as the file holds it: 64 hex characters.
fn salt_of(hex: &str) -> Option<[u8; SALT_LEN]> {
    let hex = hex.trim();
    let first = Uuid::try_parse(hex.get(..32)?).ok()?;
    let second = Uuid::try_parse(hex.get(32..)?).ok()?;
    Some(join(first, second))
}

fn join(first: Uuid, second: Uuid) -> [u8; SALT_LEN] {
    let mut salt = [0; SALT_LEN];
    salt[..16].copy_from_slice(first.as_bytes());
    salt[16..].copy_from_slice(second.as_bytes());
    salt
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keeps_the_salt_and_the_ids() {
        let dir = tempfile::tempdir().unwrap();
        assert!(IgnoreList::read(dir.path()).is_none());
        let mut list = IgnoreList::open(dir.path()).unwrap();
        let first = id(&list.ids, "a value");
        assert_eq!(first.len(), ID_LEN);
        list.add([(first.as_str(), "a\tlabel")]).unwrap();
        let again = IgnoreList::open(dir.path()).unwrap();
        assert_eq!(id(&again.ids, "a value"), first);
        let ignored = again.ignored();
        let day = ignored.get(&first).unwrap().as_deref().unwrap();
        assert_eq!((ignored.len(), day.len()), (1, 10));
        let text = fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert!(!text.contains("a value"), "{text}");
    }
}
