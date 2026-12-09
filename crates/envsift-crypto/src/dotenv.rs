//! A small `.env` reader and writer for the values envsift decrypts and imports.
//!
//! It understands `KEY=value`, `export KEY=value`, comments, inline comments after unquoted
//! values, single quotes (literal), double quotes (with `\n`, `\r`, `\t`, `\"` and `\\` escapes)
//! and backticks, including values that span several lines. [`format_entry`] writes values so
//! that [`parse`] reads them back unchanged.

use std::fmt;

use zeroize::Zeroizing;

/// One assignment with the lines it occupies.
#[derive(Clone, PartialEq, Eq)]
pub struct Entry {
    /// Variable name.
    pub key: String,
    /// Decoded value.
    pub value: Zeroizing<String>,
    /// 0-based index of the first line.
    pub first_line: usize,
    /// 0-based index of the last line (differs from `first_line` for multiline values).
    pub last_line: usize,
}

impl fmt::Debug for Entry {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Entry")
            .field("key", &self.key)
            .field("first_line", &self.first_line)
            .field("last_line", &self.last_line)
            .finish_non_exhaustive()
    }
}

/// Whether `name` is a valid variable name (`[A-Za-z_][A-Za-z0-9_]*`).
pub fn is_valid_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|first| first.is_ascii_alphabetic() || first == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Parses `.env` text. Invalid lines are skipped; later duplicates follow earlier ones.
pub fn parse(text: &str) -> Vec<Entry> {
    let lines: Vec<&str> = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .collect();
    let mut entries = Vec::new();
    let mut index = 0;
    while index < lines.len() {
        let first_line = index;
        let line = lines[index].trim_start();
        index += 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let line = line.strip_prefix("export ").map_or(line, str::trim_start);
        let Some((key, rest)) = line.split_once('=') else {
            continue;
        };
        let key = key.trim();
        if !is_valid_name(key) {
            continue;
        }
        let rest = rest.trim_start();
        let value = match rest.chars().next() {
            Some(quote @ ('"' | '\'' | '`')) => {
                let (value, used) = read_quoted(&rest[1..], quote, &lines[index..]);
                index += used;
                value
            }
            _ => Zeroizing::new(unquoted(rest).to_owned()),
        };
        entries.push(Entry {
            key: key.to_owned(),
            value,
            first_line,
            last_line: index - 1,
        });
    }
    entries
}

/// Unquoted value: up to an inline comment (` #`), trimmed.
fn unquoted(rest: &str) -> &str {
    let end = rest
        .char_indices()
        .find(|&(at, c)| c == '#' && (at == 0 || rest[..at].ends_with([' ', '\t'])))
        .map_or(rest.len(), |(at, _)| at);
    rest[..end].trim()
}

/// Reads a quoted value that starts after the opening quote. Returns the value and how many
/// extra lines it used. An unterminated quote keeps the rest of the first line as the value.
fn read_quoted(first: &str, quote: char, following: &[&str]) -> (Zeroizing<String>, usize) {
    let mut value = Zeroizing::new(String::new());
    let mut current = first;
    let mut used = 0;
    loop {
        let mut chars = current.chars();
        while let Some(c) = chars.next() {
            if c == quote {
                return (value, used);
            }
            if c == '\\' && quote == '"' {
                match chars.next() {
                    Some('n') => value.push('\n'),
                    Some('r') => value.push('\r'),
                    Some('t') => value.push('\t'),
                    Some(escaped @ ('"' | '\\')) => value.push(escaped),
                    Some(other) => {
                        value.push('\\');
                        value.push(other);
                    }
                    None => value.push('\\'),
                }
                continue;
            }
            value.push(c);
        }
        if used == following.len() {
            // Unterminated: fall back to the first line as written.
            let mut literal = Zeroizing::new(String::with_capacity(first.len() + 1));
            literal.push(quote);
            literal.push_str(first.trim_end());
            return (literal, 0);
        }
        value.push('\n');
        current = following[used];
        used += 1;
    }
}

/// Characters that never need quotes, besides ASCII letters and digits.
const PLAIN_PUNCTUATION: &str = "_-./:@+,%=";

fn is_plain(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || PLAIN_PUNCTUATION.contains(c))
}

/// Writes a value so that [`parse`] reads it back unchanged.
pub fn format_value(value: &str) -> String {
    if is_plain(value) {
        return value.to_owned();
    }
    if !value.contains('\'') && !value.chars().any(char::is_control) {
        return format!("'{value}'");
    }
    let mut quoted = String::with_capacity(value.len() + 2);
    quoted.push('"');
    for c in value.chars() {
        match c {
            '"' => quoted.push_str("\\\""),
            '\\' => quoted.push_str("\\\\"),
            '\n' => quoted.push_str("\\n"),
            '\r' => quoted.push_str("\\r"),
            '\t' => quoted.push_str("\\t"),
            other => quoted.push(other),
        }
    }
    quoted.push('"');
    quoted
}

/// `KEY=value` with the value formatted by [`format_value`], without a newline.
pub fn format_entry(key: &str, value: &str) -> Zeroizing<String> {
    Zeroizing::new(format!("{key}={}", format_value(value)))
}

/// A whole file: optional header comment lines, then one line per entry.
pub fn render(header: &[&str], entries: &[(String, Zeroizing<String>)]) -> Zeroizing<String> {
    let mut text = Zeroizing::new(String::new());
    for line in header {
        text.push_str("# ");
        text.push_str(line);
        text.push('\n');
    }
    for (key, value) in entries {
        text.push_str(&format_entry(key, value));
        text.push('\n');
    }
    text
}

/// Last value of every key, in first-seen order.
pub fn to_pairs(entries: Vec<Entry>) -> Vec<(String, Zeroizing<String>)> {
    let mut pairs: Vec<(String, Zeroizing<String>)> = Vec::new();
    for entry in entries {
        if let Some(existing) = pairs.iter_mut().find(|(key, _)| *key == entry.key) {
            existing.1 = entry.value;
        } else {
            pairs.push((entry.key, entry.value));
        }
    }
    pairs
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn pairs(text: &str) -> Vec<(String, String)> {
        parse(text)
            .into_iter()
            .map(|entry| (entry.key, entry.value.as_str().to_owned()))
            .collect()
    }

    fn owned(items: &[(&str, &str)]) -> Vec<(String, String)> {
        items
            .iter()
            .map(|(key, value)| ((*key).to_owned(), (*value).to_owned()))
            .collect()
    }

    #[test]
    fn parses_common_forms() {
        let text = "# comment\n\nA=1\nexport B = two \nC='single # not comment'\n\
                    D=\"line\\nnext \\\"q\\\"\"\nE=value # comment\nF=#hash\nbad line\n\
                    1X=no\nG=\r\n";
        assert_eq!(
            pairs(text),
            owned(&[
                ("A", "1"),
                ("B", "two"),
                ("C", "single # not comment"),
                ("D", "line\nnext \"q\""),
                ("E", "value"),
                ("F", ""),
                ("G", ""),
            ])
        );
    }

    #[test]
    fn reads_multiline_values_and_line_spans() {
        let text = "KEY=\"-----BEGIN-----\nabc\n-----END-----\"\nNEXT=1\n";
        let entries = parse(text);
        assert_eq!(
            entries[0].value.as_str(),
            "-----BEGIN-----\nabc\n-----END-----"
        );
        assert_eq!((entries[0].first_line, entries[0].last_line), (0, 2));
        assert_eq!((entries[1].first_line, entries[1].last_line), (3, 3));
    }

    #[test]
    fn unterminated_quotes_stay_on_one_line() {
        assert_eq!(
            pairs("A=\"open\nB=2\n"),
            owned(&[("A", "\"open"), ("B", "2")])
        );
    }

    #[test]
    fn formats_values_minimally() {
        assert_eq!(format_value("abc-123"), "abc-123");
        assert_eq!(
            format_value("postgres://u:p@h:5432/db"),
            "postgres://u:p@h:5432/db"
        );
        assert_eq!(format_value("has space"), "'has space'");
        assert_eq!(format_value(""), "''");
        assert_eq!(format_value("it's"), "\"it's\"");
        assert_eq!(format_value("a\nb"), "\"a\\nb\"");
    }

    #[test]
    fn keeps_the_last_duplicate_in_first_position() {
        let result = to_pairs(parse("A=1\nB=2\nA=3\n"));
        let keys: Vec<&str> = result.iter().map(|(key, _)| key.as_str()).collect();
        assert_eq!(keys, ["A", "B"]);
        assert_eq!(result[0].1.as_str(), "3");
    }

    #[test]
    fn debug_never_shows_values() {
        let entries = parse("TOKEN=super-secret\n");
        assert!(!format!("{entries:?}").contains("super-secret"));
    }

    proptest! {
        #[test]
        fn formatted_entries_round_trip(
            key in "[A-Za-z_][A-Za-z0-9_]{0,20}",
            value in any::<String>(),
        ) {
            let text = format!("{}\n", format_entry(&key, &value).as_str());
            let entries = parse(&text);
            prop_assert_eq!(entries.len(), 1);
            prop_assert_eq!(&entries[0].key, &key);
            prop_assert_eq!(entries[0].value.as_str(), value.as_str());
        }

        #[test]
        fn rendered_files_round_trip(
            values in proptest::collection::btree_map("[A-Z_][A-Z0-9_]{0,8}", any::<String>(), 0..8),
        ) {
            let entries: Vec<(String, Zeroizing<String>)> = values
                .iter()
                .map(|(key, value)| (key.clone(), Zeroizing::new(value.clone())))
                .collect();
            let text = render(&["header"], &entries);
            let parsed = to_pairs(parse(&text));
            prop_assert_eq!(parsed, entries);
        }
    }
}
