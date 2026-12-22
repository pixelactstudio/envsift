//! Finding fake keys in requests and real ones in answers.
//!
//! A fake has the same length as the key it stands for, and the same characters wherever a
//! character is not a letter or digit (see [`crate::fake`]). Every encoding used on the way
//! therefore keeps its length too, so keys are replaced in place and no `Content-Length`, chunk
//! or frame has to change.

use std::collections::{BTreeMap, HashSet};
use std::fmt::Write as _;

use aho_corasick::{AhoCorasick, Input, MatchKind};
use base64::Engine as _;
use base64::alphabet;
use base64::engine::DecodePaddingMode;
use base64::engine::general_purpose::{GeneralPurpose, GeneralPurposeConfig, STANDARD, URL_SAFE};
use zeroize::Zeroizing;

use crate::event::Reason;
use crate::hosts::{HostPattern, Target};

/// Shorter text is never searched for: it would match ordinary content.
pub const MIN_PATTERN: usize = 8;
/// A pause in the stream lets go of held-back bytes, unless they already match this much of a key.
const MAX_IDLE_FLUSH: usize = 8;

const LENIENT_BASE64: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new().with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

/// Where in a request a key may be replaced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Places(Option<Vec<String>>);

/// The part of a request that is being looked at.
#[derive(Debug, Clone, Copy)]
pub enum Place<'a> {
    Header(&'a str),
    Query(&'a str),
    Path,
    Body,
    /// A WebSocket message, and the JSON field in it that has the key as its value.
    Message(Option<&'a str>),
}

impl Places {
    /// Anywhere: every header, the path, the query, the body and WebSocket messages.
    ///
    /// Only for hosts that never hand request content to someone else. On a host where people
    /// publish things, a key in a body could end up in a public page.
    pub fn anywhere() -> Self {
        Self(None)
    }

    /// The places of a secret rule: `header:<name>`, `query:<name>`, `path`, `body`, or
    /// `message:<field>` for the value of that field in a JSON message on a WebSocket. Without
    /// any, the `Authorization` header.
    pub fn from_rule(sent_in: &[String]) -> Self {
        if sent_in.is_empty() {
            Self(Some(vec!["header:authorization".to_owned()]))
        } else {
            Self(Some(sent_in.to_vec()))
        }
    }

    fn allows(&self, place: Place<'_>) -> bool {
        let Some(places) = &self.0 else {
            return true;
        };
        places.iter().any(|known| match place {
            Place::Header(name) => known
                .strip_prefix("header:")
                .is_some_and(|known| known.eq_ignore_ascii_case(name)),
            Place::Query(name) => known.strip_prefix("query:") == Some(name),
            Place::Path => known == "path",
            Place::Body => known == "body",
            Place::Message(field) => {
                field.is_some_and(|field| known.strip_prefix("message:") == Some(field))
            }
        })
    }

    /// The message fields a key may be in.
    fn fields(&self) -> impl Iterator<Item = &str> {
        let places = self.0.iter().flatten();
        places.filter_map(|place| place.strip_prefix("message:"))
    }
}

/// One key of the run.
pub struct Key {
    pub name: String,
    pub real: Zeroizing<String>,
    pub fake: String,
    pub hosts: Vec<HostPattern>,
    /// Hosts nobody has approved. The key does not go there; events say why.
    pub asked: Vec<HostPattern>,
    pub places: Places,
}

/// Every key of the run, ready to be searched for.
pub struct Keyring {
    keys: Vec<Key>,
    /// Fake to real, for requests.
    outgoing: Table,
    /// Real to fake, for answers.
    incoming: Table,
    /// Replaces nothing, for streams that only pass through.
    nothing: Table,
}

/// Which keys were found and what became of them.
#[derive(Debug, Default)]
pub struct Findings(BTreeMap<usize, Result<(), Reason>>);

impl Findings {
    /// Notes the decision about a key. A key that went out once counts as swapped.
    fn note(&mut self, key: usize, decision: Result<(), Reason>) -> bool {
        let noted = self.0.entry(key).or_insert(decision);
        if decision.is_ok() {
            *noted = decision;
        }
        decision.is_ok()
    }
}

impl Keyring {
    /// Prepares the search tables.
    pub fn new(keys: Vec<Key>) -> Result<Self, aho_corasick::BuildError> {
        let mut outgoing = Vec::new();
        let mut incoming = Vec::new();
        for (index, key) in keys.iter().enumerate() {
            let (real, fake) = (key.real.as_str(), key.fake.as_str());
            for (real, fake) in text_forms(real).into_iter().zip(text_forms(fake)) {
                for field in key.places.fields() {
                    outgoing.extend(Pair::in_field(index, field, &fake, &real));
                }
                outgoing.push(Pair::new(index, &fake, &real));
                incoming.push(Pair::new(index, &real, &fake));
            }
            for (real, fake) in binary_forms(real).into_iter().zip(binary_forms(fake)) {
                incoming.push(Pair::new(index, &real, &fake));
            }
        }
        Ok(Self {
            keys,
            outgoing: Table::new(outgoing)?,
            incoming: Table::new(incoming)?,
            nothing: Table::new(Vec::new())?,
        })
    }

    /// What may be replaced in requests to `target`.
    pub fn route(&self, target: &Target, tls: bool) -> Route<'_> {
        let decisions = self
            .keys
            .iter()
            .map(|key| {
                if key.hosts.iter().any(|host| host.takes_key(target, tls)) {
                    Ok(())
                } else if !tls && key.hosts.iter().any(|host| host.covers(target)) {
                    Err(Reason::NotEncrypted)
                } else if key.asked.iter().any(|host| host.takes_key(target, tls)) {
                    Err(Reason::NotApproved)
                } else {
                    Err(Reason::WrongHost)
                }
            })
            .collect();
        Route {
            ring: self,
            decisions,
        }
    }

    /// Replaces real keys in a complete text.
    pub fn hide(&self, text: &mut [u8], findings: &mut Findings) {
        self.incoming
            .replace(text, &mut |found| findings.note(found.key, Ok(())));
    }

    /// Replaces real keys in a stream.
    pub fn hiding(&self) -> Rewriter<'_> {
        Rewriter::new(&self.incoming)
    }

    /// Replaces nothing in a stream.
    pub fn untouched(&self) -> Rewriter<'_> {
        Rewriter::new(&self.nothing)
    }

    /// Whether a key names exactly this host, not only its parent domain. A host that nobody has
    /// approved counts too: what goes there has to be seen, so that somebody can be asked.
    pub fn names(&self, host: &str) -> bool {
        self.keys
            .iter()
            .flat_map(|key| key.hosts.iter().chain(&key.asked))
            .any(|known| known.names(host))
    }

    /// Names of the found keys, grouped by what became of them.
    pub fn summary(&self, findings: &Findings) -> BTreeMap<Option<Reason>, Vec<String>> {
        let mut groups: BTreeMap<Option<Reason>, Vec<String>> = BTreeMap::new();
        for (key, decision) in &findings.0 {
            let name = self.keys[*key].name.clone();
            groups.entry(decision.err()).or_default().push(name);
        }
        groups
    }
}

/// The keys as seen by one destination.
pub struct Route<'a> {
    ring: &'a Keyring,
    decisions: Vec<Result<(), Reason>>,
}

impl Route<'_> {
    /// Whether any key belongs to this destination.
    pub fn takes_keys(&self) -> bool {
        self.decisions.iter().any(Result::is_ok)
    }

    fn decide(&self, key: usize, place: Place<'_>) -> Result<(), Reason> {
        self.decisions[key]?;
        if self.ring.keys[key].places.allows(place) {
            Ok(())
        } else {
            Err(Reason::WrongPlace)
        }
    }

    /// Puts real keys into a header value. Looks inside `Basic` credentials.
    pub fn header(&self, name: &str, value: &mut Vec<u8>, findings: &mut Findings) {
        let mut decide =
            |found: &Pair| findings.note(found.key, self.decide(found.key, Place::Header(name)));
        let scheme = value.get(..6).unwrap_or_default();
        if scheme.eq_ignore_ascii_case(b"basic ") {
            if let Ok(credentials) = LENIENT_BASE64.decode(value[6..].trim_ascii()) {
                let mut swapped = credentials.clone();
                self.ring.outgoing.replace(&mut swapped, &mut decide);
                if swapped != credentials {
                    value.truncate(6);
                    value.extend_from_slice(STANDARD.encode(&swapped).as_bytes());
                }
                return;
            }
        }
        self.ring.outgoing.replace(value, &mut decide);
    }

    /// Puts real keys into the path and query of a request.
    pub fn target(&self, target: &str, findings: &mut Findings) -> Vec<u8> {
        let (path, query) = match target.split_once('?') {
            Some((path, query)) => (path, Some(query)),
            None => (target, None),
        };
        let mut out = path.as_bytes().to_vec();
        self.ring.outgoing.replace(&mut out, &mut |found| {
            findings.note(found.key, self.decide(found.key, Place::Path))
        });
        for (index, pair) in query.into_iter().flat_map(|q| q.split('&')).enumerate() {
            out.push(if index == 0 { b'?' } else { b'&' });
            let name = pair.split('=').next().unwrap_or_default();
            let mut pair = pair.as_bytes().to_vec();
            self.ring.outgoing.replace(&mut pair, &mut |found| {
                findings.note(found.key, self.decide(found.key, Place::Query(name)))
            });
            out.append(&mut pair);
        }
        out
    }

    /// Puts real keys into a request body, or into WebSocket messages.
    pub fn body(&self) -> Rewriter<'_> {
        Rewriter::new(&self.ring.outgoing)
    }

    /// The decision to pass to [`Rewriter`] for a request body.
    pub fn in_body<'a>(&'a self, findings: &'a mut Findings) -> impl FnMut(&Pair) -> bool + 'a {
        move |found| findings.note(found.key, self.decide(found.key, Place::Body))
    }

    /// The decision to pass to [`Rewriter`] for WebSocket messages.
    pub fn in_message<'a>(&'a self, findings: &'a mut Findings) -> impl FnMut(&Pair) -> bool + 'a {
        move |found| {
            let place = Place::Message(found.field.as_deref());
            findings.note(found.key, self.decide(found.key, place))
        }
    }
}

/// The decision to pass to [`Rewriter`] for an answer: real keys are always replaced.
pub fn always(findings: &mut Findings) -> impl FnMut(&Pair) -> bool + '_ {
    move |found| findings.note(found.key, Ok(()))
}

/// A text to look for and what to put in its place.
pub struct Pair {
    key: usize,
    /// The JSON field whose value the key is, when the text includes the name of the field.
    field: Option<String>,
    from: Vec<u8>,
    to: Zeroizing<Vec<u8>>,
}

impl Pair {
    fn new(key: usize, from: &[u8], to: &[u8]) -> Self {
        Self {
            key,
            field: None,
            from: from.to_vec(),
            to: Zeroizing::new(to.to_vec()),
        }
    }

    /// The key as the value of a JSON field, with and without a space before it.
    ///
    /// A quote inside a JSON text is written with a backslash, so a text that only talks about
    /// the field does not match.
    fn in_field<'a>(
        key: usize,
        field: &'a str,
        from: &'a [u8],
        to: &'a [u8],
    ) -> impl Iterator<Item = Self> + 'a {
        [":", ": "].into_iter().map(move |colon| {
            let start = format!("\"{field}\"{colon}\"").into_bytes();
            let text = |key: &[u8]| [start.as_slice(), key].concat();
            let mut pair = Self::new(key, &text(from), &text(to));
            pair.field = Some(field.to_owned());
            pair
        })
    }
}

/// Texts to look for and what to put in their place, always of the same length.
struct Table {
    automaton: Option<AhoCorasick>,
    pairs: Vec<Pair>,
    /// Indexes of `pairs`, sorted by the text to look for.
    sorted: Vec<usize>,
    /// Whether a text starts with this byte.
    starts: [bool; 256],
    longest: usize,
}

impl Table {
    fn new(pairs: Vec<Pair>) -> Result<Self, aho_corasick::BuildError> {
        let mut seen = HashSet::new();
        let pairs: Vec<Pair> = pairs
            .into_iter()
            .filter(|pair| pair.from.len() >= MIN_PATTERN && pair.from.len() == pair.to.len())
            .filter(|pair| seen.insert(pair.from.clone()))
            .collect();
        let automaton = if pairs.is_empty() {
            None
        } else {
            let texts = pairs.iter().map(|pair| &pair.from);
            Some(
                AhoCorasick::builder()
                    .match_kind(MatchKind::LeftmostLongest)
                    .build(texts)?,
            )
        };
        let mut sorted: Vec<usize> = (0..pairs.len()).collect();
        sorted.sort_by(|a, b| pairs[*a].from.cmp(&pairs[*b].from));
        let mut starts = [false; 256];
        for pair in &pairs {
            starts[usize::from(pair.from[0])] = true;
        }
        Ok(Self {
            automaton,
            longest: pairs.iter().map(|pair| pair.from.len()).max().unwrap_or(0),
            pairs,
            sorted,
            starts,
        })
    }

    /// Replaces every text in `input` whose key `decide` agrees to.
    fn replace(&self, input: &mut [u8], decide: &mut dyn FnMut(&Pair) -> bool) {
        self.replace_until(input, input.len(), decide);
    }

    /// Replaces the texts that start before `end`. Returns where the last one stops.
    fn replace_until(
        &self,
        input: &mut [u8],
        end: usize,
        decide: &mut dyn FnMut(&Pair) -> bool,
    ) -> usize {
        let mut done = 0;
        let Some(automaton) = &self.automaton else {
            return done;
        };
        while let Some(found) = automaton.find(Input::new(&*input).range(done..)) {
            if found.start() >= end {
                break;
            }
            let pair = &self.pairs[found.pattern().as_usize()];
            if decide(pair) {
                input[found.range()].copy_from_slice(&pair.to);
            }
            done = found.end();
        }
        done
    }

    /// How many bytes at the end of `input` could be the start of a text that goes on.
    fn unfinished(&self, input: &[u8]) -> usize {
        let first = input.len().saturating_sub(self.longest.saturating_sub(1));
        (first..input.len())
            .find(|start| {
                self.starts[usize::from(input[*start])] && self.is_beginning(&input[*start..])
            })
            .map_or(0, |start| input.len() - start)
    }

    /// Whether a longer text starts with `bytes`.
    fn is_beginning(&self, bytes: &[u8]) -> bool {
        let text = |index: &usize| self.pairs[*index].from.as_slice();
        let at = self.sorted.partition_point(|index| text(index) < bytes);
        self.sorted[at..]
            .iter()
            .take(2)
            .map(text)
            .any(|text| text.len() > bytes.len() && text.starts_with(bytes))
    }
}

/// Replaces keys in a stream, also when one is split over two pieces.
///
/// Bytes that may be the start of a key are held back until the next piece arrives. When none
/// does, [`Rewriter::flush_idle`] lets them go, because the other side may be waiting for them.
/// Should they turn out to be the start of a key after all, the rest is still replaced.
pub struct Rewriter<'a> {
    table: &'a Table,
    pending: Vec<u8>,
    /// How many of the pending bytes were already let go.
    sent: usize,
}

impl<'a> Rewriter<'a> {
    fn new(table: &'a Table) -> Self {
        Self {
            table,
            pending: Vec::new(),
            sent: 0,
        }
    }

    /// Another one for the same keys, for a second stream.
    pub fn fresh(&self) -> Self {
        Self::new(self.table)
    }

    /// Adds a piece of the stream and appends what can be passed on to `out`.
    pub fn push(&mut self, piece: &[u8], out: &mut Vec<u8>, decide: &mut dyn FnMut(&Pair) -> bool) {
        self.pending.extend_from_slice(piece);
        let end = self.pending.len() - self.table.unfinished(&self.pending);
        self.release(end, out, decide);
    }

    /// Appends everything that is left to `out`, at the end of the stream.
    pub fn finish(&mut self, out: &mut Vec<u8>, decide: &mut dyn FnMut(&Pair) -> bool) {
        self.release(self.pending.len(), out, decide);
    }

    fn release(&mut self, end: usize, out: &mut Vec<u8>, decide: &mut dyn FnMut(&Pair) -> bool) {
        let end = self
            .table
            .replace_until(&mut self.pending, end, decide)
            .max(end);
        if end > self.sent {
            out.extend_from_slice(&self.pending[self.sent..end]);
        }
        self.pending.drain(..end);
        self.sent = self.sent.saturating_sub(end);
    }

    /// Whether [`Rewriter::flush_idle`] would let bytes go.
    pub fn holds_back(&self) -> bool {
        self.sent < self.pending.len() && self.pending.len() <= MAX_IDLE_FLUSH
    }

    /// Lets go of a few held-back bytes when the stream pauses.
    pub fn flush_idle(&mut self, out: &mut Vec<u8>) {
        if self.holds_back() {
            out.extend_from_slice(&self.pending[self.sent..]);
            self.sent = self.pending.len();
        }
    }
}

/// How a key may be written in a text: as it is, percent-encoded and escaped for JSON. For a key
/// that is a URL also the part after the host, because requests send the two apart.
///
/// The result has the same order and lengths for a key and its fake.
fn text_forms(key: &str) -> Vec<Vec<u8>> {
    let path = key
        .strip_prefix("https://")
        .and_then(|rest| rest.find('/').map(|slash| &rest[slash..]));
    let mut forms = Vec::new();
    for text in [Some(key), path].into_iter().flatten() {
        let escaped = json_escape(text);
        forms.push(text.as_bytes().to_vec());
        forms.push(percent_encode(text, true));
        forms.push(percent_encode(text, false));
        forms.push(escaped.replace('/', "\\/").into_bytes());
        forms.push(escaped.into_bytes());
    }
    forms
}

/// How a key may come back encoded: hex, and base64 at each of the three positions it can have
/// inside a longer encoded text. The edges of the latter share characters with their neighbours,
/// so up to two characters at either end of a key are not covered.
fn binary_forms(key: &str) -> Vec<Vec<u8>> {
    let bytes = key.as_bytes();
    let mut forms = Vec::new();
    let mut hex = String::new();
    for byte in bytes {
        // Writing to a string cannot fail.
        let _ = write!(hex, "{byte:02x}");
    }
    forms.push(hex.to_ascii_uppercase().into_bytes());
    forms.push(hex.into_bytes());
    for skip in 0..3 {
        let inner = bytes.get(skip..).unwrap_or_default();
        let inner = &inner[..inner.len() / 3 * 3];
        forms.push(STANDARD.encode(inner).into_bytes());
        forms.push(URL_SAFE.encode(inner).into_bytes());
    }
    forms
}

/// Percent-encodes everything except unreserved characters (RFC 3986).
fn percent_encode(text: &str, upper: bool) -> Vec<u8> {
    let mut out = String::with_capacity(text.len());
    for byte in text.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else if upper {
            let _ = write!(out, "%{byte:02X}");
        } else {
            let _ = write!(out, "%{byte:02x}");
        }
    }
    out.into_bytes()
}

/// The text as it appears inside a JSON string.
fn json_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for character in text.chars() {
        match character {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            other => out.push(other),
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const REAL: &str = "sk_test_real/key+0000000000==";
    const FAKE: &str = "sk_test_fake/key+1111111111==";

    fn key(name: &str, real: &str, fake: &str, places: Places) -> Key {
        Key {
            name: name.to_owned(),
            real: Zeroizing::new(real.to_owned()),
            fake: fake.to_owned(),
            hosts: vec![HostPattern::parse("api.example.test").unwrap()],
            asked: vec![HostPattern::parse("asked.example.test").unwrap()],
            places,
        }
    }

    fn ring(places: Places) -> Keyring {
        Keyring::new(vec![key("KEY", REAL, FAKE, places)]).unwrap()
    }

    fn target(host: &str) -> Target {
        Target::parse(host, 443).unwrap()
    }

    /// Sends `value` as header `name` to `host`.
    fn header(ring: &Keyring, host: &str, name: &str, value: &str) -> (String, Findings) {
        let mut findings = Findings::default();
        let mut value = value.as_bytes().to_vec();
        ring.route(&target(host), true)
            .header(name, &mut value, &mut findings);
        (String::from_utf8(value).unwrap(), findings)
    }

    fn hide(ring: &Keyring, text: &str) -> String {
        let mut text = text.as_bytes().to_vec();
        ring.hide(&mut text, &mut Findings::default());
        String::from_utf8(text).unwrap()
    }

    #[test]
    fn swaps_only_for_the_right_host_and_place() {
        let ring = ring(Places::from_rule(&[]));
        let bearer = format!("Bearer {FAKE}");
        let (sent, findings) = header(&ring, "api.example.test", "Authorization", &bearer);
        assert_eq!(sent, format!("Bearer {REAL}"));
        assert_eq!(ring.summary(&findings)[&None], ["KEY"]);

        let (sent, findings) = header(&ring, "evil.test", "Authorization", &bearer);
        assert_eq!(sent, bearer);
        assert_eq!(ring.summary(&findings)[&Some(Reason::WrongHost)], ["KEY"]);

        let (sent, findings) = header(&ring, "asked.example.test", "Authorization", &bearer);
        assert_eq!(sent, bearer);
        assert_eq!(ring.summary(&findings)[&Some(Reason::NotApproved)], ["KEY"]);

        let (sent, findings) = header(&ring, "api.example.test", "User-Agent", &bearer);
        assert_eq!(sent, bearer);
        assert_eq!(ring.summary(&findings)[&Some(Reason::WrongPlace)], ["KEY"]);

        let route = ring.route(&target("api.example.test:80"), false);
        assert!(!route.takes_keys());
        assert_eq!(route.decisions, [Err(Reason::NotEncrypted)]);
    }

    #[test]
    fn swaps_inside_basic_credentials() {
        let ring = ring(Places::from_rule(&[]));
        for user in ["", "u", "us", "user"] {
            let value = format!("Basic {}", STANDARD.encode(format!("{user}:{FAKE}")));
            let (sent, _) = header(&ring, "api.example.test", "authorization", &value);
            let expected = STANDARD.encode(format!("{user}:{REAL}"));
            assert_eq!(sent, format!("Basic {expected}"));
            assert_eq!(sent.len(), value.len());
        }
        // Other credentials pass through untouched, padded or not.
        for value in ["Basic dXNlcjpwdw", "basic dXNlcjpwdw==", "Basic ???"] {
            let (sent, findings) = header(&ring, "api.example.test", "authorization", value);
            assert_eq!(sent, value);
            assert_eq!(findings.0.len(), 0);
        }
    }

    #[test]
    fn swaps_in_paths_and_named_query_parameters() {
        let places = Places::from_rule(&["path".to_owned(), "query:key".to_owned()]);
        let ring = ring(places);
        let route = ring.route(&target("api.example.test"), true);
        let encoded = |key| String::from_utf8(percent_encode(key, true)).unwrap();
        let mut findings = Findings::default();
        let asked = format!("/bot{FAKE}/x?key={}&q={FAKE}&", encoded(FAKE));
        let sent = route.target(&asked, &mut findings);
        let expected = format!("/bot{REAL}/x?key={}&q={FAKE}&", encoded(REAL));
        assert_eq!(String::from_utf8(sent).unwrap(), expected);
    }

    #[test]
    fn a_key_that_is_a_url_is_found_by_its_path() {
        let real = "https://hooks.example.test/services/T0/REALREALREAL";
        let fake = "https://hooks.example.test/services/T0/FAKEFAKEFAKE";
        let ring = Keyring::new(vec![key("HOOK", real, fake, Places::anywhere())]).unwrap();
        let route = ring.route(&target("api.example.test"), true);
        let sent = route.target("/services/T0/FAKEFAKEFAKE", &mut Findings::default());
        assert_eq!(sent, b"/services/T0/REALREALREAL");
    }

    #[test]
    fn hides_every_encoding_of_the_real_key() {
        let ring = ring(Places::anywhere());
        for (real, fake) in text_forms(REAL).into_iter().zip(text_forms(FAKE)) {
            let text = |key: Vec<u8>| format!("<{}>", String::from_utf8(key).unwrap());
            assert_eq!(hide(&ring, &text(real)), text(fake));
        }
        let hex = |key: &str| {
            key.bytes().fold(String::new(), |mut out, byte| {
                let _ = write!(out, "{byte:02x}");
                out
            })
        };
        assert_eq!(hide(&ring, &hex(REAL)), hex(FAKE));
        for before in ["", "a", "ab"] {
            for engine in [STANDARD, URL_SAFE] {
                let encoded = engine.encode(format!("{before}{REAL}{before}"));
                let hidden = engine.decode(hide(&ring, &encoded)).unwrap();
                let hidden = String::from_utf8(hidden).unwrap();
                assert_eq!(hidden.len(), REAL.len() + 2 * before.len());
                assert!(!hidden.contains("real/key+000"), "{hidden}");
            }
        }
    }

    #[test]
    fn streams_give_the_same_result_as_whole_texts() {
        let ring = ring(Places::anywhere());
        let text = format!("start {REAL}{REAL} sk_test_ sk_test_real {REAL} end sk_t");
        let expected = hide(&ring, &text);
        assert!(!expected.contains(REAL));
        for size in 1..text.len() {
            let mut findings = Findings::default();
            let mut rewriter = ring.hiding();
            let mut out = Vec::new();
            for piece in text.as_bytes().chunks(size) {
                rewriter.push(piece, &mut out, &mut always(&mut findings));
            }
            rewriter.finish(&mut out, &mut always(&mut findings));
            assert_eq!(String::from_utf8(out).unwrap(), expected, "{size}");
        }
    }

    #[test]
    fn a_pause_lets_go_of_the_start_of_a_key_only() {
        let ring = ring(Places::anywhere());
        let mut findings = Findings::default();
        let mut rewriter = ring.hiding();
        let mut out = Vec::new();
        rewriter.push(b"data: s", &mut out, &mut always(&mut findings));
        assert_eq!(out, b"data: ");
        assert!(rewriter.holds_back());
        rewriter.flush_idle(&mut out);
        assert_eq!(out, b"data: s");
        assert!(!rewriter.holds_back());

        // It was the start of the key after all: the rest is still replaced.
        rewriter.push(
            &REAL.as_bytes()[1..20],
            &mut out,
            &mut always(&mut findings),
        );
        assert!(!rewriter.holds_back(), "too much of the key to let go");
        rewriter.flush_idle(&mut out);
        assert_eq!(out, b"data: s");
        rewriter.push(&REAL.as_bytes()[20..], &mut out, &mut always(&mut findings));
        rewriter.finish(&mut out, &mut always(&mut findings));
        assert_eq!(out, format!("data: {FAKE}").into_bytes());
    }

    #[test]
    fn works_without_any_key() {
        let ring = Keyring::new(Vec::new()).unwrap();
        assert_eq!(hide(&ring, "text"), "text");
        let mut out = Vec::new();
        let mut rewriter = ring.hiding();
        rewriter.push(b"text", &mut out, &mut |_| true);
        assert_eq!(out, b"text");
    }
}
