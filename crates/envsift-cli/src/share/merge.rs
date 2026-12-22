//! Merging decrypted values into an existing `.env` file.
//!
//! The preview uses names only: `+ NAME` (new), `~ NAME` (changed), `= NAME` (same) and, for
//! `team pull`, `- NAME` (only in the local file, kept). Changed values are replaced in place,
//! new ones are appended, and everything else in the file (comments, order) stays as it was, also
//! the comment behind a changed value.

use std::collections::BTreeMap;

use envsift_core::parser::{parse, raw_lines};
use envsift_core::writer::{Unwritable, format_entry};
use serde::Serialize;
use zeroize::Zeroizing;

/// Writes `NAME=value` for a name and a value.
type Formatter<'a> = &'a dyn Fn(&str, &str) -> Result<Zeroizing<String>, Unwritable>;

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
    let current = parse(existing).into_pairs();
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
pub fn apply(
    existing: &str,
    incoming: &[(String, Zeroizing<String>)],
) -> Result<Zeroizing<String>, Unwritable> {
    apply_with(existing, incoming, &format_entry)
}

/// Like [`apply`], with the caller writing the `NAME=value` lines.
pub fn apply_with(
    existing: &str,
    incoming: &[(String, Zeroizing<String>)],
    format: Formatter<'_>,
) -> Result<Zeroizing<String>, Unwritable> {
    let entries = parse(existing).entries;
    let lines = raw_lines(existing);
    let mut replacements: BTreeMap<usize, (usize, Zeroizing<String>)> = BTreeMap::new();
    let mut additions: Vec<Zeroizing<String>> = Vec::new();
    for (name, value) in incoming {
        match entries.iter().rev().find(|entry| entry.key == *name) {
            Some(entry) if entry.value.as_str() == value.as_str() => {}
            Some(entry) => {
                let mut line = Zeroizing::new(String::new());
                if lines[entry.line - 1].trim_start().starts_with("export ") {
                    line.push_str("export ");
                }
                line.push_str(&format(name, value)?);
                let comment = lines[entry.last_line - 1][entry.value_end..].trim();
                // Behind a value over several lines the comment would sit on the wrong line.
                if !comment.is_empty() && !line.contains('\n') {
                    line.push(' ');
                    line.push_str(comment);
                }
                replacements.insert(entry.line - 1, (entry.last_line, line));
            }
            None => additions.push(format(name, value)?),
        }
    }

    let newline = if existing.contains("\r\n") {
        "\r\n"
    } else {
        "\n"
    };
    let mut merged = Zeroizing::new(String::with_capacity(existing.len() + 64));
    let mut index = 0;
    while index < lines.len() {
        if let Some((next, line)) = replacements.get(&index) {
            merged.push_str(line);
            let ending = lines[next - 1].trim_start_matches(|c: char| !matches!(c, '\r' | '\n'));
            merged.push_str(if ending.is_empty() { newline } else { ending });
            index = *next;
            continue;
        }
        merged.push_str(lines[index]);
        index += 1;
    }
    if !additions.is_empty() {
        if !merged.is_empty() && !merged.ends_with('\n') {
            merged.push_str(newline);
        }
        for line in additions {
            merged.push_str(&line);
            merged.push_str(newline);
        }
    }
    Ok(merged)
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
        assert_eq!(
            merged.unwrap().as_str(),
            "# keep me\nA=1\nB=new\nC=3\nD=4\n"
        );
    }

    #[test]
    fn keeps_exports() {
        let existing = "export A=1 # one\n  export B=2\n";
        let merged = apply(existing, &incoming(&[("A", "x"), ("B", "y")])).unwrap();
        assert_eq!(merged.as_str(), "export A=x # one\nexport B=y\n");
    }

    #[test]
    fn keeps_line_endings() {
        let existing = "A=1\r\nB=\"x\r\ny\"\r\nC=3\r\n";
        let merged = apply(existing, &incoming(&[("A", "2"), ("B", "z")])).unwrap();
        assert_eq!(merged.as_str(), "A=2\r\nB=z\r\nC=3\r\n");
        let added = apply("A=1\r\nB=2", &incoming(&[("B", "3"), ("C", "4")])).unwrap();
        assert_eq!(added.as_str(), "A=1\r\nB=3\r\nC=4\r\n");
        let added = apply("A=1\r\nB=2", &incoming(&[("C", "4")])).unwrap();
        assert_eq!(added.as_str(), "A=1\r\nB=2\r\nC=4\r\n");
    }

    #[test]
    fn replaces_only_the_line_of_a_commented_value() {
        let existing = "FLAG=\"false\" # set to \"true\"\nKEY=\"old\"\nLAST=1\n";
        let merged = apply(existing, &incoming(&[("FLAG", "true"), ("KEY", "new")])).unwrap();
        assert_eq!(
            merged.as_str(),
            "FLAG=true # set to \"true\"\nKEY=new\nLAST=1\n"
        );
    }

    #[test]
    fn keeps_the_comment_behind_a_changed_value() {
        let existing = "A=\"old\" # rotate in March\r\nB=old#1  # it's\nC=old\nD='x\ny' # last";
        let new = incoming(&[("A", "it's"), ("B", "2"), ("C", "3"), ("D", "z #\\")]);
        let merged = apply(existing, &new).unwrap();
        let expected = "A=\"it's\" # rotate in March\r\nB=2 # it's\nC=3\nD='z #\\' #'. # last\r\n";
        assert_eq!(merged.as_str(), expected);
        assert_eq!(plan(&merged, &new).same.len(), 4);

        let lines = apply("A=1 # one\nB=2\n", &incoming(&[("A", "\"'\n")])).unwrap();
        assert_eq!(parse(&lines).get("A").unwrap().value.as_str(), "\"'\n");
        assert!(!lines.contains("# one"));
    }

    #[test]
    fn keeps_or_replaces_a_key_without_quotes_as_a_whole() {
        let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
        let existing = format!("A=1\nKEY={begin}\n  MIIE\n\ndGFpbA==\n{end} # May\nB=2\n");
        let merged = apply(&existing, &incoming(&[("A", "2"), ("C", "3")])).unwrap();
        assert_eq!(*merged, existing.replace("A=1", "A=2") + "C=3\n");

        let new = format!("{begin}\nZm9v\n{end}");
        let merged = apply(&existing, &incoming(&[("KEY", new.as_str())])).unwrap();
        let expected = format!("A=1\nKEY=\"{begin}\\nZm9v\\n{end}\" # May\nB=2\n");
        assert_eq!(*merged, expected);
        assert_eq!(parse(&merged).get("KEY").unwrap().value.as_str(), new);
    }

    #[test]
    fn refuses_values_the_file_cannot_hold() {
        let error = apply("A=1\n", &incoming(&[("B", "'\"`\n#")])).unwrap_err();
        assert!(error.to_string().contains('B'));
    }

    #[test]
    fn applies_to_empty_files() {
        let merged = apply("", &incoming(&[("A", "has space")])).unwrap();
        assert_eq!(merged.as_str(), "A='has space'\n");
        let unchanged = apply("A=1\n", &incoming(&[("A", "1")])).unwrap();
        assert_eq!(unchanged.as_str(), "A=1\n");
    }
}
