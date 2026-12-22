//! Writes `.env` lines that [`crate::parser::parse`], and so dotenv, reads back unchanged.

use zeroize::Zeroizing;

use crate::parser::parse;

/// Characters that never need quotes, besides ASCII letters and digits.
const PLAIN_PUNCTUATION: &str = "_-./:@+,%=";

/// A value no `.env` line can hold.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error(
    "the value of {0} cannot be written to a .env file: it mixes quotes or backslashes with line \
     breaks or # in a way no .env file can hold"
)]
pub struct Unwritable(pub String);

/// `value` as it goes after `KEY=`, with quotes only when it needs them. `None` when the format
/// cannot hold it, for example all three kinds of quotes together with a line break.
pub fn format_value(value: &str) -> Option<Zeroizing<String>> {
    let is_plain = |c: char| c.is_ascii_alphanumeric() || PLAIN_PUNCTUATION.contains(c);
    if value.chars().all(is_plain) {
        return Some(Zeroizing::new(value.to_owned()));
    }
    let one_line = !value.contains(['\n', '\r']);
    let escaped = escape_newlines(value);
    // Most widely understood first: single quotes are literal everywhere, backticks are not
    // quotes at all for shells and Docker Compose.
    let quoted = |quote: char, inner: &str| {
        let mut text = Zeroizing::new(String::with_capacity(inner.len() + 6));
        text.push(quote);
        text.push_str(inner);
        text.push(quote);
        if inner.ends_with('\\') {
            // `\'` lets dotenv look for a later quote that closes the value. This comment has
            // one that does not, so it cannot run into the lines below.
            text.push_str(" #");
            text.push(quote);
            text.push('.');
        }
        text
    };
    let bare = !value.starts_with(['"', '\'', '`']);
    let mut candidates = Vec::new();
    if bare && value.ends_with('\\') {
        candidates.push(Zeroizing::new(value.to_owned()));
    }
    if one_line && !value.contains('\'') {
        candidates.push(quoted('\'', value));
    }
    if !value.contains('"') {
        candidates.push(quoted('"', &escaped));
    }
    if bare {
        candidates.push(Zeroizing::new(value.to_owned()));
    }
    for quote in ['\'', '`'] {
        if !value.contains(quote) {
            candidates.push(quoted(quote, value));
        }
    }
    // Quotes inside their own kind only work in some places, so these come last.
    candidates.push(quoted('"', &escaped));
    candidates.push(quoted('\'', value));
    candidates.push(quoted('`', value));
    candidates
        .into_iter()
        .find(|candidate| reads_back(candidate, value))
}

/// `KEY=value` with the value formatted by [`format_value`], without a newline.
pub fn format_entry(key: &str, value: &str) -> Result<Zeroizing<String>, Unwritable> {
    let value = format_value(value).ok_or_else(|| Unwritable(key.to_owned()))?;
    Ok(Zeroizing::new(format!("{key}={}", value.as_str())))
}

/// A whole file: optional header comment lines, then one line per entry.
pub fn render(
    header: &[&str],
    entries: &[(String, Zeroizing<String>)],
) -> Result<Zeroizing<String>, Unwritable> {
    let mut text = Zeroizing::new(String::new());
    for line in header {
        text.push_str("# ");
        text.push_str(line);
        text.push('\n');
    }
    for (key, value) in entries {
        text.push_str(&format_entry(key, value)?);
        text.push('\n');
    }
    Ok(text)
}

fn escape_newlines(value: &str) -> Zeroizing<String> {
    let mut escaped = Zeroizing::new(String::with_capacity(value.len() * 2));
    for c in value.chars() {
        match c {
            '\n' => escaped.push_str("\\n"),
            '\r' => escaped.push_str("\\r"),
            other => escaped.push(other),
        }
    }
    escaped
}

fn reads_back(text: &str, value: &str) -> bool {
    let line = Zeroizing::new(format!("A={text}"));
    let document = parse(&line);
    document.entries.len() == 1 && document.entries[0].value.as_str() == value
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn formatted(value: &str) -> Option<String> {
        format_value(value).map(|text| text.as_str().to_owned())
    }

    #[test]
    fn formats_values_minimally() {
        let cases = [
            ("abc-123", "abc-123"),
            ("postgres://u:p@h:5432/db", "postgres://u:p@h:5432/db"),
            ("has space", "'has space'"),
            // `docker --env-file` would take quotes for the value.
            ("", ""),
            ("abc#def", "'abc#def'"),
            ("it's", "\"it's\""),
            ("a\nb", "\"a\\nb\""),
            ("say \"hi\"", "'say \"hi\"'"),
            ("it's \"both\"", "it's \"both\""),
            ("it's \"both\" # x", "`it's \"both\" # x`"),
            ("C:\\new folder\n", "'C:\\new folder\n'"),
            ("C:\\a b\\", "C:\\a b\\"),
            ("a #\\", "'a #\\' #'."),
        ];
        for (value, text) in cases {
            assert_eq!(formatted(value).as_deref(), Some(text), "{value:?}");
        }
    }

    #[test]
    fn refuses_what_the_format_cannot_hold() {
        assert_eq!(formatted("'\"`\n#"), None);
        let error = format_entry("KEY", "'\"`\n#").unwrap_err();
        assert!(error.to_string().contains("KEY"));
        assert!(render(&[], &[("KEY".into(), "'\"`\n#".to_owned().into())]).is_err());
    }

    #[test]
    fn a_trailing_backslash_does_not_run_into_the_next_lines() {
        let entries = [
            ("A", "x #\\"),
            ("B", "y' # z"),
            ("C", "it's #\\"),
            ("D", "1"),
        ];
        let entries: Vec<(String, Zeroizing<String>)> = entries
            .iter()
            .map(|(key, value)| ((*key).to_owned(), Zeroizing::new((*value).to_owned())))
            .collect();
        let text = render(&["header"], &entries).unwrap();
        assert_eq!(parse(&text).into_pairs(), entries, "{}", text.as_str());
    }

    /// Strings made of the characters that matter to the format.
    const TRICKY: &str = "[ab n r'\"`#\\\\\n\r\t$=]{0,12}";

    proptest! {
        #[test]
        fn entries_round_trip(value in prop_oneof![any::<String>(), TRICKY]) {
            match format_entry("KEY", &value) {
                Ok(text) => {
                    let document = parse(&text);
                    prop_assert_eq!(document.entries.len(), 1);
                    prop_assert_eq!(document.entries[0].value.as_str(), value.as_str());
                }
                Err(_) => prop_assert!(value.contains(['"', '\\'])),
            }
        }

        #[test]
        fn rendered_files_round_trip(
            values in proptest::collection::btree_map(
                "[A-Z_][A-Z0-9_]{0,8}",
                prop_oneof![any::<String>(), TRICKY],
                0..8,
            ),
        ) {
            let entries: Vec<(String, Zeroizing<String>)> = values
                .into_iter()
                .filter(|(_, value)| format_value(value).is_some())
                .map(|(key, value)| (key, Zeroizing::new(value)))
                .collect();
            let text = render(&["header"], &entries).unwrap();
            prop_assert_eq!(parse(&text).into_pairs(), entries);
        }

        #[test]
        fn every_value_from_a_file_can_be_written(text in TRICKY) {
            for entry in parse(&format!("A={text}")).entries {
                let written = format_value(&entry.value);
                prop_assert!(written.is_some(), "{:?}", entry.value.as_str());
            }
        }
    }
}
