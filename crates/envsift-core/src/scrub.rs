//! Streaming scrubber: replaces secret values in output with `[NAME]`.
//!
//! A [`Scrubber`] is built from `(name, value)` pairs. Every value of at least
//! [`MIN_SECRET_LEN`] bytes is searched in its raw form and in the encodings a program is likely
//! to print it in: base64 (standard and URL-safe, padded and unpadded), hex (lower and upper
//! case), percent-encoding and JSON string escaping. Each match becomes `[NAME]`.
//!
//! [`ScrubStream`] works on arbitrary chunks of bytes, for example the reads from a child
//! process pipe. It holds back at most the length of the longest pattern minus one byte, so a
//! value split across two chunks is still replaced, and [`ScrubStream::finish`] flushes the rest
//! at the end of the stream. Matching is leftmost-longest (Aho-Corasick), so streaming output is
//! identical to scrubbing the whole input at once.
//!
//! This module is pure: no I/O, no allocation beyond the output and the held-back bytes.

use std::collections::HashSet;
use std::fmt::Write as _;

use aho_corasick::{AhoCorasick, MatchKind};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, STANDARD_NO_PAD, URL_SAFE, URL_SAFE_NO_PAD};

/// Values shorter than this many bytes are not scrubbed: they match too much ordinary text.
pub const MIN_SECRET_LEN: usize = 6;

/// Errors from [`Scrubber::new`].
#[derive(Debug, thiserror::Error)]
pub enum ScrubError {
    /// The patterns did not fit in the automaton.
    #[error("could not build the scrubber: {0}")]
    Build(#[from] aho_corasick::BuildError),
}

/// Replaces secret values and their encodings with `[NAME]`.
#[derive(Debug, Clone)]
pub struct Scrubber {
    automaton: Option<AhoCorasick>,
    /// Replacement for each pattern, by pattern index.
    replacements: Vec<Vec<u8>>,
    /// Names of the variables that have at least one pattern, in input order.
    names: Vec<String>,
    /// Length of the longest pattern in bytes.
    longest: usize,
}

impl Scrubber {
    /// Builds a scrubber from `(name, value)` pairs.
    ///
    /// Values shorter than [`MIN_SECRET_LEN`] bytes are skipped. When two pairs produce the same
    /// pattern, the first pair's name is used.
    pub fn new<I, N, V>(pairs: I) -> Result<Self, ScrubError>
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        let mut patterns: Vec<Vec<u8>> = Vec::new();
        let mut replacements: Vec<Vec<u8>> = Vec::new();
        let mut names: Vec<String> = Vec::new();
        let mut seen: HashSet<Vec<u8>> = HashSet::new();
        for (name, value) in pairs {
            let (name, value) = (name.as_ref(), value.as_ref());
            if value.len() < MIN_SECRET_LEN {
                continue;
            }
            let replacement = format!("[{name}]").into_bytes();
            let mut added = false;
            for form in encoded_forms(value) {
                let form = form.into_bytes();
                if seen.insert(form.clone()) {
                    patterns.push(form);
                    replacements.push(replacement.clone());
                    added = true;
                }
            }
            if added && !names.iter().any(|known| known == name) {
                names.push(name.to_owned());
            }
        }
        let longest = patterns.iter().map(Vec::len).max().unwrap_or(0);
        let automaton = if patterns.is_empty() {
            None
        } else {
            Some(
                AhoCorasick::builder()
                    .match_kind(MatchKind::LeftmostLongest)
                    .build(&patterns)?,
            )
        };
        Ok(Self {
            automaton,
            replacements,
            names,
            longest,
        })
    }

    /// A scrubber that changes nothing.
    pub fn empty() -> Self {
        Self {
            automaton: None,
            replacements: Vec::new(),
            names: Vec::new(),
            longest: 0,
        }
    }

    /// Whether there is nothing to replace.
    pub fn is_empty(&self) -> bool {
        self.automaton.is_none()
    }

    /// Names of the variables this scrubber hides.
    pub fn names(&self) -> &[String] {
        &self.names
    }

    /// Length of the longest pattern in bytes.
    pub fn longest_pattern(&self) -> usize {
        self.longest
    }

    /// Starts a stream.
    pub fn stream(&self) -> ScrubStream<'_> {
        ScrubStream {
            scrubber: self,
            pending: Vec::new(),
        }
    }

    /// Scrubs a complete input.
    pub fn scrub(&self, input: &[u8]) -> Vec<u8> {
        let mut stream = self.stream();
        let mut output = Vec::with_capacity(input.len());
        stream.push(input, &mut output);
        stream.finish(&mut output);
        output
    }

    /// Scrubs a complete string.
    pub fn scrub_str(&self, input: &str) -> String {
        String::from_utf8_lossy(&self.scrub(input.as_bytes())).into_owned()
    }
}

/// Scrubs a stream chunk by chunk. Create one with [`Scrubber::stream`].
#[derive(Debug)]
pub struct ScrubStream<'a> {
    scrubber: &'a Scrubber,
    /// Bytes that may still be the start of a pattern.
    pending: Vec<u8>,
}

impl ScrubStream<'_> {
    /// Scrubs `chunk` and appends everything that is safe to emit to `output`.
    ///
    /// At most `longest pattern - 1` bytes stay held back until the next call or
    /// [`ScrubStream::finish`].
    pub fn push(&mut self, chunk: &[u8], output: &mut Vec<u8>) {
        let Some(automaton) = &self.scrubber.automaton else {
            output.extend_from_slice(chunk);
            return;
        };
        self.pending.extend_from_slice(chunk);
        let longest = self.scrubber.longest;
        let available = self.pending.len();
        let mut done = 0;
        for found in automaton.find_iter(&self.pending[..]) {
            // A pattern starting here might still grow into a longer one, and a match that
            // starts earlier could still be hidden past the end: wait for more bytes.
            if found.start() + longest > available {
                break;
            }
            output.extend_from_slice(&self.pending[done..found.start()]);
            output.extend_from_slice(&self.scrubber.replacements[found.pattern().as_usize()]);
            done = found.end();
        }
        // No pattern can start before this point any more.
        let safe = available.saturating_sub(longest - 1).max(done);
        output.extend_from_slice(&self.pending[done..safe]);
        self.pending.drain(..safe);
    }

    /// Number of bytes held back.
    pub fn held_back(&self) -> usize {
        self.pending.len()
    }

    /// Scrubs and emits the held-back bytes at the end of the stream.
    pub fn finish(mut self, output: &mut Vec<u8>) {
        let pending = std::mem::take(&mut self.pending);
        let Some(automaton) = &self.scrubber.automaton else {
            output.extend_from_slice(&pending);
            return;
        };
        let mut done = 0;
        for found in automaton.find_iter(&pending[..]) {
            output.extend_from_slice(&pending[done..found.start()]);
            output.extend_from_slice(&self.scrubber.replacements[found.pattern().as_usize()]);
            done = found.end();
        }
        output.extend_from_slice(&pending[done..]);
    }
}

/// The forms of `value` the scrubber looks for: the value itself, base64 (standard and
/// URL-safe, padded and unpadded), hex (lower and upper case), percent-encoded (upper and lower
/// case hex digits) and JSON-escaped. Duplicates are removed; the raw value comes first.
pub fn encoded_forms(value: &str) -> Vec<String> {
    let bytes = value.as_bytes();
    let candidates = [
        value.to_owned(),
        STANDARD.encode(bytes),
        STANDARD_NO_PAD.encode(bytes),
        URL_SAFE.encode(bytes),
        URL_SAFE_NO_PAD.encode(bytes),
        hex(bytes, false),
        hex(bytes, true),
        percent_encode(bytes, true),
        percent_encode(bytes, false),
        json_escape(value),
    ];
    let mut forms: Vec<String> = Vec::with_capacity(candidates.len());
    for candidate in candidates {
        if !candidate.is_empty() && !forms.contains(&candidate) {
            forms.push(candidate);
        }
    }
    forms
}

fn hex(bytes: &[u8], upper: bool) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        if upper {
            let _ = write!(text, "{byte:02X}");
        } else {
            let _ = write!(text, "{byte:02x}");
        }
    }
    text
}

/// Percent-encodes everything except unreserved characters (RFC 3986).
fn percent_encode(bytes: &[u8], upper: bool) -> String {
    let mut text = String::with_capacity(bytes.len() * 3);
    for &byte in bytes {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            text.push(char::from(byte));
        } else if upper {
            let _ = write!(text, "%{byte:02X}");
        } else {
            let _ = write!(text, "%{byte:02x}");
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

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn scrubber(pairs: &[(&str, &str)]) -> Scrubber {
        Scrubber::new(pairs.iter().copied()).unwrap()
    }

    /// Scrubs `input` in chunks of the given sizes (cycled).
    fn scrub_chunked(scrubber: &Scrubber, input: &[u8], sizes: &[usize]) -> Vec<u8> {
        let mut stream = scrubber.stream();
        let mut output = Vec::new();
        let mut offset = 0;
        let mut index = 0;
        while offset < input.len() {
            let size = sizes.get(index % sizes.len().max(1)).copied().unwrap_or(1);
            let end = (offset + size.max(1)).min(input.len());
            stream.push(&input[offset..end], &mut output);
            assert!(stream.held_back() < scrubber.longest_pattern().max(1));
            offset = end;
            index += 1;
        }
        stream.finish(&mut output);
        output
    }

    #[test]
    fn replaces_raw_values() {
        let value = ["abc123", "def456"].concat();
        let scrubber = scrubber(&[("API_TOKEN", value.as_str())]);
        let out = scrubber.scrub_str(&format!("token={value}; again {value}"));
        assert_eq!(out, "token=[API_TOKEN]; again [API_TOKEN]");
        assert_eq!(scrubber.names(), ["API_TOKEN"]);
    }

    #[test]
    fn replaces_encoded_forms() {
        let value = "p@ss w/rd+\"q\"";
        let scrubber = scrubber(&[("DB_PASSWORD", value)]);
        for form in encoded_forms(value) {
            let out = scrubber.scrub_str(&format!("<{form}>"));
            assert_eq!(out, "<[DB_PASSWORD]>", "form {form}");
        }
        let forms = encoded_forms(value);
        assert!(forms.contains(&"p%40ss%20w%2Frd%2B%22q%22".to_owned()));
        assert!(forms.contains(&"p@ss w/rd+\\\"q\\\"".to_owned()));
        assert!(forms.contains(&STANDARD.encode(value)));
        assert!(forms.contains(&hex(value.as_bytes(), true)));
    }

    #[test]
    fn skips_short_values_and_empty_input() {
        let scrubber = scrubber(&[("PORT", "3000"), ("NAME", "")]);
        assert!(scrubber.is_empty());
        assert_eq!(scrubber.scrub_str("port 3000"), "port 3000");
        assert_eq!(Scrubber::empty().scrub(b""), b"");
    }

    #[test]
    fn prefers_the_longest_match() {
        let scrubber = scrubber(&[("SHORT", "secret"), ("LONG", "secret-and-more")]);
        assert_eq!(
            scrubber.scrub_str("x secret-and-more secret y"),
            "x [LONG] [SHORT] y"
        );
    }

    #[test]
    fn first_name_wins_for_shared_values() {
        let scrubber = scrubber(&[("FIRST", "shared-value"), ("SECOND", "shared-value")]);
        assert_eq!(scrubber.scrub_str("shared-value"), "[FIRST]");
        assert_eq!(scrubber.names(), ["FIRST"]);
    }

    #[test]
    fn handles_values_split_across_chunks() {
        let value = ["01234567", "89abcdef"].concat();
        let scrubber = scrubber(&[("KEY", value.as_str())]);
        let input = format!("before {value} after").into_bytes();
        for size in 1..input.len() {
            let out = scrub_chunked(&scrubber, &input, &[size]);
            assert_eq!(out, b"before [KEY] after", "chunk size {size}");
        }
    }

    #[test]
    fn holds_back_less_than_the_longest_pattern() {
        let scrubber = scrubber(&[("KEY", "abcdefgh")]);
        let mut stream = scrubber.stream();
        let mut output = Vec::new();
        stream.push(b"plain text with no secret at all", &mut output);
        assert!(stream.held_back() < scrubber.longest_pattern());
        stream.push(b" abcd", &mut output);
        stream.push(b"efgh!", &mut output);
        stream.finish(&mut output);
        assert_eq!(output, b"plain text with no secret at all [KEY]!");
    }

    /// Characters that never occur in a secret or any of its encodings.
    const FILLER: &str = "[ !#()*,.:;<>?@^{|}~\n\t]{1,12}";
    /// Characters secrets are made of, including ones that percent and JSON encoding change.
    const SECRET: &str = "[a-zA-Z0-9/+=&\"\\\\_-]{6,24}";

    proptest! {
        #![proptest_config(ProptestConfig::with_cases(256))]

        #[test]
        fn no_secret_form_survives_any_chunking(
            secrets in proptest::collection::vec(SECRET, 1..4),
            pieces in proptest::collection::vec(
                (FILLER, any::<prop::sample::Index>(), any::<prop::sample::Index>()),
                0..8,
            ),
            tail in FILLER,
            sizes in proptest::collection::vec(1usize..24, 1..12),
        ) {
            let pairs: Vec<(String, String)> = secrets
                .iter()
                .enumerate()
                .map(|(index, value)| (format!("S{index}"), value.clone()))
                .collect();
            let scrubber = Scrubber::new(pairs.iter().map(|(n, v)| (n.as_str(), v.as_str())))
                .unwrap();
            let forms: Vec<Vec<String>> = secrets
                .iter()
                .map(|secret| encoded_forms(secret))
                .collect();

            let mut input = String::new();
            let mut fillers = String::new();
            for (filler, secret, form) in &pieces {
                let forms = &forms[secret.index(forms.len())];
                input.push_str(filler);
                input.push_str(&forms[form.index(forms.len())]);
                fillers.push_str(filler);
            }
            input.push_str(&tail);
            fillers.push_str(&tail);

            let whole = scrubber.scrub(input.as_bytes());
            let chunked = scrub_chunked(&scrubber, input.as_bytes(), &sizes);
            prop_assert_eq!(&whole, &chunked);

            let output = String::from_utf8(chunked).unwrap();
            for form in forms.iter().flatten() {
                prop_assert!(
                    !output.contains(form.as_str()),
                    "{form} survived in {output}"
                );
            }
            // Removing the markers gives back exactly the text around the secrets.
            let mut stripped = output.clone();
            for (name, _) in &pairs {
                stripped = stripped.replace(&format!("[{name}]"), "");
            }
            prop_assert_eq!(stripped, fillers);
            let markers = pairs
                .iter()
                .map(|(name, _)| output.matches(&format!("[{name}]")).count())
                .sum::<usize>();
            prop_assert_eq!(markers, pieces.len());
        }

        #[test]
        fn text_without_secrets_is_unchanged(
            text in proptest::collection::vec(any::<u8>(), 0..512),
            sizes in proptest::collection::vec(1usize..64, 1..8),
        ) {
            // A value made of bytes that random input almost never contains in this order.
            let scrubber = scrubber(&[("KEY", "\u{1}\u{2}\u{3}\u{4}\u{5}\u{6}\u{7}")]);
            let contains = text.windows(7).any(|window| window == b"\x01\x02\x03\x04\x05\x06\x07");
            prop_assume!(!contains);
            prop_assert_eq!(scrub_chunked(&scrubber, &text, &sizes), text);
        }
    }
}
