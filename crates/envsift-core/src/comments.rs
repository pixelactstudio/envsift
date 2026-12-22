//! Finds comments in source code, so that what is only mentioned there does not count.

use std::borrow::Cow;

/// How a language writes comments and strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Syntax {
    /// `//`, `/* */`, template strings and regular expressions: JavaScript. Close enough for Go.
    Slashes,
    /// `#` and triple-quoted strings: Python.
    Hash,
}

/// `text` with spaces in place of its comments. Offsets and lines stay the same.
pub(crate) fn blank_comments(text: &str, syntax: Syntax) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let mut clean = String::new();
    let mut copied = 0;
    // How many braces were open at each `${` that is still open in a template string.
    let mut templates: Vec<usize> = Vec::new();
    let mut depth = 0_usize;
    let mut at = 0;
    while at < bytes.len() {
        let comment = match syntax {
            Syntax::Slashes => slash_comment_end(text, at),
            Syntax::Hash => (bytes[at] == b'#').then(|| line_end(text, at)),
        };
        if let Some(end) = comment {
            clean.push_str(&text[copied..at]);
            for c in text[at..end].chars() {
                let blank = if c == '\n' { '\n' } else { ' ' };
                clean.extend(std::iter::repeat_n(blank, c.len_utf8()));
            }
            copied = end;
            at = end;
            continue;
        }
        let is_script = syntax == Syntax::Slashes;
        at = match bytes[at] {
            b'"' | b'\'' => string_end(bytes, at, syntax),
            b'`' if is_script => template_text(bytes, at + 1, depth, &mut templates),
            b'}' if templates.last() == Some(&depth) => {
                templates.pop();
                template_text(bytes, at + 1, depth, &mut templates)
            }
            b'/' if is_script => regex_end(text, at).unwrap_or(at + 1),
            b'{' => {
                depth += 1;
                at + 1
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                at + 1
            }
            _ => at + 1,
        };
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    clean.push_str(&text[copied..]);
    Cow::Owned(clean)
}

/// End of the `//` or `/* */` comment that starts at `index`, if one does.
pub(crate) fn slash_comment_end(text: &str, index: usize) -> Option<usize> {
    let bytes = text.as_bytes();
    if bytes.get(index) != Some(&b'/') {
        return None;
    }
    match bytes.get(index + 1) {
        Some(b'/') => Some(line_end(text, index)),
        Some(b'*') => {
            let close = text[index + 2..].find("*/");
            Some(close.map_or(text.len(), |at| index + at + 4))
        }
        _ => None,
    }
}

fn line_end(text: &str, from: usize) -> usize {
    text[from..].find('\n').map_or(text.len(), |at| from + at)
}

/// End of the string that starts at `open`. Without a closing quote it ends with its line.
fn string_end(bytes: &[u8], open: usize, syntax: Syntax) -> usize {
    let quote = bytes[open];
    let triple = [quote; 3];
    if syntax == Syntax::Hash && bytes[open..].starts_with(&triple) {
        let body = open + 3;
        let mut rest = bytes[body..].windows(3);
        let close = rest.position(|found| found == triple);
        return close.map_or(bytes.len(), |at| body + at + 3);
    }
    let mut at = open + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'\n' => return at,
            byte if byte == quote => return at + 1,
            _ => at += 1,
        }
    }
    bytes.len()
}

/// Skips the text of a template string from `at` to its end or into the next `${`.
fn template_text(bytes: &[u8], mut at: usize, depth: usize, templates: &mut Vec<usize>) -> usize {
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'`' => return at + 1,
            b'$' if bytes.get(at + 1) == Some(&b'{') => {
                templates.push(depth);
                return at + 2;
            }
            _ => at += 1,
        }
    }
    bytes.len()
}

/// End of the regular expression that starts at `open`, if one does: a `/` where a value can
/// start, with another one on the same line.
fn regex_end(text: &str, open: usize) -> Option<usize> {
    let before = text[..open].trim_end();
    let word = &before[before
        .trim_end_matches(|c: char| c.is_ascii_alphanumeric())
        .len()..];
    let is_value = before.is_empty()
        || before.ends_with(['(', ',', '=', ':', '[', '!', '&', '|', '?', '{', ';', '>'])
        || matches!(word, "return" | "typeof" | "case");
    if !is_value {
        return None;
    }
    let bytes = text.as_bytes();
    let mut in_class = false;
    let mut at = open + 1;
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 1,
            b'\n' => return None,
            b'[' => in_class = true,
            b']' => in_class = false,
            b'/' if !in_class => return Some(at + 1),
            _ => {}
        }
        at += 1;
    }
    None
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    #[test]
    fn blanks_script_comments_only() {
        let cases = [
            ("a // b\nc", "a     \nc"),
            ("a /* b\n* c */ d", "a     \n       d"),
            ("a /* open", "a        "),
            ("f('// a', \"/* b\") // c", "f('// a', \"/* b\")     "),
            (
                "`// ${a /* b */ + `// ${{ c }}`} //` // d",
                "`// ${a         + `// ${{ c }}`} //`     ",
            ),
            ("`\\` // a` // b", "`\\` // a`     "),
            ("x = /[/*]\"/ // a", "x = /[/*]\"/     "),
            ("return /\\/\\*/ // a", "return /\\/\\*/     "),
            ("a / b // c\n/ d", "a / b     \n/ d"),
            ("<p>Don't</p>\n// é", "<p>Don't</p>\n     "),
            ("https = 1", "https = 1"),
        ];
        for (text, clean) in cases {
            assert_eq!(blank_comments(text, Syntax::Slashes), clean, "{text}");
        }
    }

    #[test]
    fn blanks_python_comments_only() {
        let cases = [
            ("a = 1 # b\nc", "a = 1    \nc"),
            ("a = '#' # b", "a = '#'    "),
            ("\"\"\"# it's\n# b\"\"\" # c", "\"\"\"# it's\n# b\"\"\"    "),
            ("url = 'http://a' // 2", "url = 'http://a' // 2"),
        ];
        for (text, clean) in cases {
            assert_eq!(blank_comments(text, Syntax::Hash), clean, "{text}");
        }
    }

    proptest! {
        #[test]
        fn offsets_and_lines_stay(text in "[ab/*'\"`${}#\\\\é\n \\[\\]=]{0,40}") {
            for syntax in [Syntax::Slashes, Syntax::Hash] {
                let clean = blank_comments(&text, syntax);
                prop_assert_eq!(clean.len(), text.len());
                let breaks = clean.match_indices('\n').eq(text.match_indices('\n'));
                prop_assert!(breaks, "{:?}", clean);
            }
        }
    }
}
