//! `.env` parser, the only one in the Rust code.
//!
//! It reads values the way dotenv 16 does, because that is what most apps load their env files
//! with: single, double and backtick quotes, values over several lines, comments after values,
//! `export` prefixes and `KEY: value`. The TypeScript engine in `packages/core` follows the same
//! rules, and both must pass the shared cases in `fixtures/env`. Where Node's `util.parseEnv`
//! reads something else, the case says so and a system test checks it against Node.
//!
//! Three rules surprise people, so they are on purpose and reported as issues or documented:
//!
//! - An unquoted value ends at the first `#`, also without a space before it (`A=abc#def` is
//!   `abc`), as in Ruby and PHP. Docker Compose, Python, Go and shells keep `abc#def`; see
//!   [`Entry::other_reading`].
//! - Double quotes only turn `\n` and `\r` into line breaks. `\"` keeps its backslash.
//! - The lines of a key without quotes are never names. Dotenv reads the last one, `dGFpbA==`, as
//!   a variable, and everything that lists names would show it. See [`KeyText`].
//!
//! Values are zeroized when they are dropped and never show up in `Debug` output.

pub(crate) mod key_block;

use std::collections::{HashMap, HashSet};
use std::fmt;

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::text::{is_js_whitespace, js_trim, js_trim_end};
use key_block::Block;

pub use crate::text::is_env_name;

const INVALID_LINE: &str = "Expected a KEY=value assignment.";
const WHITESPACE: &str = "Leading or trailing whitespace may behave differently across runtimes.";
const COLON: &str = "Not every tool reads KEY: value; write KEY=value.";
const NOT_PORTABLE: &str =
    "Shells cannot set this name; use letters, digits and underscores, and no digit first.";
const UNCLOSED_QUOTE: &str = "The quoted value is not closed.";
const TEXT_AFTER_QUOTE: &str = "There is text after the closing quote.";
const HASH_CUTS: &str = "The value stops at #; put it in quotes to keep the rest.";
const UNQUOTED_KEY: &str = "Most tools read only the first line of a key without quotes.";
const DUPLICATE_KEY: &str = "Duplicate key; the last value usually wins.";
const EMPTY_VALUE: &str = "This variable has an empty value.";

/// One `KEY=value` assignment.
#[derive(Clone, PartialEq, Eq)]
pub struct Entry {
    /// Variable name.
    pub key: String,
    /// Value, as dotenv reads it.
    pub value: Zeroizing<String>,
    /// 1-based line where the assignment starts.
    pub line: usize,
    /// 1-based line where it ends. Differs from `line` for values over several lines, and for a
    /// key without quotes, although its `value` is only the first line.
    pub last_line: usize,
    /// Byte in the last line where the value ends, quotes included. Only a comment can follow.
    pub value_end: usize,
    /// Quote around the value, if any.
    pub quote: Option<char>,
    /// The value as Docker Compose, Python, Go or shells read it, when that is not `value`: they
    /// keep `#` inside a word and decode `\"` and `\\` in double quotes. [`crate::loader`] knows
    /// what each of them does.
    pub other_reading: Option<Zeroizing<String>>,
    /// The text of the assignment behind the `=`, with quotes and comment.
    pub(crate) written: Zeroizing<String>,
}

impl Entry {
    /// Every value a tool may get from this assignment. Code that hides secrets must hide all
    /// of them.
    pub fn readings(&self) -> impl Iterator<Item = &str> {
        let other = self.other_reading.iter().map(|value| value.as_str());
        std::iter::once(self.value.as_str()).chain(other)
    }
}

impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("key", &self.key)
            .field("line", &self.line)
            .field("last_line", &self.last_line)
            .finish_non_exhaustive()
    }
}

/// A key or certificate that stands in the file without quotes, or a line that can only be a
/// part of one. No tool reads all of it as a value, so [`Entry::readings`] does not have it. Code
/// that hides secrets must hide it too.
#[derive(Clone, PartialEq, Eq)]
pub struct KeyText {
    /// The variable it was written for. `None` in a comment, or without a name in front.
    pub key: Option<String>,
    /// 1-based line where it starts.
    pub line: usize,
    /// 1-based line where it ends.
    pub last_line: usize,
    /// The lines as they are in the file, from the BEGIN marker on.
    pub text: Zeroizing<String>,
}

impl fmt::Debug for KeyText {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("KeyText")
            .field("key", &self.key)
            .field("line", &self.line)
            .field("last_line", &self.last_line)
            .finish_non_exhaustive()
    }
}

/// How serious a parser issue is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    /// The line is broken: it is not an assignment, or its quotes do not add up.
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
    /// Variable name, when the line has one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub key: Option<String>,
    /// Human readable explanation.
    pub message: String,
}

/// Result of parsing one file. Holds values, so it cannot be serialized.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Document {
    /// Assignments in file order, duplicates included.
    pub entries: Vec<Entry>,
    /// Problems in the order they were found.
    pub issues: Vec<Issue>,
    /// Keys assigned more than once, in first-seen order.
    pub duplicate_keys: Vec<String>,
    /// Keys and certificates without quotes, in file order.
    pub key_texts: Vec<KeyText>,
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

    /// Name and winning value of every key, in first-seen order of the key.
    pub fn into_pairs(self) -> Vec<(String, Zeroizing<String>)> {
        self.unique_entries()
            .into_iter()
            .map(|entry| (entry.key.clone(), entry.value.clone()))
            .collect()
    }

    /// Whether a line is only the content of something: of a value that starts above it, or of a
    /// key without a name. Such a line is neither a variable nor a comment.
    pub fn is_content(&self, line: usize) -> bool {
        let inside = |first: usize, last: usize| first <= line && line <= last;
        let mut entries = self.entries.iter();
        let mut keys = self.key_texts.iter().filter(|text| text.key.is_none());
        entries.any(|entry| inside(entry.line + 1, entry.last_line))
            || keys.any(|text| inside(text.line, text.last_line))
    }

    /// The key without quotes that was written for this assignment.
    pub fn key_text(&self, entry: &Entry) -> Option<&KeyText> {
        let mut texts = self.key_texts.iter();
        texts.find(|text| text.key.is_some() && text.line == entry.line)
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
    let clean;
    let text = if source.contains('\r') {
        clean = unix_newlines(source);
        clean.as_str()
    } else {
        source
    };
    let mut entries: Vec<Entry> = Vec::new();
    let mut issues = Vec::new();
    let mut counts: HashMap<String, usize> = HashMap::new();
    let mut first_seen: Vec<String> = Vec::new();
    let mut key_texts = Vec::new();

    let mut start = 0;
    let mut line = 1;
    while start <= text.len() {
        let first_end = line_end(text, start);
        let raw_line = &text[start..first_end];
        let trimmed = js_trim(raw_line);
        let is_text = !trimmed.is_empty() && !trimmed.starts_with('#');
        let written = if is_text { assignment(raw_line) } else { None };
        let is_assignment = written.is_some();
        let variable =
            written.filter(|it| !key_block::is_key_line(it.key, &raw_line[it.value_start..]));
        let Some(assignment) = variable else {
            if is_text {
                issues.push(issue(Severity::Error, line, None, INVALID_LINE));
            }
            let key_line = is_assignment.then_some(Block {
                start,
                stop: first_end,
                end: first_end,
            });
            let block = key_block::find(text, start, first_end).or(key_line);
            let end = block.as_ref().map_or(first_end, |block| block.end);
            let last_line = line + line_breaks(&text[start..end]);
            key_texts.extend(block.map(|block| key_text(text, None, &block, line, last_line)));
            start = end + 1;
            line = last_line + 1;
            continue;
        };
        let key = assignment.key;
        let value = read_value(text, start + assignment.value_start, first_end);
        let block = key_block::find(text, start, value.end);
        let (stop, end) = match &block {
            Some(block) => (block.stop, block.end),
            None => (value.stop, value.end),
        };
        let last_line = line + line_breaks(&text[start..end]);

        let count = counts.entry(key.to_owned()).or_insert(0);
        *count += 1;
        let duplicate = *count > 1;
        if !duplicate {
            first_seen.push(key.to_owned());
        }
        let error = value.error.or(block.as_ref().map(|_| UNQUOTED_KEY));
        issues.extend(error.map(|error| issue(Severity::Error, line, Some(key), error)));
        let warnings = [
            (raw_line != trimmed, WHITESPACE),
            (assignment.colon, COLON),
            (!is_env_name(key), NOT_PORTABLE),
            (value.hash_cuts, HASH_CUTS),
            (duplicate, DUPLICATE_KEY),
            (value.text.is_empty(), EMPTY_VALUE),
        ];
        for (_, message) in warnings.into_iter().filter(|(applies, _)| *applies) {
            issues.push(issue(Severity::Warning, line, Some(key), message));
        }
        key_texts.extend(block.map(|block| key_text(text, Some(key), &block, line, last_line)));
        entries.push(Entry {
            key: key.to_owned(),
            value: value.text,
            line,
            last_line,
            value_end: stop - text[..end].rfind('\n').map_or(0, |at| at + 1),
            quote: value.quote,
            other_reading: value.other,
            written: Zeroizing::new(text[start + assignment.separator_end..value.end].to_owned()),
        });
        start = end + 1;
        line = last_line + 1;
    }

    issues.extend(missing_references(&entries));
    let duplicate_keys = first_seen
        .into_iter()
        .filter(|key| counts.get(key).is_some_and(|count| *count > 1))
        .collect();
    Document {
        entries,
        issues,
        duplicate_keys,
        key_texts,
    }
}

/// The lines of a file with their line endings, numbered like [`Entry::line`] (minus one).
pub fn raw_lines(source: &str) -> Vec<&str> {
    let mut lines = Vec::new();
    let mut rest = source;
    while let Some(at) = rest.find(['\n', '\r']) {
        let end = if rest[at..].starts_with("\r\n") {
            at + 2
        } else {
            at + 1
        };
        lines.push(&rest[..end]);
        rest = &rest[end..];
    }
    lines.push(rest);
    lines
}

fn key_text(
    text: &str,
    key: Option<&str>,
    block: &Block,
    line: usize,
    last_line: usize,
) -> KeyText {
    KeyText {
        key: key.map(str::to_owned),
        line,
        last_line,
        text: Zeroizing::new(text[block.start..block.stop].to_owned()),
    }
}

fn line_breaks(text: &str) -> usize {
    text.matches('\n').count()
}

fn issue(severity: Severity, line: usize, key: Option<&str>, message: &str) -> Issue {
    Issue {
        severity,
        line,
        key: key.map(str::to_owned),
        message: message.to_owned(),
    }
}

/// Warnings for `${NAME}` when the file does not set `NAME`.
fn missing_references(entries: &[Entry]) -> Vec<Issue> {
    let keys: HashSet<&str> = entries.iter().map(|entry| entry.key.as_str()).collect();
    let mut issues = Vec::new();
    for entry in entries {
        for name in references(&entry.value) {
            if !keys.contains(name) {
                let message = format!("References missing variable {name}.");
                let key = Some(entry.key.as_str());
                issues.push(issue(Severity::Warning, entry.line, key, &message));
            }
        }
    }
    issues
}

/// `\r\n` and `\r` as `\n`, like dotenv.
fn unix_newlines(source: &str) -> Zeroizing<String> {
    let mut clean = Zeroizing::new(String::with_capacity(source.len()));
    let mut rest = source;
    while let Some(at) = rest.find('\r') {
        clean.push_str(&rest[..at]);
        clean.push('\n');
        rest = &rest[at + 1..];
        rest = rest.strip_prefix('\n').unwrap_or(rest);
    }
    clean.push_str(rest);
    clean
}

fn line_end(text: &str, from: usize) -> usize {
    text[from..].find('\n').map_or(text.len(), |at| from + at)
}

struct Assignment<'a> {
    key: &'a str,
    /// Where the `=` or `:` ends in the line.
    separator_end: usize,
    /// Where the value starts in the line.
    value_start: usize,
    /// Written as `KEY: value`.
    colon: bool,
}

/// `KEY=value` or `KEY: value`, with an optional `export` in front. `export` alone is a name.
fn assignment(line: &str) -> Option<Assignment<'_>> {
    let body = line.trim_start_matches(is_js_whitespace);
    let exported = body
        .strip_prefix("export")
        .filter(|rest| rest.starts_with(is_js_whitespace))
        .map(|rest| rest.trim_start_matches(is_js_whitespace));
    exported.into_iter().chain([body]).find_map(|rest| {
        let key_end = rest.find(|c: char| !is_key_char(c)).unwrap_or(rest.len());
        let (key, tail) = rest.split_at(key_end);
        if key.is_empty() {
            return None;
        }
        let after_colon = tail
            .strip_prefix(':')
            .filter(|value| value.starts_with(is_js_whitespace));
        let value = match after_colon {
            Some(value) => value,
            None => tail
                .trim_start_matches(is_js_whitespace)
                .strip_prefix('=')?,
        };
        let separator_end = line.len() - value.len();
        let value = value.trim_start_matches(is_js_whitespace);
        Some(Assignment {
            key,
            separator_end,
            value_start: line.len() - value.len(),
            colon: after_colon.is_some(),
        })
    })
}

/// Characters dotenv takes in a name.
fn is_key_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')
}

struct Value {
    text: Zeroizing<String>,
    quote: Option<char>,
    other: Option<Zeroizing<String>>,
    /// Where the value ends in the text; only a comment can follow on that line.
    stop: usize,
    /// Where the last line of the assignment ends in the text.
    end: usize,
    error: Option<&'static str>,
    hash_cuts: bool,
}

/// Reads the value that starts at `start`, on a line that ends at `end`.
fn read_value(text: &str, start: usize, end: usize) -> Value {
    let raw = &text[start..end];
    let opening = raw.chars().next();
    let opening = opening.filter(|c| matches!(c, '"' | '\'' | '`'));
    let double = opening == Some('"');

    let closing = opening.and_then(|quote| closing_quote(text, start, quote));
    if let Some(closing) = closing {
        let inner = &text[start + 1..closing];
        let other = (double && inner.contains('\\')).then(|| unescape(inner));
        let end = line_end(text, closing);
        let mut value = Value::new(decode(inner, double), opening, other, end);
        value.stop = closing + 1;
        return value;
    }

    let hash = raw.find('#');
    let cut = js_trim_end(&raw[..hash.unwrap_or(raw.len())]);
    let Some(quote) = opening else {
        // The others only see a comment after a space.
        let is_comment = |&(at, _): &(usize, &str)| text[..start + at].ends_with(is_js_whitespace);
        let comment = raw.match_indices('#').find(is_comment);
        let whole = js_trim_end(&raw[..comment.map_or(raw.len(), |(at, _)| at)]);
        let other = Some(Zeroizing::new(whole.to_owned()));
        let mut value = Value::new(decode(cut, false), None, other, end);
        value.stop = start + whole.len();
        value.hash_cuts = whole != cut;
        return value;
    };

    // The quotes do not add up. Like dotenv: take the line, without the quotes when the same
    // one happens to end it.
    let inner = cut.strip_prefix(quote).unwrap_or(cut);
    let kept = inner.strip_suffix(quote).unwrap_or(cut);
    let after_quote = &raw[1..];
    let (error, other) = match after_quote.find(quote) {
        Some(at) => (TEXT_AFTER_QUOTE, &after_quote[..at]),
        None => (UNCLOSED_QUOTE, js_trim_end(after_quote)),
    };
    let other = Some(Zeroizing::new(other.to_owned()));
    let mut value = Value::new(decode(kept, double), None, other, end);
    value.error = Some(error);
    value
}

impl Value {
    fn new(
        text: Zeroizing<String>,
        quote: Option<char>,
        other: Option<Zeroizing<String>>,
        end: usize,
    ) -> Self {
        Self {
            other: other.filter(|other| *other != text && !other.is_empty()),
            text,
            quote,
            stop: end,
            end,
            error: None,
            hash_cuts: false,
        }
    }
}

/// The quote that closes the value opened at `open`: only a comment may follow it on its line.
/// A quote after a backslash can close the value too, but a later one is preferred.
fn closing_quote(text: &str, open: usize, quote: char) -> Option<usize> {
    let mut found = None;
    let mut from = open + 1;
    while let Some(offset) = text[from..].find(quote) {
        let at = from + offset;
        let rest = text[at + 1..].trim_start_matches(|c: char| c != '\n' && is_js_whitespace(c));
        if rest.is_empty() || rest.starts_with(['\n', '#']) {
            found = Some(at);
        }
        if !text[..at].ends_with('\\') {
            break;
        }
        from = at + 1;
    }
    found
}

/// The value itself; double quotes turn `\n` and `\r` into line breaks.
fn decode(raw: &str, double: bool) -> Zeroizing<String> {
    let mut value = Zeroizing::new(String::with_capacity(raw.len()));
    let mut rest = raw;
    while let Some(at) = rest.find('\\').filter(|_| double) {
        value.push_str(&rest[..at]);
        let (decoded, used) = match rest.as_bytes().get(at + 1) {
            Some(b'n') => ('\n', 2),
            Some(b'r') => ('\r', 2),
            _ => ('\\', 1),
        };
        value.push(decoded);
        rest = &rest[at + used..];
    }
    value.push_str(rest);
    value
}

/// Double quotes as most of the others read them.
fn unescape(raw: &str) -> Zeroizing<String> {
    let mut value = Zeroizing::new(String::with_capacity(raw.len()));
    let mut chars = raw.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            value.push(c);
            continue;
        }
        match chars.next() {
            Some('n') => value.push('\n'),
            Some('r') => value.push('\r'),
            Some('t') => value.push('\t'),
            Some(escaped @ ('"' | '\\' | '$' | '`')) => value.push(escaped),
            other => {
                value.push('\\');
                value.extend(other);
            }
        }
    }
    value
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

    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
    use proptest::prelude::*;

    use super::*;

    #[derive(Debug, Deserialize)]
    struct Case {
        name: String,
        input: String,
        expected: Expected,
    }

    #[derive(Debug, Deserialize)]
    #[serde(rename_all = "camelCase")]
    struct Expected {
        entries: Vec<ExpectedEntry>,
        issues: Vec<ExpectedIssue>,
        duplicate_keys: Vec<String>,
    }

    #[derive(Debug, PartialEq, Eq, Deserialize)]
    struct ExpectedEntry {
        key: String,
        value: String,
        line: usize,
    }

    #[derive(Debug, PartialEq, Eq, Deserialize)]
    struct ExpectedIssue {
        severity: Severity,
        line: usize,
        #[serde(default)]
        key: Option<String>,
    }

    fn fixture_cases(folder: &str) -> BTreeMap<String, Case> {
        let fixtures = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../fixtures");
        fs::read_dir(fixtures.join(folder))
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

    fn pairs(text: &str) -> Vec<(String, String)> {
        parse(text)
            .entries
            .iter()
            .map(|entry| (entry.key.clone(), entry.value.as_str().to_owned()))
            .collect()
    }

    fn owned(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    fn value(text: &str) -> String {
        parse(text).entries[0].value.as_str().to_owned()
    }

    fn other(text: &str) -> Option<String> {
        let entry = parse(text).entries.remove(0);
        entry.other_reading.map(|value| value.as_str().to_owned())
    }

    #[test]
    fn passes_the_shared_fixtures() {
        let cases = fixture_cases("env");
        assert!(cases.len() >= 20, "expected the shared parser cases");
        let keys = fixture_cases("env/key-blocks");
        assert!(keys.len() >= 16, "expected the shared cases with keys");
        for (file, case) in cases.into_iter().chain(keys) {
            let context = format!("{file}: {}", case.name);
            let document = parse(&case.input);
            let entries: Vec<ExpectedEntry> = document
                .entries
                .iter()
                .map(|entry| ExpectedEntry {
                    key: entry.key.clone(),
                    value: entry.value.as_str().to_owned(),
                    line: entry.line,
                })
                .collect();
            assert_eq!(entries, case.expected.entries, "{context}");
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
    fn a_comment_after_a_quoted_value_ends_it() {
        let text = "FLAG=\"false\" # set to \"true\" to enable\nKEY='a' # it's here\nLAST=1\n";
        let expected = owned(&[("FLAG", "false"), ("KEY", "a"), ("LAST", "1")]);
        assert_eq!(pairs(text), expected);
        assert!(!parse(text).has_errors());
    }

    #[test]
    fn an_unclosed_quote_takes_one_line() {
        let text = "A=\"open\nB=\"2\"\nC='x\nD=`y # z\nE=1";
        let expected = owned(&[
            ("A", "\"open"),
            ("B", "2"),
            ("C", "'x"),
            ("D", "`y"),
            ("E", "1"),
        ]);
        assert_eq!(pairs(text), expected);
        let lines: Vec<usize> = parse(text)
            .issues
            .iter()
            .filter(|issue| issue.severity == Severity::Error)
            .map(|issue| issue.line)
            .collect();
        assert_eq!(lines, [1, 3, 4]);
    }

    #[test]
    fn handles_export_edge_cases() {
        let text = "export =1\nexport\t A=2\nexportFOO=3\nexport.x=4\nexport";
        let expected = owned(&[
            ("export", "1"),
            ("A", "2"),
            ("exportFOO", "3"),
            ("export.x", "4"),
        ]);
        assert_eq!(pairs(text), expected);
        assert_eq!(parse(text).issues.last().unwrap().line, 5);
    }

    #[test]
    fn decodes_values() {
        assert_eq!(value("A=\"\""), "");
        assert_eq!(value("A=\""), "\"");
        assert_eq!(value("A='a b'"), "a b");
        assert_eq!(value("A=\"C:\\new\\temp\""), "C:\new\\temp");
        assert_eq!(value("A='C:\\new'"), "C:\\new");
        assert_eq!(value("A=\"\\\\n\""), "\\\n");
        assert_eq!(value("A=plain # comment"), "plain");
        assert_eq!(value("A=a#b"), "a");
        assert_eq!(value("A=\"a\"b\""), "a\"b");
        assert_eq!(value("A=\"a\" b"), "\"a\" b");
    }

    #[test]
    fn keeps_what_other_tools_read() {
        assert_eq!(other("A=plain # comment"), None);
        assert_eq!(other("A=  # comment"), None);
        assert_eq!(other("A=abc#def # note").as_deref(), Some("abc#def"));
        assert_eq!(other("A=#fff").as_deref(), Some("#fff"));
        assert_eq!(other("A=\"a\\\"b\\\\c\"").as_deref(), Some("a\"b\\c"));
        assert_eq!(other("A=\"line\\nbreak\""), None);
        assert_eq!(other("A=\"open # x").as_deref(), Some("open # x"));
        assert_eq!(other("A=\"a\" b").as_deref(), Some("a"));
        let document = parse("A=abc#def");
        let readings: Vec<&str> = document.entries[0].readings().collect();
        assert_eq!(readings, ["abc", "abc#def"]);
    }

    #[test]
    fn reads_line_spans() {
        let text = "K=\"-----BEGIN-----\r\nabc\r\n-----END-----\"\r\nNEXT=1\rLAST=2";
        let document = parse(text);
        let spans: Vec<(usize, usize)> = document
            .entries
            .iter()
            .map(|entry| (entry.line, entry.last_line))
            .collect();
        assert_eq!(spans, [(1, 3), (4, 4), (5, 5)]);
        let first = document.entries[0].value.as_str();
        assert_eq!(first, "-----BEGIN-----\nabc\n-----END-----");
        let lines = raw_lines(text);
        assert_eq!(lines.len(), 5);
        assert_eq!(lines[2], "-----END-----\"\r\n");
        assert_eq!(lines[3], "NEXT=1\r");
        assert_eq!(lines.concat(), text);
    }

    /// The BEGIN and the END line of a private key.
    fn markers() -> [String; 2] {
        ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"))
    }

    #[test]
    fn a_key_without_quotes_belongs_to_its_variable() {
        let [begin, end] = markers();
        let key = format!("{begin}\nMIIE\n\n  # dGFpbA==\n{end}");
        let text = format!("A=1\nexport KEY={key}  # rotate in May\nB=2\n{key}\n# OLD={key}\n");
        let document = parse(&text.replace('\n', "\r\n"));
        assert_eq!(document.keys(), ["A", "KEY", "B"]);
        let entry = document.get("KEY").unwrap();
        assert_eq!((entry.line, entry.last_line), (2, 6));
        assert_eq!(*entry.value, begin);
        let last = raw_lines(&text)[5];
        assert_eq!(&last[entry.value_end..], "  # rotate in May\n");

        let keys = document.key_texts.iter();
        let keys: Vec<_> = keys
            .map(|it| (it.key.as_deref(), it.line, it.last_line))
            .collect();
        assert_eq!(keys, [(Some("KEY"), 2, 6), (None, 8, 12), (None, 13, 17)]);
        assert!(document.key_texts.iter().all(|it| *it.text == key));
        assert_eq!(document.key_text(entry), document.key_texts.first());
        assert!(document.key_text(&document.entries[0]).is_none());
        let content: Vec<usize> = (1..=18).filter(|line| document.is_content(*line)).collect();
        assert_eq!(content, [3, 4, 5, 6, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17]);
        assert!(!format!("{document:?}").contains("MIIE"));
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
        let pairs = document.into_pairs();
        assert_eq!((pairs[0].0.as_str(), pairs[0].1.as_str()), ("A", "3"));
        assert_eq!((pairs[1].0.as_str(), pairs[1].1.as_str()), ("B", "2"));
    }

    #[test]
    fn debug_never_shows_values() {
        let document = parse("TOKEN=super#secret\n");
        let text = format!("{document:?}");
        assert!(text.contains("TOKEN"));
        assert!(!text.contains("super") && !text.contains("secret"));
    }

    proptest! {
        #[test]
        fn never_panics(input in "[A-C=:'\"`#\\\\ \r\n\u{e9}\u{feff}nr$.-]{0,60}") {
            let document = parse(&input);
            let lines = raw_lines(&input).len();
            for entry in &document.entries {
                prop_assert!(entry.line <= entry.last_line && entry.last_line <= lines);
            }
        }

        /// Whatever a key looks like and however somebody pasted it, no line of it is a name.
        #[test]
        fn a_key_is_never_a_name(
            bytes in proptest::collection::vec(any::<u8>(), 48..200),
            width in prop_oneof![Just(64), Just(70), Just(76)],
            before in "[ \t#]{0,3}",
            is_closed in any::<bool>(),
        ) {
            let base64 = STANDARD.encode(bytes);
            let [mut key, end] = markers();
            for start in (0..base64.len()).step_by(width) {
                let line = &base64[start..base64.len().min(start + width)];
                key.extend(["\n", &before, line]);
            }
            if is_closed {
                key.extend(["\n", &end]);
            }
            let document = parse(&format!("A=1\nKEY={key}\nB=2\n# {key}\nC=3\n{key}\nD=4\n"));
            prop_assert_eq!(document.keys(), ["A", "KEY", "B", "C", "D"]);
            prop_assert_eq!(document.key_texts.len(), 3);
            for text in &document.key_texts {
                prop_assert_eq!(text.text.as_str(), key.as_str());
            }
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
                prop_assert_eq!(entry.value.as_str(), value.as_str());
            }
        }

        #[test]
        fn single_quotes_are_literal(value in "[ -&(-\\[\\]-~\n\t]{0,40}") {
            // Every printable character except the quote itself and the backslash.
            let source = format!("A='{value}' # it's a note\nNEXT=1\n");
            let document = parse(&source);
            prop_assert_eq!(document.entries.len(), 2);
            prop_assert_eq!(document.entries[0].value.as_str(), value.as_str());
            prop_assert!(!document.has_errors());
        }
    }
}
