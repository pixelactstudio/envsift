//! `.guard-allow`: findings a person looked at and let through. One per line: the path, the
//! rule, a fingerprint of the value and an optional reason, separated by tabs. A changed value
//! has another fingerprint, so it is reported again.

use std::collections::HashSet;
use std::fs;
use std::path::Path;

use envsift_core::fingerprint::Fingerprinter;

use crate::error::CliError;
use crate::share::files::write_public;

/// The file, at the root of the repository. Its name must not start with `.env`, which many
/// repositories ignore.
pub const FILE: &str = ".guard-allow";

const HEADER: &str = "# Findings that `envsift guard` lets through, added with `envsift guard \
                      allow`.\n# path, rule, fingerprint and reason, separated by tabs.\n";

/// The same everywhere, so that an entry holds on every machine.
const SALT: &[u8; 32] = b"envsift guard allow file salt v1";

/// The fingerprint of one value found by one rule.
pub fn fingerprint(rule: &str, value: &str) -> String {
    Fingerprinter::with_salt(SALT).fingerprint(&format!("{rule}\0{value}"))
}

/// The allowed findings of a repository.
#[derive(Debug, Default)]
pub struct AllowList(HashSet<String>);

impl AllowList {
    /// Reads the file at the root of the repository, when there is one.
    pub fn load(root: &Path) -> Self {
        let text = fs::read_to_string(root.join(FILE)).unwrap_or_default();
        let entries = text.lines().filter(|line| !line.starts_with('#'));
        let keys = entries.filter_map(|line| {
            let mut fields = line.split('\t');
            Some(key(fields.next()?, fields.next()?, fields.next()?.trim()))
        });
        Self(keys.collect())
    }

    /// Whether this finding was let through.
    pub fn allows(&self, path: &str, rule: &str, fingerprint: &str) -> bool {
        self.0.contains(&key(path, rule, fingerprint))
    }
}

fn key(path: &str, rule: &str, fingerprint: &str) -> String {
    format!("{path}\t{rule}\t{fingerprint}")
}

/// Adds entries `(path, rule, fingerprint)` to the file, keeping what it holds.
pub fn add<'a>(
    root: &Path,
    entries: impl Iterator<Item = (&'a str, &'a str, &'a str)>,
    reason: &str,
) -> Result<(), CliError> {
    let path = root.join(FILE);
    let mut text = fs::read_to_string(&path).unwrap_or_else(|_| HEADER.to_owned());
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let reason = reason.replace(['\t', '\r', '\n'], " ");
    for (file, rule, fingerprint) in entries {
        let line = key(file, rule, fingerprint);
        if !text.lines().any(|old| old.starts_with(&line)) {
            text.push_str(&line);
            if !reason.is_empty() {
                text.push('\t');
                text.push_str(&reason);
            }
            text.push('\n');
        }
    }
    write_public(&path, text.as_bytes())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembers_one_value_of_one_file() {
        let dir = tempfile::tempdir().unwrap();
        let first = fingerprint("credential", "one value");
        let entries = [("src/a b.ts", "credential", first.as_str())];
        add(dir.path(), entries.into_iter(), "a sample\tvalue").unwrap();
        add(dir.path(), entries.into_iter(), "").unwrap();
        let text = fs::read_to_string(dir.path().join(FILE)).unwrap();
        assert_eq!(text.matches(&first).count(), 1, "{text}");
        let list = AllowList::load(dir.path());
        assert!(list.allows("src/a b.ts", "credential", &first));
        assert!(!list.allows("src/c.ts", "credential", &first));
        let other = fingerprint("credential", "another value");
        assert!(!list.allows("src/a b.ts", "credential", &other));
    }
}
