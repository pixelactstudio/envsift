//! Keys and certificates over several lines that nothing quotes: `-----BEGIN CERTIFICATE-----`
//! and the lines below it.
//!
//! Tools read only the first line, and take a last line such as `dGFpbA==` for a variable. All of
//! it is the key all the same: no line is a name, and every line has to stay hidden. The shared
//! cases are in `fixtures/env/key-blocks`.

use std::sync::LazyLock;

use regex::Regex;

use crate::schema::constant_regex;
use crate::scrub::is_generated;

static BEGIN: LazyLock<Regex> = LazyLock::new(|| marker("BEGIN"));
static END: LazyLock<Regex> = LazyLock::new(|| marker("END"));

/// Lines above the text of a key that say something about it.
static HEADER: LazyLock<Regex> = LazyLock::new(|| {
    constant_regex("^(?:Charset|Comment|DEK-Info|Hash|MessageID|Proc-Type|Subject|Version):")
});

/// No name without `_`, `-` or `.` is this long, and lines of a key are longer.
const LONGEST_WORD: usize = 40;

/// Generated text of this length is no name, whatever stands behind it.
const MIN_GENERATED: usize = 32;

/// And neither is any text that is longer than this.
const LONGEST_NAME: usize = 100;

/// `-----BEGIN RSA PRIVATE KEY-----`, or `---- BEGIN SSH2 PUBLIC KEY ----` from other SSH tools.
/// Only what stands above keys and certificates, because people also write headings such as
/// `-----BEGIN DATABASE KEYS-----`.
fn marker(word: &str) -> Regex {
    constant_regex(&format!(
        "(?:-----{word} |---- {word} SSH2 )(?:KEY|(?:[A-Z0-9]+ )*(?:PRIVATE KEY|PUBLIC KEY|\
         CERTIFICATE|(?:DH|DSA|EC) PARAMETERS|CRL|PKCS7|CMS|PGP MESSAGE|SIGNATURE|\
         ENCRYPTED FILE)(?: BLOCK| REQUEST)?) ?-"
    ))
}

/// A block that goes on below the line where it begins, as positions in the text.
pub(super) struct Block {
    /// Where the BEGIN marker is.
    pub start: usize,
    /// Where the key ends. Only a comment can follow on that line.
    pub stop: usize,
    /// Where the last line ends.
    pub end: usize,
}

/// The block that begins in `text[start..end]`, which are whole lines, and does not end there.
pub(super) fn find(text: &str, start: usize, end: usize) -> Option<Block> {
    let first = &text[start..end];
    let begin = BEGIN.find_iter(first).last()?;
    if END.is_match(&first[begin.end()..]) {
        return None;
    }
    let below = text.get(end + 1..)?.split('\n');
    let count = lines_below(below.clone());
    if count == 0 {
        return None;
    }
    let end = end + below.take(count).map(|line| line.len() + 1).sum::<usize>();
    let last_start = text[..end].rfind('\n').map_or(0, |at| at + 1);
    let last = &text[last_start..end];
    let closed = END.find(last).map_or(last.len(), |found| found.end());
    let comment = last[closed..].find('#');
    let value = &last[..comment.map_or(last.len(), |at| closed + at)];
    Some(Block {
        start: start + begin.start(),
        stop: last_start + value.trim_end().len(),
        end,
    })
}

/// Whether `name=value` is a line of a key and not a variable: nobody types such a name. Shorter
/// ones only count when the value is nothing but padding.
pub(super) fn is_key_line(name: &str, value: &str) -> bool {
    let has = |test: fn(&u8) -> bool| name.as_bytes().iter().any(test);
    let has_lowercase = has(u8::is_ascii_lowercase);
    let is_mixed = has_lowercase && has(u8::is_ascii_uppercase) && has(u8::is_ascii_digit);
    let is_long = name.len() >= MIN_GENERATED && is_mixed && is_generated(name);
    if name.len() > LONGEST_NAME || is_long {
        return true;
    }
    let value = value.trim_end();
    if !matches!(value, "" | "=") || has(u8::is_ascii_punctuation) {
        return false;
    }
    let is_padded = value == "=" && (name.len() + 2) % 4 == 0;
    name.len() >= LONGEST_WORD || (has_lowercase && (is_padded || is_generated(name)))
}

/// The lines between the markers when `value` is a key or a certificate, also when it is on one
/// line with `\n` written out.
pub(crate) fn body(value: &str) -> Option<impl Iterator<Item = &str>> {
    let begin = BEGIN.find(value)?;
    let is_key = bare(&value[..begin.start()]).is_empty();
    is_key.then(|| {
        value
            .lines()
            .flat_map(|line| line.split("\\n"))
            .map(bare)
            .filter(|line| !line.starts_with("--"))
    })
}

/// How many of the lines below a BEGIN marker belong to its block.
fn lines_below<'a>(mut lines: impl Iterator<Item = &'a str> + Clone) -> usize {
    let mut count = 0;
    while let Some(length) = length_to_end(lines.clone()) {
        count += length;
        lines.nth(length - 1);
        // The next certificate of a chain, or the key below its parameters.
        let next = lines.next();
        if !next.is_some_and(|line| line.trim_start().starts_with('-') && BEGIN.is_match(line)) {
            return count;
        }
        count += 1;
    }
    count + length_without_end(lines)
}

/// How many lines there are up to the END line, whatever they look like. `None` when there is no
/// END line, or when something else begins before it.
fn length_to_end<'a>(lines: impl Iterator<Item = &'a str>) -> Option<usize> {
    for (index, line) in lines.enumerate() {
        match (closes(line), BEGIN.is_match(line)) {
            (true, false) => return Some(index + 1),
            (false, true) => return None,
            // With a lost line break, one block ends and the next one begins on the same line.
            _ => {}
        }
    }
    None
}

/// Whether this is the END line, also with the last key text in front. `FOOTER="-----END ..."`
/// is another variable.
fn closes(line: &str) -> bool {
    END.find(line).is_some_and(|end| {
        let before = bare(&line[..end.start()]);
        before.is_empty() || (is_base64(before) && !is_empty_assignment(before))
    })
}

/// How many lines can still be the key when it has no END line. All lines of a key have the same
/// length, except for the last one.
fn length_without_end<'a>(lines: impl Iterator<Item = &'a str>) -> usize {
    let mut count = 0;
    let mut width = 0;
    for (index, line) in lines.enumerate() {
        let text = bare(line);
        if text.is_empty() {
            continue;
        }
        if !HEADER.is_match(text) {
            // `PORT=` right below the marker is a variable. Below key text it can be its end.
            if !is_base64(text) || (width == 0 && is_empty_assignment(text)) {
                break;
            }
            if text.ends_with('=') || text.len() < width {
                return index + 1;
            }
            width = text.len();
        }
        count = index + 1;
    }
    count
}

fn is_base64(text: &str) -> bool {
    let digits = text.trim_end_matches('=');
    let mut bytes = digits.bytes();
    text.len() - digits.len() <= 2
        && bytes.all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
}

/// Whether base64 text reads like `NAME=`. Nobody writes `NAME==`.
fn is_empty_assignment(text: &str) -> bool {
    text.ends_with('=') && !text.ends_with("==") && text.len() < LONGEST_WORD
}

/// A line of a key without what people put around it: spaces, `#`, quotes and a written `\n`.
fn bare(line: &str) -> &str {
    let is_around = |c: char| c.is_whitespace() || matches!(c, '#' | '"' | '\'' | '`' | '\\' | ',');
    let text = line.trim_matches(is_around);
    text.strip_suffix("\\n").unwrap_or(text)
}
