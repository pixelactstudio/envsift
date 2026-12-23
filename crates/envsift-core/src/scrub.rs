//! Streaming scrubber: replaces secret values in output with `[NAME]`.
//!
//! [`Scrubber::for_files`] takes the variables of a project and hides the secrets among them (see
//! [`secrets_in`]): configuration such as `development` stays readable.
//! [`Scrubber::new`] hides every value it is given. Each secret of at least [`MIN_SECRET_LEN`]
//! bytes is searched in its raw form, in the encodings a program is likely to print it in
//! ([`encoded_forms`]), inside longer base64 such as a login header, and, for long generated
//! keys, in pieces.
//!
//! The search runs on a normalized copy of the output: ASCII letters in lower case, without line
//! breaks, the indentation after them and terminal color codes. So a value is also found when it
//! is wrapped over lines, highlighted by `grep --color` or printed in capitals. Everything that
//! is not replaced comes out exactly as it went in.
//!
//! [`ScrubStream`] works on arbitrary chunks of bytes, for example the reads from a child
//! process pipe. It only holds back bytes that may be the start of a secret, and
//! [`ScrubStream::finish`] flushes the rest at the end of the stream. Matching is
//! leftmost-longest (Aho-Corasick), so streaming output is identical to scrubbing the whole input
//! at once. Only [`ScrubStream::pause`] can show the first few bytes of a secret.
//!
//! This module is pure: no I/O, no allocation beyond the output and the held-back bytes.

mod forms;
mod local;
mod select;

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fmt;

use aho_corasick::{AhoCorasick, AhoCorasickKind, MatchKind};
use memchr::{memchr3, memmem};

pub use forms::encoded_forms;
pub(crate) use forms::is_generated;
use forms::{embedded_forms, fragments};
pub use local::{LOCAL_ENVIRONMENTS, Together};
pub use select::{is_secret_name, is_sensitive, secrets_in};

/// The name of a secret that has none. When a variable has the same secret, its name counts.
pub const UNNAMED: &str = "SECRET";

/// Values shorter than this many bytes are not scrubbed: they match too much ordinary text.
pub const MIN_SECRET_LEN: usize = 6;

/// While the output pauses, fewer held-back bytes than this are shown: they give nothing away,
/// and without them prompts and the ends of lines would be missing. When the text goes on like a
/// secret for at least this many bytes, the pause was inside one.
const PAUSE_RELEASE: usize = 8;

/// How a private key starts, in every form that is still readable.
const KEY_BLOCK: &[u8] = b"-----begin";

/// Longest terminal color code. Anything longer is text.
const MAX_COLOR_CODE: usize = 32;

const ESCAPE: u8 = 0x1b;

/// Values longer than this, such as certificates, are searched with an automaton that is a bit
/// slower and much faster to build.
const LONG: usize = 1024;

/// How much of a text says whether a secret can start there. All of a long value would be compared
/// again at every byte of a value that repeats itself.
const ENOUGH: usize = 64;

/// Errors from [`Scrubber::new`].
#[derive(Debug, thiserror::Error)]
pub enum ScrubError {
    /// The patterns did not fit in the automaton.
    #[error("could not build the scrubber: {0}")]
    Build(#[from] aho_corasick::BuildError),
}

/// Replaces secret values and their encodings with `[NAME]`.
#[derive(Clone)]
pub struct Scrubber {
    automaton: Option<AhoCorasick>,
    /// Every pattern in normalized form, sorted, so [`Scrubber::held_from`] can look up prefixes.
    patterns: Vec<Vec<u8>>,
    /// How many bytes at the start of each pattern give nothing away, see [`known_start`].
    known: Vec<usize>,
    /// Index into `labels` for each pattern.
    label_of: Vec<usize>,
    /// `[NAME]` for each name.
    labels: Vec<Vec<u8>>,
    /// Names of the variables that have at least one pattern, in input order.
    names: Vec<String>,
    heads: Heads,
    /// Length of the longest pattern in bytes.
    longest: usize,
}

impl Scrubber {
    /// Builds a scrubber that hides every value in `(name, value)` pairs.
    ///
    /// Values shorter than [`MIN_SECRET_LEN`] bytes are skipped. When two pairs produce the same
    /// pattern, the first pair's name is used.
    pub fn new<I, N, V>(pairs: I) -> Result<Self, ScrubError>
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        let mut patterns = Patterns::default();
        for (name, value) in pairs {
            patterns.add(name.as_ref(), value.as_ref());
        }
        patterns.build()
    }

    /// Builds a scrubber that hides the secrets among variables, and the secrets inside their
    /// values, such as the password in a database URL. Nothing is known about where they are
    /// from.
    pub fn for_variables<I, N, V>(variables: I) -> Result<Self, ScrubError>
    where
        I: IntoIterator<Item = (N, V)>,
        N: AsRef<str>,
        V: AsRef<str>,
    {
        let variables: Vec<(N, V)> = variables.into_iter().collect();
        let pairs = variables.iter();
        let together = Together {
            environment: None,
            variables: pairs
                .map(|(name, value)| (name.as_ref(), value.as_ref()))
                .collect(),
        };
        Self::for_files(&[together])
    }

    /// Like [`Scrubber::for_variables`], for the variables of several env files. A local password
    /// that only repeats a word next to it (`CLICKHOUSE_PASSWORD=clickhouse`) stays readable,
    /// unless another file has it for something that is not local.
    pub fn for_files(files: &[Together<'_>]) -> Result<Self, ScrubError> {
        let found: Vec<(&str, Vec<String>)> = files.iter().flat_map(Together::secrets).collect();
        // `DB_PASSWORD` says more about a password than `DATABASE_URL`, which has it inside.
        let texts = found.iter().flat_map(|(name, secrets)| {
            let rank = |at: usize, is_named: bool| if is_named { at.min(1) } else { 2 };
            let texts = secrets.iter().enumerate();
            texts.map(move |(at, text)| (rank(at, *name != UNNAMED), *name, text))
        });
        let mut texts: Vec<(usize, &str, &String)> = texts.collect();
        texts.sort_by_key(|(rank, ..)| *rank);
        let mut patterns = Patterns::default();
        for (_, name, text) in texts {
            patterns.add(name, text);
        }
        patterns.build()
    }

    /// A scrubber that changes nothing.
    pub fn empty() -> Self {
        Self {
            automaton: None,
            patterns: Vec::new(),
            known: Vec::new(),
            label_of: Vec::new(),
            labels: Vec::new(),
            names: Vec::new(),
            heads: Heads::default(),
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
            raw: Vec::new(),
            text: Vec::new(),
            runs: Vec::new(),
            normalized: 0,
            done: 0,
            in_secret: false,
            line_start: false,
            replaced: 0,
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

    /// The first position at or after `from` where `text` ends in the middle of a pattern.
    fn held_from(&self, text: &[u8], from: usize) -> usize {
        let first = from.max(text.len().saturating_sub(self.longest.saturating_sub(1)));
        (first..text.len())
            .find(|&at| self.starts_a_pattern(&text[at..text.len().min(at + ENOUGH)]))
            .unwrap_or(text.len())
    }

    /// Whether `text` is the beginning of a longer pattern.
    fn starts_a_pattern(&self, text: &[u8]) -> bool {
        if !self.heads.may_contain(text) {
            return false;
        }
        // In sorted order, everything that starts with `text` comes right after `text` itself.
        let next = self
            .patterns
            .partition_point(|pattern| pattern.as_slice() <= text);
        self.patterns
            .get(next)
            .is_some_and(|pattern| pattern.starts_with(text))
    }

    /// How many bytes at the start of `text` are also the start of a pattern, and the label of
    /// the pattern with the most of them. `None` when they are too few to be a secret.
    fn common_start(&self, text: &[u8]) -> Option<(usize, usize)> {
        // In sorted order, the patterns that have the most in common with `text` are next to it.
        let next = self
            .patterns
            .partition_point(|pattern| pattern.as_slice() <= text);
        let near = next.saturating_sub(1)..self.patterns.len().min(next + 1);
        let common = near.rev().map(|index| {
            let pairs = self.patterns[index].iter().zip(text);
            let len = pairs.take_while(|(left, right)| left == right).count();
            (len, index)
        });
        common
            .filter(|&(len, index)| len >= self.known[index] + PAUSE_RELEASE)
            .max_by_key(|&(len, _)| len)
            .map(|(len, index)| (len, self.label_of[index]))
    }

    /// Whether `text`, which may be the start of a secret, gives nothing away.
    fn is_harmless(&self, text: &[u8]) -> bool {
        let is_known = |text: &[u8]| {
            let first = self
                .patterns
                .partition_point(|pattern| pattern.as_slice() < text);
            let same = self.patterns[first..]
                .iter()
                .zip(&self.known[first..])
                .take_while(|(pattern, _)| pattern.starts_with(text));
            let mut known = same.map(|(_, known)| known);
            known.all(|known| text.len() < known + PAUSE_RELEASE)
        };
        // Another secret can start a few bytes later.
        let last = text.len().saturating_sub(PAUSE_RELEASE);
        text.len() < PAUSE_RELEASE || (0..=last).all(|at| is_known(&text[at..]))
    }
}

impl fmt::Debug for Scrubber {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("Scrubber")
            .field("names", &self.names)
            .finish_non_exhaustive()
    }
}

/// Collects the patterns of a [`Scrubber`].
#[derive(Default)]
struct Patterns {
    /// Normalized pattern to index in `names`.
    label_of: HashMap<Vec<u8>, usize>,
    names: Vec<String>,
    /// Secrets that are in already. A project often has the same one in several files.
    known: HashSet<String>,
}

impl Patterns {
    fn add(&mut self, name: &str, secret: &str) {
        let secret = secret.trim();
        if secret.len() < MIN_SECRET_LEN || !self.known.insert(secret.to_owned()) {
            return;
        }
        let known = self.names.iter().rposition(|known| known == name);
        let label = known.unwrap_or(self.names.len());
        let mut added = false;
        let whole = encoded_forms(secret);
        let inside = embedded_forms(secret);
        let pieces = fragments(secret);
        let texts = whole
            .iter()
            .chain(&inside)
            .map(String::as_str)
            .chain(pieces);
        for text in texts {
            let pattern = normalized(text);
            if pattern.len() < MIN_SECRET_LEN {
                continue;
            }
            if let Entry::Vacant(entry) = self.label_of.entry(pattern) {
                entry.insert(label);
                added = true;
            }
        }
        if added && known.is_none() {
            self.names.push(name.to_owned());
        }
    }

    fn build(self) -> Result<Scrubber, ScrubError> {
        if self.label_of.is_empty() {
            return Ok(Scrubber::empty());
        }
        let mut pairs: Vec<(Vec<u8>, usize)> = self.label_of.into_iter().collect();
        pairs.sort_unstable();
        let (patterns, label_of): (Vec<Vec<u8>>, Vec<usize>) = pairs.into_iter().unzip();
        let longest = patterns.iter().map(Vec::len).max().unwrap_or(0);
        // The automatic choice is a DFA, which takes the square of the length to build for a value
        // that repeats itself.
        let kind = (longest > LONG).then_some(AhoCorasickKind::ContiguousNFA);
        let automaton = AhoCorasick::builder()
            .match_kind(MatchKind::LeftmostLongest)
            .kind(kind)
            .build(&patterns)?;
        let labels = self
            .names
            .iter()
            .map(|name| format!("[{name}]").into_bytes())
            .collect();
        Ok(Scrubber {
            automaton: Some(automaton),
            heads: Heads::new(&patterns),
            longest,
            known: patterns.iter().map(|it| known_start(it)).collect(),
            patterns,
            label_of,
            labels,
            names: self.names,
        })
    }
}

/// The first four bytes of every pattern in a small bit set (a Bloom filter with one hash). It
/// answers most lookups of [`Scrubber::starts_a_pattern`] without searching.
#[derive(Clone, Default)]
struct Heads {
    bits: Vec<u64>,
    shift: u32,
}

impl Heads {
    fn new(patterns: &[Vec<u8>]) -> Self {
        let size = (patterns.len() * 32)
            .next_power_of_two()
            .trailing_zeros()
            .clamp(6, 24);
        let mut heads = Self {
            bits: vec![0; 1 << (size - 6)],
            shift: 32 - size,
        };
        for pattern in patterns {
            if let Some(slot) = heads.slot(pattern) {
                heads.bits[slot / 64] |= 1 << (slot % 64);
            }
        }
        heads
    }

    fn slot(&self, text: &[u8]) -> Option<usize> {
        let head = u32::from_le_bytes(*text.first_chunk()?);
        usize::try_from(head.wrapping_mul(0x9E37_79B1) >> self.shift).ok()
    }

    /// `false` when no pattern starts with `text`. Texts shorter than four bytes are not known.
    fn may_contain(&self, text: &[u8]) -> bool {
        self.slot(text)
            .is_none_or(|slot| self.bits[slot / 64] & (1 << (slot % 64)) != 0)
    }
}

/// Scrubs a stream chunk by chunk. Create one with [`Scrubber::stream`].
pub struct ScrubStream<'a> {
    scrubber: &'a Scrubber,
    /// Bytes that may be the start of a secret.
    raw: Vec<u8>,
    /// The normalized form of `raw[..normalized]`.
    text: Vec<u8>,
    /// Where each contiguous run of `text` comes from.
    runs: Vec<Run>,
    normalized: usize,
    /// How many bytes of `raw` have their output already: a pause showed them, or they are the
    /// rest of a secret that was in a pause. The search still needs them.
    done: usize,
    /// Whether `raw` ends inside such a secret, so that the next bytes belong to it too.
    in_secret: bool,
    /// Whether the last byte seen was a line break or the indentation after one.
    line_start: bool,
    replaced: usize,
}

/// `text[text..]` was copied from `raw[raw..]`, up to the next run.
#[derive(Debug, Clone, Copy)]
struct Run {
    text: usize,
    raw: usize,
}

impl ScrubStream<'_> {
    /// Scrubs `chunk` and appends everything that is safe to emit to `output`.
    ///
    /// Bytes at the end that may be the start of a secret stay held back until the next call,
    /// [`ScrubStream::pause`] or [`ScrubStream::finish`].
    pub fn push(&mut self, chunk: &[u8], output: &mut Vec<u8>) {
        if self.scrubber.is_empty() {
            output.extend_from_slice(chunk);
            return;
        }
        let start = self.raw.len();
        self.raw.extend_from_slice(chunk);
        if self.in_secret {
            self.done = end_of_secret(&self.raw, start);
            self.in_secret = self.done == self.raw.len();
        }
        self.normalized = normalize(
            &self.raw,
            self.normalized,
            &mut self.line_start,
            &mut self.text,
            &mut self.runs,
        );
        let hold = self.scrubber.held_from(&self.text, 0);
        self.release(hold, output);
    }

    /// Call this when the output pauses, or when something else is shown after it. Emits
    /// held-back bytes that are too few to give a secret away, so prompts and the ends of lines
    /// show up. When they turn out to be the start of a secret, the rest of it is hidden, up to
    /// the next byte that cannot be in a key.
    pub fn pause(&mut self, output: &mut Vec<u8>) {
        if self.scrubber.is_harmless(&self.text) {
            self.emit(self.text.len(), output);
        }
    }

    /// Number of bytes held back.
    pub fn held_back(&self) -> usize {
        self.raw.len() - self.done
    }

    /// How many secrets were replaced so far.
    pub fn replaced(&self) -> usize {
        self.replaced
    }

    /// Scrubs and emits the held-back bytes at the end of the stream. Returns how many secrets
    /// the whole stream had.
    pub fn finish(mut self, output: &mut Vec<u8>) -> usize {
        self.release(self.text.len(), output);
        // An unfinished color code.
        output.extend_from_slice(&self.raw[self.done..]);
        self.replaced
    }

    /// Emits everything before `text[hold]`, scrubbed, and drops it.
    fn release(&mut self, hold: usize, output: &mut Vec<u8>) {
        let (text_end, raw_end) = self.emit(hold, output);
        self.forget(text_end, raw_end);
    }

    /// Emits everything before `text[hold]` that has no output yet, scrubbed. `hold` moves when a
    /// secret ends after it. Returns where it is in `text` and in `raw`.
    fn emit(&mut self, mut hold: usize, output: &mut Vec<u8>) -> (usize, usize) {
        let Some(automaton) = &self.scrubber.automaton else {
            return (0, 0);
        };
        let mut done = self.done;
        if let Some((end, label)) = self.rest_of_secret(hold) {
            output.extend_from_slice(&self.scrubber.labels[label]);
            self.replaced += 1;
            self.in_secret = end == self.raw.len();
            done = end;
        }
        for found in automaton.find_iter(&self.text) {
            // Nothing before `hold` can still grow into a longer secret.
            if found.start() >= hold {
                break;
            }
            let start = self.raw_index(found.start());
            let end = self.raw_index(found.end() - 1) + 1;
            if end > done {
                output.extend_from_slice(&self.raw[done.min(start)..start]);
                let label = self.scrubber.label_of[found.pattern().as_usize()];
                output.extend_from_slice(&self.scrubber.labels[label]);
                self.replaced += 1;
                done = end;
            }
            if hold < found.end() {
                hold = self.scrubber.held_from(&self.text, found.end());
            }
        }
        let end = if hold == self.text.len() {
            self.normalized
        } else {
            self.raw_index(hold)
        };
        output.extend_from_slice(&self.raw[done.min(end)..end]);
        self.done = done.max(end);
        (hold, end)
    }

    /// Where a secret before `text[hold]` ends in `raw`, and its label, when a pause showed its
    /// first bytes. It counts as one even when the text does not go on like the secret to the end.
    fn rest_of_secret(&self, hold: usize) -> Option<(usize, usize)> {
        (0..hold)
            .take_while(|&at| self.raw_index(at) < self.done)
            .find_map(|at| {
                let (len, label) = self.scrubber.common_start(&self.text[at..])?;
                let known = self.raw_index(at + len - 1) + 1;
                let end = end_of_secret(&self.raw, known.max(self.done));
                (end > self.done).then_some((end, label))
            })
    }

    /// The position in `raw` of `text[at]`.
    fn raw_index(&self, at: usize) -> usize {
        let run = self.runs[self.runs.partition_point(|run| run.text <= at) - 1];
        run.raw + (at - run.text)
    }

    /// Drops `text[..text_end]` and `raw[..raw_end]`.
    fn forget(&mut self, text_end: usize, raw_end: usize) {
        self.raw.drain(..raw_end);
        self.normalized -= raw_end;
        self.done -= raw_end;
        if text_end == self.text.len() {
            self.text.clear();
            self.runs.clear();
            return;
        }
        self.text.drain(..text_end);
        let current = self.runs.partition_point(|run| run.text <= text_end) - 1;
        self.runs.drain(..current);
        for run in &mut self.runs {
            if run.text <= text_end {
                *run = Run { text: 0, raw: 0 };
            } else {
                run.text -= text_end;
                run.raw -= raw_end;
            }
        }
    }
}

impl fmt::Debug for ScrubStream<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("ScrubStream")
            .field("held_back", &self.held_back())
            .field("replaced", &self.replaced)
            .finish_non_exhaustive()
    }
}

/// How much of a normalized pattern everybody knows: `postgres://`, or the first line of a private
/// key. Lines often end with a word like `postgres`, and must not wait for that.
fn known_start(pattern: &[u8]) -> usize {
    if let Some(rest) = pattern.strip_prefix(KEY_BLOCK) {
        return memmem::find(rest, b"-----").map_or(0, |end| KEY_BLOCK.len() + end + 5);
    }
    let is_scheme = |byte: &&u8| byte.is_ascii_alphanumeric() || b"+-.".contains(byte);
    let scheme = pattern.iter().take_while(is_scheme).count();
    // As it is, in JSON of PHP, in a query string and in HTML.
    let separators: [&[u8]; 4] = [b"://", br":\/\/", b"%3a%2f%2f", b":&#x2f;&#x2f;"];
    let rest = &pattern[scheme..];
    let separator = separators.iter().find(|it| rest.starts_with(it));
    separator.map_or(0, |separator| scheme + separator.len())
}

/// The first position at or after `from` with a byte that is neither in a key nor in its base64,
/// hex or percent form.
fn end_of_secret(raw: &[u8], from: usize) -> usize {
    let is_inside = |byte: &&u8| byte.is_ascii_alphanumeric() || b"+/=_-.~%".contains(byte);
    from + raw[from..].iter().take_while(is_inside).count()
}

/// The normalized form of a pattern.
fn normalized(text: &str) -> Vec<u8> {
    let mut pattern = Vec::with_capacity(text.len());
    let mut line_start = true;
    normalize(
        text.trim().as_bytes(),
        0,
        &mut line_start,
        &mut pattern,
        &mut Vec::new(),
    );
    pattern
}

/// Appends the normalized form of `raw[from..]` to `text`, and where it came from to `runs`.
/// Returns how far it got: a color code that is not complete yet stays for the next call.
fn normalize(
    raw: &[u8],
    from: usize,
    line_start: &mut bool,
    text: &mut Vec<u8>,
    runs: &mut Vec<Run>,
) -> usize {
    let first = text.len();
    let mut at = from;
    while at < raw.len() {
        if *line_start {
            let indent = raw[at..]
                .iter()
                .take_while(|byte| matches!(byte, b' ' | b'\t'))
                .count();
            at += indent;
            match raw.get(at) {
                None => break,
                Some(&(b'\n' | b'\r' | ESCAPE)) => {}
                Some(_) => *line_start = false,
            }
        }
        let rest = &raw[at..];
        let stop = memchr3(b'\n', b'\r', ESCAPE, rest).unwrap_or(rest.len());
        if stop > 0 {
            runs.push(Run {
                text: text.len(),
                raw: at,
            });
            text.extend_from_slice(&rest[..stop]);
            at += stop;
        }
        match raw.get(at) {
            None => break,
            Some(&ESCAPE) => match color_code_len(&raw[at..]) {
                Some(len) => at += len,
                None => break,
            },
            Some(_) => {
                *line_start = true;
                at += 1;
            }
        }
    }
    text[first..].make_ascii_lowercase();
    at
}

/// Length of the terminal code at the start of `raw`: `ESC [ 0 1 ; 3 1 m` or `ESC ( B`. For any
/// other escape sequence only the escape byte is skipped, because the rest is text that may hold
/// a secret (the address of a hyperlink, for example). `None` when more bytes are needed.
fn color_code_len(raw: &[u8]) -> Option<usize> {
    match raw.get(1)? {
        b'[' => {
            let parameters = raw[2..]
                .iter()
                .take_while(|byte| matches!(byte, 0x20..=0x3f))
                .count();
            if parameters > MAX_COLOR_CODE {
                return Some(1);
            }
            let end = 2 + parameters;
            let complete = matches!(raw.get(end)?, 0x40..=0x7e);
            Some(end + usize::from(complete))
        }
        b'(' | b')' => raw.get(2).map(|_| 3),
        _ => Some(1),
    }
}

#[cfg(test)]
mod tests {
    use base64::Engine as _;
    use base64::engine::general_purpose::STANDARD;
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
            offset = end;
            index += 1;
        }
        stream.finish(&mut output);
        output
    }

    /// Scrubs `input` with a pause at each of the given positions.
    fn scrub_with_pauses(scrubber: &Scrubber, input: &[u8], pauses: &[usize]) -> Vec<u8> {
        let mut stream = scrubber.stream();
        let mut output = Vec::new();
        let mut start = 0;
        for &at in pauses {
            stream.push(&input[start..at], &mut output);
            stream.pause(&mut output);
            start = at;
        }
        stream.push(&input[start..], &mut output);
        stream.finish(&mut output);
        output
    }

    /// Positions that cut `len` bytes into chunks of the given sizes (cycled).
    fn cuts(len: usize, sizes: &[usize]) -> Vec<usize> {
        let ends = sizes.iter().cycle().scan(0, |end, size| {
            *end += size;
            Some(*end)
        });
        ends.take_while(|&end| end < len).collect()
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
        let value = "p@ss w/rd+\"q\"&<'$";
        let scrubber = scrubber(&[("DB_PASSWORD", value)]);
        for form in encoded_forms(value) {
            for form in [form.to_ascii_uppercase(), form] {
                let out = scrubber.scrub_str(&format!("({form})"));
                assert_eq!(out, "([DB_PASSWORD])", "form {form}");
            }
        }
    }

    #[test]
    fn replaces_values_inside_login_headers() {
        let password = "hunter2hunter2";
        let scrubber = scrubber(&[("DB_PASSWORD", password)]);
        for user in ["", "a", "ab", "abc", "admin"] {
            let header = STANDARD.encode(format!("{user}:{password}"));
            let out = scrubber.scrub_str(&format!("Authorization: Basic {header}"));
            assert!(out.contains("[DB_PASSWORD]"), "{out}");
            // At most a few characters around the password stay.
            assert!(
                out.len() < "Authorization: Basic [DB_PASSWORD]".len() + 14,
                "{out}"
            );
        }
    }

    #[test]
    fn replaces_wrapped_and_colored_values() {
        let value = ["0123456789", "abcdefghij"].concat();
        let scrubber = scrubber(&[("KEY", value.as_str())]);
        for (input, expected) in [
            ("a 01234567\n89abcdefghij\nb", "a [KEY]\nb"),
            (
                "a 01234567\r\n    89abcd\r\n    efghij\r\nb",
                "a [KEY]\r\nb",
            ),
            (
                "a \u{1b}[01;31m\u{1b}[K0123\u{1b}[m\u{1b}[K456789abcdefghij\u{1b}(B b",
                "a \u{1b}[01;31m\u{1b}[K[KEY]\u{1b}(B b",
            ),
            ("  indented\n\n  text\n", "  indented\n\n  text\n"),
        ] {
            assert_eq!(scrubber.scrub_str(input), expected);
        }
        // A private key in YAML, and as one JSON string.
        let pem = "-----BEGIN KEY-----\nAAAABBBB\nCCCCDDDD\n-----END KEY-----\n";
        let scrubber = Scrubber::new([("PEM", pem)]).unwrap();
        let yaml = pem.replace('\n', "\n    ");
        assert_eq!(
            scrubber.scrub_str(&format!("key: |\n    {yaml}")),
            "key: |\n    [PEM]\n    "
        );
        let json = serde_json::to_string(pem).unwrap();
        assert_eq!(scrubber.scrub_str(&json), "\"[PEM]\\n\"");
    }

    #[test]
    fn replaces_keys_without_quotes_in_any_chunks() {
        let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
        let lines = ["a1B2".repeat(16), "c3D4".repeat(16), "dGFpbA==".to_owned()];
        let key = format!("{begin}\n{}\n{end}", lines.join("\n"));
        let text = format!("A=1\nTLS_KEY={key}\nB=2\n");
        let document = crate::parser::parse(&text);
        let keys = document.key_texts.iter();
        let scrubber = Scrubber::for_variables(keys.map(|it| ("TLS_KEY", it.text.as_str())));
        let scrubber = scrubber.unwrap();
        let hidden = "A=1\nTLS_KEY=[TLS_KEY]\nB=2\n";
        assert_eq!(scrubber.scrub_str(&text), hidden);
        for size in 1..80 {
            let output = scrub_chunked(&scrubber, text.as_bytes(), &[size]);
            assert_eq!(String::from_utf8(output).unwrap(), hidden, "{size}");
        }

        // Numbers in front, a pause after every line, and only some of the lines.
        let mut stream = scrubber.stream();
        let mut output = Vec::new();
        for (index, line) in text.lines().enumerate().skip(2) {
            stream.push(format!("{index}\t{line}\n").as_bytes(), &mut output);
            stream.pause(&mut output);
        }
        stream.finish(&mut output);
        let output = String::from_utf8(output).unwrap();
        let expected = format!("2\t[TLS_KEY]\n3\t[TLS_KEY]\n4\t[TLS_KEY]\n5\t{end}\n6\tB=2\n");
        assert_eq!(output, expected);
    }

    #[test]
    fn replaces_parts_of_long_keys() {
        let value = ["a1b2c3d4e5f6g7h8", "i9j0k1l2m3n4o5p6"].concat();
        let scrubber = scrubber(&[("KEY", value.as_str())]);
        for part in [&value[..23], &value[9..], &value[4..28]] {
            let out = scrubber.scrub_str(&format!("<{part}>"));
            assert!(out.contains("[KEY]"), "{part}: {out}");
        }
    }

    #[test]
    fn keeps_configuration_readable() {
        let scrubber = Scrubber::for_variables([
            ("NODE_ENV", "development"),
            ("AWS_REGION", "us-east-1"),
            ("APP_URL", "http://localhost:3000"),
            (
                "DATABASE_URL",
                "postgres://app:hunter2hunter2@db.example.com:5432/app",
            ),
        ])
        .unwrap();
        assert_eq!(scrubber.names(), ["DATABASE_URL"]);
        let line = "development us-east-1 http://localhost:3000 db.example.com";
        assert_eq!(scrubber.scrub_str(line), line);
        assert_eq!(
            scrubber.scrub_str("password: hunter2hunter2"),
            "password: [DATABASE_URL]"
        );
    }

    #[test]
    fn a_password_has_its_own_name_also_when_a_url_repeats_it() {
        let scrubber = Scrubber::for_variables([
            ("DATABASE_URL", "postgres://app:hunter2hunter2@db/app"),
            ("DB_PASSWORD", "hunter2hunter2"),
        ])
        .unwrap();
        assert_eq!(
            scrubber.scrub_str("hunter2hunter2 postgres://app:hunter2hunter2@db/app"),
            "[DB_PASSWORD] [DATABASE_URL]"
        );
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
    fn holds_back_only_what_may_become_a_secret() {
        let long = "x".repeat(256);
        let scrubber = scrubber(&[("KEY", "abcdefgh"), ("LONG", long.as_str())]);
        let mut stream = scrubber.stream();
        let mut output = Vec::new();
        stream.push(b"Ready on port 3000\n", &mut output);
        assert_eq!(output, b"Ready on port 3000\n");
        assert_eq!(stream.held_back(), 0);

        output.clear();
        stream.push(b"Continue? a", &mut output);
        assert_eq!(output, b"Continue? ");
        stream.pause(&mut output);
        assert_eq!(output, b"Continue? a");

        output.clear();
        stream.push(b" abcdefg", &mut output);
        stream.push(b"h!", &mut output);
        stream.push(b" abcdefgh", &mut output);
        assert_eq!(stream.replaced(), 2);
        assert_eq!(stream.finish(&mut output), 2);
        assert_eq!(output, b" [KEY]! [KEY]");
    }

    #[test]
    fn a_pause_inside_a_secret_shows_only_its_first_bytes() {
        let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
        let keys = [
            ["a1B2c3D4e5F6g", "7H8i9J0k1L2m3"].concat(),
            "p@ss w/rd+\"q\"&<'$".to_owned(),
            ["eyJhbGciOiJub25lIn0", "eyJzdWIiOiIxIn0", "c2lnbmF0dXJl"].join("."),
            format!("{begin}\na1B2c3D4e5F6g7H8\n{end}"),
            "redis://app:a1B2c3D4e5F6@db/1".to_owned(),
        ];
        for key in &keys {
            let scrubber = scrubber(&[("KEY", key.as_str())]);
            for form in encoded_forms(key) {
                let input = format!("({form}) after");
                let harmless = known_start(&normalized(&form)) + PAUSE_RELEASE;
                let check = |pauses: &[usize]| {
                    let is_harmless = |at: usize| normalized(&form[..at]).len() < harmless;
                    let shown = pauses.iter().rev().find(|&&at| is_harmless(at));
                    let shown = &form[..shown.copied().unwrap_or(0)];
                    // The bracket comes first.
                    let pauses: Vec<usize> = pauses.iter().map(|at| at + 1).collect();
                    let output = scrub_with_pauses(&scrubber, input.as_bytes(), &pauses);
                    let output = String::from_utf8(output).unwrap();
                    assert_eq!(output, format!("({shown}[KEY]) after"), "{form} {pauses:?}");
                };
                for first in 1..form.len() {
                    check(&[first]);
                    for second in first + 1..form.len().min(20) {
                        check(&[first, second]);
                    }
                }
            }
        }
    }

    #[test]
    fn hides_the_rest_of_a_secret_that_a_pause_cut() {
        let url = "postgres://app:hunter2@db";
        let scrubber = scrubber(&[("KEY", "a1b2c3d4e5f6"), ("URL", url)]);
        // `|` is a pause.
        for (input, expected) in [
            ("a1b2|c3|d4|e5f6, b", "a1b2c3[KEY], b"),
            ("a1b2\n|c3d4e5f6\nb", "a1b2\n[KEY]\nb"),
            // It goes on in another way, or stops.
            ("x a1b2|c3d4XYZ|more|-1 and a", "x a1b2[KEY] and a"),
            ("x a1b2|c3d4", "x a1b2[KEY]"),
            // Too little to be the secret, and no pause inside it.
            ("x a1b2|c3 and", "x a1b2c3 and"),
            ("x |a1b2c3d4XYZ and|", "x a1b2c3d4XYZ and"),
            // Everybody knows how a URL starts.
            (
                "to postgres| and post|gres://b",
                "to postgres and postgres://b",
            ),
            ("postgres://app|:hunter2@db", "postgres://app[URL]"),
        ] {
            let mut pauses = Vec::new();
            for part in input.split('|') {
                pauses.push(pauses.last().unwrap_or(&0) + part.len());
            }
            let input = input.replace('|', "");
            let output = scrub_with_pauses(&scrubber, input.as_bytes(), &pauses);
            assert_eq!(String::from_utf8(output).unwrap(), expected);
        }
    }

    #[test]
    fn shows_prompts_and_progress_at_once() {
        let scrubber = scrubber(&[
            ("A", "Password1"),
            ("B", "[####-abc"),
            ("C", "45%abcdef"),
            ("D", "yes-please"),
        ]);
        let mut stream = scrubber.stream();
        let mut output = Vec::new();
        let mut expected = String::new();
        for text in [
            "Password: ",
            "\n[##        ]  10%",
            "\r[####      ]  45%",
            "\nContinue? [y/N] ",
            "y",
            "e",
            "s",
            "\n",
            "Done.\n",
        ] {
            stream.push(text.as_bytes(), &mut output);
            stream.pause(&mut output);
            expected.push_str(text);
            assert_eq!(String::from_utf8_lossy(&output), expected);
        }
        assert_eq!(stream.finish(&mut output), 0);
    }

    #[test]
    fn debug_output_shows_names_only() {
        let scrubber = scrubber(&[("KEY", "abcdefgh")]);
        let mut stream = scrubber.stream();
        stream.push(b"abcdef", &mut Vec::new());
        let text = format!("{scrubber:?} {stream:?}");
        assert!(text.contains("KEY") && !text.contains("abcdef"), "{text}");
    }

    /// Characters that never start or end an encoded secret and are never dropped.
    const FILLER: &str = "[ !()*,.:<>?@^{|}~]{1,12}";
    /// Characters secrets are made of, including ones that the encodings change.
    const SECRET: &str = "[a-zA-Z0-9/+=&\"\\\\_-]{6,24}";
    /// What terminals and formatters put in the middle of a value.
    const BREAKS: [&str; 4] = ["\n", "\r\n  ", "\u{1b}[1;31m", "\u{1b}(B"];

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
        fn breaks_inside_a_secret_do_not_hide_it(
            secret in SECRET,
            breaks in proptest::collection::vec(
                (any::<prop::sample::Index>(), prop::sample::select(BREAKS.to_vec())),
                0..6,
            ),
            sizes in proptest::collection::vec(1usize..24, 1..12),
        ) {
            let scrubber = scrubber(&[("KEY", secret.as_str())]);
            let mut broken: Vec<String> = secret.chars().map(String::from).collect();
            for (at, text) in &breaks {
                let at = at.index(broken.len() - 1);
                broken[at].push_str(text);
            }
            let input = format!("before {} after\n", broken.concat());
            let whole = scrubber.scrub(input.as_bytes());
            prop_assert_eq!(&whole, b"before [KEY] after\n");
            prop_assert_eq!(scrub_chunked(&scrubber, input.as_bytes(), &sizes), whole);
        }

        #[test]
        fn pauses_never_show_eight_bytes_of_a_secret(
            secret in SECRET,
            form in any::<prop::sample::Index>(),
            before in FILLER,
            after in FILLER,
            sizes in proptest::collection::vec(1usize..12, 1..12),
        ) {
            let scrubber = scrubber(&[("KEY", secret.as_str())]);
            let forms = encoded_forms(&secret);
            let form = &forms[form.index(forms.len())];
            let input = format!("{before}{form}{after}");
            let pauses = cuts(input.len(), &sizes);
            let output = scrub_with_pauses(&scrubber, input.as_bytes(), &pauses);
            // None of these starts like a URL or a key block.
            for shown in form.as_bytes().windows(PAUSE_RELEASE.min(form.len())) {
                let is_out = output.windows(shown.len()).any(|part| part == shown);
                prop_assert!(!is_out, "{form} in {}", String::from_utf8_lossy(&output));
            }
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
            let pauses = cuts(text.len(), &sizes);
            prop_assert_eq!(&scrub_with_pauses(&scrubber, &text, &pauses), &text);
            prop_assert_eq!(scrub_chunked(&scrubber, &text, &sizes), text);
        }
    }

    #[test]
    fn a_long_value_that_repeats_itself_is_not_slow() {
        let value = "abcdefghij".repeat(9_000);
        let start = std::time::Instant::now();
        let scrubber = scrubber(&[("BIG_SECRET", value.as_str())]);
        let input = format!("before {value} after");
        let output = scrub_chunked(&scrubber, input.as_bytes(), &[1024]);
        assert_eq!(output, b"before [BIG_SECRET] after");
        // Two minutes and more before; well under a second in a release build.
        assert!(start.elapsed().as_secs() < 20, "{:?}", start.elapsed());
    }
}
