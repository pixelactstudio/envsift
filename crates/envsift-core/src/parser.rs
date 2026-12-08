//! `.env` parser.
//!
//! The parser mirrors the TypeScript engine in `packages/core` (quotes, multiline values,
//! `export` prefixes, comments, duplicates and `${VAR}` references). Both implementations must
//! pass the shared cases in `fixtures/env`.

use std::collections::{HashMap, HashSet};

use serde::{Deserialize, Serialize};

use crate::text::{is_js_whitespace, is_line_terminator, js_trim, js_trim_end};

pub use crate::text::is_env_name;

const INVALID_LINE: &str = "Expected a portable KEY=value assignment.";
const WHITESPACE: &str = "Leading or trailing whitespace may behave differently across runtimes.";
const UNCLOSED_QUOTE: &str = "The quoted value is not closed.";
const DUPLICATE_KEY: &str = "Duplicate key; the last value usually wins.";
const EMPTY_VALUE: &str = "This variable has an empty value.";

/// One `KEY=value` assignment.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    /// Variable name.
    pub key: String,
    /// Decoded value.
    pub value: String,
    /// 1-based line where the assignment starts.
    pub line: usize,
}

/// How serious a parser issue is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The line is not a valid assignment.
    Error,
    /// The line is valid but probably not what the author meant.
    Warning,
}

/// A problem found while parsing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Issue {
    /// How serious the issue is.
    pub severity: Severity,
    /// 1-based line of the issue.
    pub line: usize,
    /// Variable name, when the line has a valid one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Human readable explanation.
    pub message: String,
}

/// Result of parsing one file.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Document {
    /// Assignments in file order, duplicates included.
    pub entries: Vec<Entry>,
    /// Problems in the order they were found.
    pub issues: Vec<Issue>,
    /// Keys assigned more than once, in first-seen order.
    pub duplicate_keys: Vec<String>,
}

impl Document {
    /// The assignment that wins for `key` (the last one, like dotenv).
    pub fn get(&self, key: &str) -> Option<&Entry> {
        self.entries.iter().rev().find(|entry| entry.key == key)
    }

    /// Unique keys in first-seen order.
    pub fn keys(&self) -> Vec<&str> {
        let mut seen = HashSet::new();
        self.entries
            .iter()
            .map(|entry| entry.key.as_str())
            .filter(|key| seen.insert(*key))
            .collect()
    }

    /// The winning assignment of every key, in first-seen order of the key.
    pub fn unique_entries(&self) -> Vec<&Entry> {
        // One pass for the winners instead of a `get` per key, which is quadratic in the
        // number of entries.
        let mut winners: HashMap<&str, &Entry> = HashMap::with_capacity(self.entries.len());
        for entry in &self.entries {
            winners.insert(entry.key.as_str(), entry);
        }
        self.keys()
            .into_iter()
            .filter_map(|key| winners.get(key).copied())
            .collect()
    }

    /// Whether any issue is an error.
    pub fn has_errors(&self) -> bool {
        self.issues
            .iter()
            .any(|issue| issue.severity == Severity::Error)
    }
}

/// Parses `.env` text.
pub fn parse(source: &str) -> Document {
    let lines: Vec<&str> = source
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut entries = Vec::new();
    let mut issues = Vec::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut first_seen: Vec<String> = Vec::new();

    let mut index = 0;
    while index < lines.len() {
        let raw_line = lines[index];
        let line = index + 1;
        let trimmed = js_trim(raw_line);
        if trimmed.is_empty() || trimmed.starts_with('#') {
            index += 1;
            continue;
        }

        let parsed = assignment(raw_line).filter(|(key, _)| is_env_name(key));
        let Some((key, raw_value)) = parsed else {
            issues.push(issue(Severity::Error, line, None, INVALID_LINE));
            index += 1;
            continue;
        };

        if raw_line != trimmed {
            issues.push(issue(Severity::Warning, line, Some(key), WHITESPACE));
        }

        let mut raw_value = raw_value.to_owned();
        let quote = raw_value.chars().next().filter(|c| matches!(c, '"' | '\''));
        if let Some(quote) = quote {
            while !has_closing_quote(&raw_value, quote) && index + 1 < lines.len() {
                index += 1;
                raw_value.push('\n');
                raw_value.push_str(lines[index]);
            }
            let trimmed_len = js_trim_end(&raw_value).len();
            raw_value.truncate(trimmed_len);
            if !has_closing_quote(&raw_value, quote) {
                issues.push(issue(Severity::Error, line, Some(key), UNCLOSED_QUOTE));
            }
        }

        let value = decode_value(&raw_value);
        let count = counts.entry(key.to_owned()).or_insert(0);
        *count += 1;
        if *count == 1 {
            first_seen.push(key.to_owned());
        } else {
            issues.push(issue(Severity::Warning, line, Some(key), DUPLICATE_KEY));
        }
        if value.is_empty() {
            issues.push(issue(Severity::Warning, line, Some(key), EMPTY_VALUE));
        }
        entries.push(Entry {
            key: key.to_owned(),
            value,
            line,
        });
        index += 1;
    }

    let keys: HashSet<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
    for entry in &entries {
        for name in references(&entry.value) {
            if !keys.contains(name) {
                issues.push(Issue {
                    severity: Severity::Warning,
                    line: entry.line,
                    key: Some(entry.key.clone()),
                    message: format!("References missing variable {name}."),
                });
            }
        }
    }

    let duplicate_keys = first_seen
        .into_iter()
        .filter(|key| counts.get(key).is_some_and(|count| *count > 1))
        .collect();
    Document {
        entries,
        issues,
        duplicate_keys,
    }
}

fn issue(severity: Severity, line: usize, key: Option<&str>, message: &str) -> Issue {
    Issue {
        severity,
        line,
        key: key.map(str::to_owned),
        message: message.to_owned(),
    }
}

/// `^(?:export\s+)?([^=]+?)\s*=(.*)$` on the trimmed line, with both groups trimmed.
fn assignment(line: &str) -> Option<(&str, &str)> {
    let trimmed = js_trim(line);
    let equals = trimmed.find('=')?;
    let before = &trimmed[..equals];
    if before.is_empty() {
        return None;
    }
    let key = strip_export(before).unwrap_or(before);
    Some((js_trim(key), js_trim(&trimmed[equals + 1..])))
}

/// The key part after an `export` prefix, when the regex would take the prefix.
fn strip_export(before: &str) -> Option<&str> {
    let rest = before.strip_prefix("export")?;
    let spaces: usize = rest
        .chars()
        .take_while(|c| is_js_whitespace(*c))
        .map(char::len_utf8)
        .sum();
    if spaces == 0 {
        return None;
    }
    if spaces == rest.len() {
        // Only whitespace follows `export`: the regex keeps one whitespace character as the key
        // when there are at least two, and otherwise falls back to `export` as the key.
        return (rest.chars().count() >= 2).then_some("");
    }
    Some(&rest[spaces..])
}

fn has_closing_quote(raw_value: &str, quote: char) -> bool {
    let value = js_trim_end(raw_value);
    let Some(body) = value.strip_suffix(quote) else {
        return false;
    };
    let backslashes = body.chars().rev().take_while(|c| *c == '\\').count();
    backslashes % 2 == 0
}

fn decode_value(raw_value: &str) -> String {
    let double = raw_value.starts_with('"') && raw_value.ends_with('"');
    let single = raw_value.starts_with('\'') && raw_value.ends_with('\'');
    if double || single {
        if double {
            let escaped = raw_value.replace('\n', "\\n");
            if let Ok(decoded) = serde_json::from_str::<String>(&escaped) {
                return decoded;
            }
        }
        // Dotenv quoting is looser than JSON; removing the quotes is still safe.
        return if raw_value.len() >= 2 {
            raw_value[1..raw_value.len() - 1].to_owned()
        } else {
            String::new()
        };
    }
    let end = comment_start(raw_value).unwrap_or(raw_value.len());
    js_trim_end(&raw_value[..end]).to_owned()
}

/// Start of the first match of `/\s+#.*$/` (JavaScript semantics, no flags).
fn comment_start(raw_value: &str) -> Option<usize> {
    let mut chars = raw_value.char_indices().peekable();
    while let Some((start, c)) = chars.next() {
        if !is_js_whitespace(c) {
            continue;
        }
        let mut end = start + c.len_utf8();
        while let Some(&(next_index, next)) = chars.peek() {
            if !is_js_whitespace(next) {
                break;
            }
            end = next_index + next.len_utf8();
            chars.next();
        }
        let rest = &raw_value[end..];
        if rest.starts_with('#') && !rest.contains(is_line_terminator) {
            return Some(start);
        }
    }
    None
}

/// Names in `${NAME}` references, in order.
fn references(value: &str) -> Vec<&str> {
    let mut found = Vec::new();
    let mut rest = value;
    while let Some(start) = rest.find("${") {
        let after = &rest[start + 2..];
        let name_len = after
            .char_indices()
            .take_while(|(index, c)| {
                c.is_ascii_alphabetic() || *c == '_' || (*index > 0 && c.is_ascii_digit())
            })
            .count();
        if name_len > 0 && after[name_len..].starts_with('}') {
            found.push(&after[..name_len]);
            rest = &after[name_len + 1..];
        } else {
            rest = &rest[start + 1..];
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::fs;
    use std::path::PathBuf;

    use proptest::prelude::*;

    use super::*;

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Case {
        name: String,
        input: String,
        expected: Expected,
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Expected {
        entries: Vec<Entry>,
        issues: Vec<ExpectedIssue>,
        duplicate_keys: Vec<String>,
    }

    #[derive(Debug, PartialEq, Eq, Deserialize)]
    struct ExpectedIssue {
        severity: Severity,
        line: usize,
        #[serde(default)]
        key: Option<String>,
    }

    fn fixture_cases() -> BTreeMap<String, Case> {
        let directory = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures/env");
        fs::read_dir(directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|path| path.extension().is_some_and(|ext| ext == "json"))
            .map(|path| {
                let text = fs::read_to_string(&path).unwrap();
                let name = path.file_name().unwrap().to_string_lossy().into_owned();
                (name, serde_json::from_str(&text).unwrap())
            })
            .collect()
    }

    #[test]
    fn passes_the_shared_fixtures() {
        let cases = fixture_cases();
        assert!(cases.len() >= 10, "expected the shared parser cases");
        for (file, case) in cases {
            let context = format!("{file}: {}", case.name);
            let document = parse(&case.input);
            assert_eq!(document.entries, case.expected.entries, "{context}");
            let issues: Vec<ExpectedIssue> = document
                .issues
                .iter()
                .map(|issue| ExpectedIssue {
                    severity: issue.severity,
                    line: issue.line,
                    key: issue.key.clone(),
                })
                .collect();
            assert_eq!(issues, case.expected.issues, "{context}");
            let duplicates = case.expected.duplicate_keys;
            assert_eq!(document.duplicate_keys, duplicates, "{context}");
        }
    }

    #[test]
    fn handles_export_edge_cases() {
        let document = parse("export =1\nexport  =2\nexportFOO=3");
        assert_eq!(document.entries.len(), 2);
        assert_eq!(document.entries[0].key, "export");
        assert_eq!(document.entries[1].key, "exportFOO");
        assert_eq!(document.issues[0].severity, Severity::Error);
        assert_eq!(document.issues[0].line, 2);
    }

    #[test]
    fn decodes_values() {
        assert_eq!(decode_value("\"\""), "");
        assert_eq!(decode_value("\""), "");
        assert_eq!(decode_value("'a b'"), "a b");
        assert_eq!(decode_value("\"tab\\tsep\""), "tab\tsep");
        assert_eq!(decode_value("plain # comment"), "plain");
        assert_eq!(decode_value("a#b"), "a#b");
        assert_eq!(decode_value("a\n# b"), "a");
        assert_eq!(decode_value("a #b\nc"), "a #b\nc");
    }

    #[test]
    fn finds_references() {
        assert_eq!(references("${A}-${B_2}"), vec!["A", "B_2"]);
        assert_eq!(references("${${A}"), vec!["A"]);
        assert_eq!(references("${1A} ${} $A"), Vec::<&str>::new());
    }

    #[test]
    fn document_helpers() {
        let document = parse("A=1\nB=2\nA=3");
        let winner = document.get("A").map(|entry| entry.value.as_str());
        assert_eq!(winner, Some("3"));
        assert_eq!(document.keys(), vec!["A", "B"]);
        assert_eq!(document.unique_entries().len(), 2);
        assert!(!document.has_errors());
        assert!(parse("bad line").has_errors());
    }

    proptest! {
        #[test]
        fn never_panics(input in "\\PC{0,200}") {
            let _document = parse(&input);
        }

        #[test]
        fn plain_values_round_trip(
            entries in proptest::collection::vec(
                ("[A-Z_][A-Z0-9_]{0,12}", "[A-Za-z0-9_./:@%+,=-]{0,24}"),
                1..12,
            )
        ) {
            let mut source = String::new();
            for (key, value) in &entries {
                source.push_str(key);
                source.push('=');
                source.push_str(value);
                source.push('\n');
            }
            let document = parse(&source);
            prop_assert_eq!(document.entries.len(), entries.len());
            for (entry, (key, value)) in document.entries.iter().zip(&entries) {
                prop_assert_eq!(&entry.key, key);
                prop_assert_eq!(&entry.value, value);
            }
        }

        #[test]
        fn quoted_values_round_trip(
            entries in proptest::collection::vec(
                ("[A-Z_][A-Z0-9_]{0,12}", "[ -~\n\t]{0,24}"),
                1..8,
            )
        ) {
            let mut source = String::new();
            for (key, value) in &entries {
                source.push_str(key);
                source.push('=');
                source.push_str(&serde_json::to_string(value).unwrap());
                source.push('\n');
            }
            let document = parse(&source);
            prop_assert_eq!(document.entries.len(), entries.len());
            for (entry, (key, value)) in document.entries.iter().zip(&entries) {
                prop_assert_eq!(&entry.key, key);
                prop_assert_eq!(&entry.value, value);
            }
            prop_assert!(!document.has_errors());
        }
    }
}
