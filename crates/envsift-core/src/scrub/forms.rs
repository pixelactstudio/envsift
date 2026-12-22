//! The ways a value can show up in output: as it is, encoded, escaped, or inside something else
//! that was encoded.

use std::fmt::Write as _;

use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};

/// Length of the pieces of a long generated value that are looked for on their own.
const FRAGMENT_LEN: usize = 12;
/// Generated values of at least this length are also found when only a part is printed.
const MIN_FRAGMENTED_LEN: usize = 24;

/// Forms that stand for the whole value: the value itself, base64 (standard and URL-safe, padded
/// and unpadded), hex, percent-encoding, JSON, HTML, shell, YAML and SQL escaping, and the value
/// backwards.
/// Duplicates are removed; the raw value comes first. Forms that differ only in letter case are
/// listed once, because the scrubber ignores case.
pub fn encoded_forms(value: &str) -> Vec<String> {
    let bytes = value.as_bytes();
    let json = json_escape(value);
    let html = html_escape(value, "&quot;", "&#x27;");
    // `docker compose config` writes YAML in which a `$` is two.
    let compose = value.replace('$', "$$");
    let candidates = [
        value.to_owned(),
        STANDARD.encode(bytes),
        STANDARD_NO_PAD.encode(bytes),
        URL_SAFE.encode(bytes),
        URL_SAFE_NO_PAD.encode(bytes),
        hex(bytes),
        // RFC 3986, then JavaScript's encodeURIComponent and encodeURI, then HTML forms.
        percent_encode(bytes, b"-._~"),
        percent_encode(bytes, b"-._~!'()*"),
        percent_encode(bytes, b"-._~!'()*;/?:@&=+$,#"),
        percent_encode(bytes, b"-._*").replace("%20", "+"),
        // JSON inside JSON, with escaped slashes (PHP), and safe for HTML (Go).
        json_escape(&json),
        json.replace('/', "\\/"),
        json.replace('&', "\\u0026")
            .replace('<', "\\u003c")
            .replace('>', "\\u003e"),
        json,
        html.replace('/', "&#x2f;")
            .replace('=', "&#x3d;")
            .replace('`', "&#x60;"),
        html,
        html_escape(value, "&quot;", "&#39;"),
        html_escape(value, "&#34;", "&#39;"),
        html_escape(value, "\"", "'"),
        // `export -p`, quoted words and `printf %q`.
        escape_with_backslash(value, |c| matches!(c, '\\' | '"' | '$' | '`')),
        value.replace('\'', "'\\''"),
        // YAML and SQL.
        value.replace('\'', "''"),
        compose.replace('\'', "''"),
        json_escape(&compose),
        compose,
        escape_with_backslash(value, |c| !c.is_alphanumeric() && !"_@%+=:./-".contains(c)),
        value.chars().rev().collect(),
    ];
    let mut forms: Vec<String> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if !candidate.is_empty() && !forms.contains(&candidate) {
            forms.push(candidate);
        }
    }
    forms
}

/// What base64 of a longer text contains when `value` is somewhere inside it, for example a
/// login header with `user:password` or an encoded copy of a whole file. Base64 works on groups
/// of three bytes, so there is one form per position in the group, without the characters that
/// also depend on the bytes around the value.
pub fn embedded_forms(value: &str) -> Vec<String> {
    let mut forms = Vec::with_capacity(6);
    for (offset, foreign) in [(0, 0), (1, 2), (2, 3)] {
        let mut bytes = vec![0_u8; offset];
        bytes.extend_from_slice(value.as_bytes());
        let encoded = STANDARD_NO_PAD.encode(&bytes);
        let whole = bytes.len() * 8 / 6;
        let Some(inner) = encoded.get(foreign..whole) else {
            continue;
        };
        if inner.contains(['+', '/']) {
            forms.push(inner.replace('+', "-").replace('/', "_"));
        }
        forms.push(inner.to_owned());
    }
    forms
}

/// Pieces of the long generated tokens in `value`, so printing one half of a key hides it too.
/// Any printed part of at least 23 characters contains one whole piece.
pub fn fragments(value: &str) -> Vec<&str> {
    let mut pieces = Vec::new();
    for token in tokens(value) {
        // The first parts of every JSON Web Token look the same and hold no secret.
        if token.len() < MIN_FRAGMENTED_LEN || token.starts_with("eyJ") || !is_generated(token) {
            continue;
        }
        let last = token.len() - FRAGMENT_LEN;
        let starts = (0..last).step_by(FRAGMENT_LEN).chain([last]);
        pieces.extend(starts.map(|start| &token[start..start + FRAGMENT_LEN]));
    }
    pieces
}

/// The runs of letters, digits, `_` and `-` in `text` (ASCII only).
pub fn tokens(text: &str) -> impl Iterator<Item = &str> {
    text.split(|c: char| !c.is_ascii_alphanumeric() && c != '_' && c != '-')
        .filter(|token| !token.is_empty())
}

/// Whether a token looks generated rather than written by a person: long, and switching between
/// letters and digits (or lower and upper case) all the time. Names such as
/// `gpt-4o-mini-2024-07-18` or `x86_64-unknown-linux-gnu` do not.
pub fn is_generated(token: &str) -> bool {
    if token.len() < 16 || is_uuid(token) {
        return false;
    }
    let pairs = || token.as_bytes().windows(2);
    let switches = pairs()
        .filter(|pair| {
            (pair[0].is_ascii_digit() && pair[1].is_ascii_alphabetic())
                || (pair[0].is_ascii_alphabetic() && pair[1].is_ascii_digit())
        })
        .count();
    let humps = pairs()
        .filter(|pair| pair[0].is_ascii_lowercase() && pair[1].is_ascii_uppercase())
        .count();
    switches >= 3 || (token.len() >= 24 && humps * 5 >= token.len())
}

/// Whether `text` is a UUID. They name tenants and projects more often than they are secret.
pub fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.bytes().enumerate().all(|(index, byte)| {
            if matches!(index, 8 | 13 | 18 | 23) {
                byte == b'-'
            } else {
                byte.is_ascii_hexdigit()
            }
        })
}

fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        let _ = write!(text, "{byte:02x}");
    }
    text
}

/// Percent-encodes everything except letters, digits and the characters in `keep`.
fn percent_encode(bytes: &[u8], keep: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 3);
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || keep.contains(&byte) {
            text.push(char::from(byte));
        } else {
            let _ = write!(text, "%{byte:02X}");
        }
    }
    text
}

/// The value as it appears inside a JSON string, without the quotes.
fn json_escape(value: &str) -> String {
    let quoted = serde_json::to_string(value).unwrap_or_default();
    quoted
        .strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .unwrap_or_default()
        .to_owned()
}

fn html_escape(value: &str, quote: &str, apostrophe: &str) -> String {
    value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', quote)
        .replace('\'', apostrophe)
}

fn escape_with_backslash(value: &str, special: impl Fn(char) -> bool) -> String {
    let mut text = String::with_capacity(value.len() + 8);
    for c in value.chars() {
        if special(c) {
            text.push('\\');
        }
        text.push(c);
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_every_encoding_once() {
        let value = "p@ss w/rd+\"q\"&<'$";
        let forms = encoded_forms(value);
        assert_eq!(forms[0], value);
        for expected in [
            STANDARD.encode(value).as_str(),
            URL_SAFE_NO_PAD.encode(value).as_str(),
            "704073732077",
            "p%40ss%20w%2Frd%2B%22q%22%26%3C%27%24",
            "p%40ss%20w%2Frd%2B%22q%22%26%3C'%24",
            "p@ss%20w/rd+%22q%22&%3C'$",
            "p%40ss+w%2Frd%2B%22q%22%26%3C%27%24",
            "p@ss w/rd+\\\"q\\\"&<'$",
            "p@ss w/rd+\\\\\\\"q\\\\\\\"&<'$",
            "p@ss w\\/rd+\\\"q\\\"&<'$",
            "p@ss w/rd+\\\"q\\\"\\u0026\\u003c'$",
            "p@ss w/rd+&quot;q&quot;&amp;&lt;&#x27;$",
            "p@ss w/rd+&#34;q&#34;&amp;&lt;&#39;$",
            "p@ss w/rd+\\\"q\\\"&<'\\$",
            "p@ss w/rd+\"q\"&<'\\''$",
            "p@ss w/rd+\"q\"&<''$",
            "p@ss w/rd+\"q\"&<''$$",
            "p@ss w/rd+\"q\"&<'$$",
            "p@ss w/rd+\\\"q\\\"&<'$$",
            "p@ss\\ w/rd+\\\"q\\\"\\&\\<\\'\\$",
            "$'<&\"q\"+dr/w ss@p",
        ] {
            let found = forms.iter().any(|form| form.starts_with(expected));
            assert!(found, "{expected} is not in {forms:?}");
        }
        let plain = encoded_forms("abc123abc");
        assert_eq!(plain.iter().filter(|form| *form == "abc123abc").count(), 1);
    }

    #[test]
    fn finds_a_value_inside_longer_base64() {
        for value in ["hunter2hunter2", "s3cret", "p+/?>~~~~~"] {
            let forms = embedded_forms(value);
            for before in ["", "u", "us", "use", "user:", "a longer text "] {
                for after in ["", "x", "xy", "xyz\n"] {
                    let text = format!("{before}{value}{after}");
                    for encoded in [STANDARD.encode(&text), URL_SAFE.encode(&text)] {
                        let found = forms.iter().any(|form| encoded.contains(form.as_str()));
                        assert!(found, "{encoded} hides {text}");
                    }
                }
            }
        }
    }

    #[test]
    fn tells_generated_tokens_from_names() {
        for generated in [
            "a1B2c3D4e5F6g7H8i9J0",
            "0f8e7d6c5b4a39281706f5e4d3c2b1a0",
            "AbCdEfGhIjKlMnOpQrStUvWxYz",
        ] {
            assert!(is_generated(generated), "{generated}");
        }
        for written in [
            "development",
            "gpt-4o-mini-2024-07-18",
            "claude-sonnet-4-20250514",
            "x86_64-unknown-linux-gnu",
            "nextPublicSomeFeatureFlagName",
            "550e8400-e29b-41d4-a716-446655440000",
            "my-bucket-production-2024",
        ] {
            assert!(!is_generated(written), "{written}");
        }
    }

    #[test]
    fn cuts_long_tokens_into_pieces() {
        let made_up = ["a1b2c3d4e5f6", "g7h8i9j0k1l2", "m3n4"];
        let token = made_up.concat();
        assert_eq!(fragments(&token), [made_up[0], made_up[1], &token[16..]]);
        let nothing = Vec::<&str>::new();
        assert_eq!(fragments(&token[..18]), nothing);
        assert_eq!(fragments("correct-horse-battery-staple-and-more"), nothing);
    }
}
