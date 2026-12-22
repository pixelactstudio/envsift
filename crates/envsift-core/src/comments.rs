//! Finds comments in source code, so that what is only mentioned there does not count.

use std::borrow::Cow;

/// How a language writes comments and strings.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Syntax {
    /// `//`, `/* */`, template strings and regular expressions: JavaScript. Close enough for the
    /// other languages with `//`.
    Slashes,
    /// `#` anywhere, and triple-quoted strings: Python.
    Hash,
    /// `#` at the start of a word: shells, YAML, TOML, Dockerfiles, Ruby.
    Words,
}

/// `text` with spaces in place of its comments. Offsets and lines stay the same.
pub(crate) fn blank_comments(text: &str, syntax: Syntax) -> Cow<'_, str> {
    blank(text, syntax, false)
}

/// The same, with spaces also in place of what is inside strings, template strings and regular
/// expressions. What is left are the brackets and words that count.
pub(crate) fn blank_literals(text: &str, syntax: Syntax) -> Cow<'_, str> {
    blank(text, syntax, true)
}

fn blank(text: &str, syntax: Syntax, literals: bool) -> Cow<'_, str> {
    let bytes = text.as_bytes();
    let is_script = syntax == Syntax::Slashes;
    let mut clean = String::new();
    let mut copied = 0;
    // How many braces were open at each `${` that is still open in a template string.
    let mut templates: Vec<usize> = Vec::new();
    let mut depth = 0_usize;
    let mut at = 0;
    while at < bytes.len() {
        let start = at;
        // What to blank, and whether that is a comment.
        let (from, to, is_comment) = if let Some(end) = comment_end(text, at, syntax) {
            at = end;
            (start, end, true)
        } else {
            match bytes[at] {
                quote @ (b'"' | b'\'') => {
                    at = string_end(bytes, at, syntax);
                    let is_closed = at > start + 1 && bytes[at - 1] == quote;
                    (start + 1, at - usize::from(is_closed), false)
                }
                b'`' if is_script => {
                    let end = template_end(bytes, start + 1);
                    at = open_template(bytes, end, depth, &mut templates);
                    (start + 1, end, false)
                }
                b'}' if templates.last() == Some(&depth) => {
                    templates.pop();
                    let end = template_end(bytes, start + 1);
                    at = open_template(bytes, end, depth, &mut templates);
                    (start + 1, end, false)
                }
                b'/' if is_script => {
                    let end = regex_end(text, at);
                    at = end.unwrap_or(at + 1);
                    (start, end.unwrap_or(start), false)
                }
                byte => {
                    match byte {
                        b'{' => depth += 1,
                        b'}' => depth = depth.saturating_sub(1),
                        _ => {}
                    }
                    at += 1;
                    continue;
                }
            }
        };
        if (is_comment || literals) && from < to {
            clean.push_str(&text[copied..from]);
            for c in text[from..to].chars() {
                let blank = if c == '\n' { '\n' } else { ' ' };
                clean.extend(std::iter::repeat_n(blank, c.len_utf8()));
            }
            copied = to;
        }
    }
    if copied == 0 {
        return Cow::Borrowed(text);
    }
    clean.push_str(&text[copied..]);
    Cow::Owned(clean)
}

/// End of the comment that starts at `at`, if one does.
fn comment_end(text: &str, at: usize, syntax: Syntax) -> Option<usize> {
    let bytes = text.as_bytes();
    match (syntax, bytes[at], bytes.get(at + 1)) {
        (Syntax::Slashes, b'/', Some(b'/')) | (Syntax::Hash, b'#', _) => Some(line_end(text, at)),
        (Syntax::Slashes, b'/', Some(b'*')) => {
            let close = text[at + 2..].find("*/");
            Some(close.map_or(text.len(), |found| at + found + 4))
        }
        (Syntax::Words, b'#', _) => {
            let is_word = at == 0 || bytes[at - 1].is_ascii_whitespace() || bytes[at - 1] == b';';
            is_word.then(|| line_end(text, at))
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

/// Where the text of a template string ends that goes on at `at`: at its closing quote or at the
/// next `${`.
fn template_end(bytes: &[u8], mut at: usize) -> usize {
    while at < bytes.len() {
        match bytes[at] {
            b'\\' => at += 2,
            b'`' => return at,
            b'$' if bytes.get(at + 1) == Some(&b'{') => return at,
            _ => at += 1,
        }
    }
    bytes.len()
}

/// Steps over what [`template_end`] found, and remembers a `${`.
fn open_template(bytes: &[u8], end: usize, depth: usize, templates: &mut Vec<usize>) -> usize {
    match bytes.get(end) {
        Some(b'$') => {
            templates.push(depth);
            end + 2
        }
        Some(_) => end + 1,
        None => end,
    }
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

    #[test]
    fn a_hash_inside_a_word_is_no_comment() {
        let cases = [
            ("a#b # c", "a#b    "),
            ("echo ${#A} $# '# b' # c", "echo ${#A} $# '# b'    "),
            ("# a\nb: c", "   \nb: c"),
        ];
        for (text, clean) in cases {
            assert_eq!(blank_comments(text, Syntax::Words), clean, "{text}");
        }
    }

    #[test]
    fn blanks_what_is_inside_literals() {
        let cases = [
            ("f({ '}': /[{]/ }) // )", "f({ ' ':       })     "),
            ("`a}${b({})}c{` + \"é\"", "`  ${b({})}  ` + \"  \""),
            ("'open {\n}", "'      \n}"),
            ("[`${a}: ${b}`]", "[`${a}  ${b}`]"),
        ];
        for (text, clean) in cases {
            assert_eq!(blank_literals(text, Syntax::Slashes), clean, "{text}");
        }
    }

    proptest! {
        #[test]
        fn offsets_and_lines_stay(text in "[ab/*'\"`${}#\\\\é\n \\[\\]=]{0,40}") {
            let mut all = vec![blank_literals(&text, Syntax::Slashes)];
            for syntax in [Syntax::Slashes, Syntax::Hash, Syntax::Words] {
                all.push(blank_comments(&text, syntax));
            }
            for clean in all {
                prop_assert_eq!(clean.len(), text.len());
                let breaks = clean.match_indices('\n').eq(text.match_indices('\n'));
                prop_assert!(breaks, "{:?}", clean);
            }
        }
    }
}
