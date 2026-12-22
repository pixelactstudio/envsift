//! Merging decrypted values into an existing `.env` file.
//!
//! The preview uses names only: `+ NAME` (new), `~ NAME` (changed), `= NAME` (same) and, for
//! `team pull`, `- NAME` (only in the local file, kept). Changed values are replaced in place,
//! new ones are appended, and everything else in the file (comments, order) stays as it was.

use std::collections::BTreeMap;

use envsift_crypto::dotenv;
use serde::Serialize;
use zeroize::Zeroizing;

/// What a merge would change.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize)]
pub struct MergePlan {
    /// Variables that are not in the file yet.
    pub added: Vec<String>,
    /// Variables with a different value in the file.
    pub changed: Vec<String>,
    /// Variables with the same value.
    pub same: Vec<String>,
    /// Variables only in the file (kept).
    pub local_only: Vec<String>,
}

impl MergePlan {
    /// Whether the merge would write anything.
    pub fn has_changes(&self) -> bool {
        !self.added.is_empty() || !self.changed.is_empty()
    }

    /// Preview lines, one per variable.
    pub fn preview(&self, show_local_only: bool) -> Vec<String> {
        let mut lines: Vec<String> = Vec::new();
        lines.extend(self.added.iter().map(|name| format!("+ {name}")));
        lines.extend(self.changed.iter().map(|name| format!("~ {name}")));
        lines.extend(self.same.iter().map(|name| format!("= {name}")));
        if show_local_only {
            lines.extend(
                self.local_only
                    .iter()
                    .map(|name| format!("- {name} (only here, kept)")),
            );
        }
        lines
    }

    /// `2 new, 1 changed, 3 same`.
    pub fn summary(&self) -> String {
        format!(
            "{} new, {} changed, {} same",
            self.added.len(),
            self.changed.len(),
            self.same.len()
        )
    }
}

/// Compares the values in `existing` (file text) with `incoming`.
pub fn plan(existing: &str, incoming: &[(String, Zeroizing<String>)]) -> MergePlan {
    let current = dotenv::to_pairs(dotenv::parse(existing));
    let mut result = MergePlan::default();
    for (name, value) in incoming {
        match current.iter().find(|(key, _)| key == name) {
            None => result.added.push(name.clone()),
            Some((_, old)) if old.as_str() == value.as_str() => result.same.push(name.clone()),
            Some(_) => result.changed.push(name.clone()),
        }
    }
    result.local_only = current
        .iter()
        .filter(|(key, _)| !incoming.iter().any(|(name, _)| name == key))
        .map(|(key, _)| key.clone())
        .collect();
    result
}

/// The merged file text: changed values replaced in place, new values appended.
pub fn apply(existing: &str, incoming: &[(String, Zeroizing<String>)]) -> Zeroizing<String> {
    apply_with(existing, incoming, &dotenv::format_entry)
}

/// Like [`apply`], with the caller writing the `NAME=value` lines.
pub fn apply_with(
    existing: &str,
    incoming: &[(String, Zeroizing<String>)],
    format: &dyn Fn(&str, &str) -> Zeroizing<String>,
) -> Zeroizing<String> {
    let entries = dotenv::parse(existing);
    let lines: Vec<&str> = existing.split('\n').collect();
    let mut replacements: BTreeMap<usize, (usize, Zeroizing<String>)> = BTreeMap::new();
    let mut additions: Vec<Zeroizing<String>> = Vec::new();
    for (name, value) in incoming {
        match entries.iter().rev().find(|entry| entry.key == *name) {
            Some(entry) if entry.value.as_str() == value.as_str() => {}
            Some(entry) => {
                let mut line = Zeroizing::new(String::new());
                if lines[entry.first_line].trim_start().starts_with("export ") {
                    line.push_str("export ");
                }
                line.push_str(&format(name, value));
                replacements.insert(entry.first_line, (entry.last_line, line));
            }
            None => additions.push(format(name, value)),
        }
    }

    let mut merged = Zeroizing::new(String::with_capacity(existing.len() + 64));
    let mut index = 0;
    while index < lines.len() {
        if let Some((last, line)) = replacements.get(&index) {
            merged.push_str(line);
            merged.push('\n');
            index = last + 1;
            continue;
        }
        merged.push_str(lines[index]);
        if index + 1 < lines.len() {
            merged.push('\n');
        }
        index += 1;
    }
    if !additions.is_empty() {
        if !merged.is_empty() && !merged.ends_with('\n') {
            merged.push('\n');
        }
        for line in additions {
            merged.push_str(&line);
            merged.push('\n');
        }
    }
    merged
}

#[cfg(test)]
mod tests {
    use super::*;

    fn incoming(items: &[(&str, &str)]) -> Vec<(String, Zeroizing<String>)> {
        items
            .iter()
            .map(|(name, value)| ((*name).to_owned(), Zeroizing::new((*value).to_owned())))
            .collect()
    }

    #[test]
    fn plans_new_changed_and_same() {
        let existing = "A=1\nB=2\nLOCAL=x\n";
        let plan = plan(existing, &incoming(&[("A", "1"), ("B", "3"), ("C", "4")]));
        assert_eq!(plan.added, ["C"]);
        assert_eq!(plan.changed, ["B"]);
        assert_eq!(plan.same, ["A"]);
        assert_eq!(plan.local_only, ["LOCAL"]);
        assert!(plan.has_changes());
        assert_eq!(plan.summary(), "1 new, 1 changed, 1 same");
        assert_eq!(
            plan.preview(true),
            ["+ C", "~ B", "= A", "- LOCAL (only here, kept)"]
        );
    }

    #[test]
    fn applies_in_place_and_appends() {
        let existing = "# keep me\nA=1\nB=\"multi\nline\"\nC=3";
        let merged = apply(existing, &incoming(&[("B", "new"), ("D", "4"), ("A", "1")]));
        assert_eq!(merged.as_str(), "# keep me\nA=1\nB=new\nC=3\nD=4\n");
    }

    #[test]
    fn keeps_exports() {
        let merged = apply(
            "export A=1\n  export B=2\n",
            &incoming(&[("A", "x"), ("B", "y")]),
        );
        assert_eq!(merged.as_str(), "export A=x\nexport B=y\n");
    }

    #[test]
    fn applies_to_empty_files() {
        let merged = apply("", &incoming(&[("A", "has space")]));
        assert_eq!(merged.as_str(), "A='has space'\n");
        let unchanged = apply("A=1\n", &incoming(&[("A", "1")]));
        assert_eq!(unchanged.as_str(), "A=1\n");
    }
}
