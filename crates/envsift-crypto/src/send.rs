//! Send/open payloads: an age file plus a small JSON header, packed into a link or file.
//!
//! - Link: `https://envsift.damnlabs.com/o#v2.<base64url(header JSON)>.<base64url(age bytes)>`.
//!   The payload lives in the fragment, which browsers never send to a server.
//! - `.envsift` file: the same `v2.<header>.<age>` text on one line.
//! - `.age` file: the raw age bytes (no header), readable by `age -d`.
//!
//! In a `v2` payload the encrypted content is compressed (raw deflate) and starts with one line of
//! JSON, the [`Terms`], before the text. In `v1`, which envsift 0.3 and older make, it is only the
//! text. `packages/crypto` in this repository has the same format for the website, and
//! `fixtures/crypto/links.json` has links that both must open.

use miniz_oxide::deflate::compress_to_vec;
use miniz_oxide::inflate::decompress_to_vec_with_limit;
use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::encoding::{b64url_decode, b64url_encode};
use crate::error::{Error, Result};
use crate::identity::Identities;
use crate::keys::PublicKey;
use crate::seal::{decrypt, encrypt, is_age};

/// Prefix of a payload link. The payload lives in the fragment, which never reaches a server.
pub const LINK_PREFIX: &str = "https://envsift.damnlabs.com/o#";

/// Version tag of payloads with plain text inside.
const PLAIN_VERSION: &str = "v1";

/// Version tag of payloads with [`Terms`] and compressed text inside.
const PACKED_VERSION: &str = "v2";

/// Compression level: small matters more than fast for a few kilobytes.
const LEVEL: u8 = 9;

/// Largest text, in bytes. Without a limit, a small payload could unpack to any size.
const MAX_TEXT: usize = 4 * 1024 * 1024;

/// Header format version.
pub const HEADER_VERSION: u32 = 1;

/// What a payload contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum PayloadKind {
    /// A whole `.env` file.
    Env,
    /// A single value.
    Value,
    /// Answers to a key request form.
    RequestResponse,
}

impl PayloadKind {
    /// Name used in the envelope header.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Env => "env",
            Self::Value => "value",
            Self::RequestResponse => "request-response",
        }
    }
}

/// The public envelope header. It is not encrypted, so it never holds secrets.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Header {
    /// Header version, always 1.
    pub v: u32,
    /// GitHub usernames of the recipients.
    pub to: Vec<String>,
    /// GitHub username of the sender, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from: Option<String>,
    /// What the payload contains.
    pub kind: PayloadKind,
    /// Number of variables, for `env` payloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vars: Option<usize>,
    /// When the payload was made (ISO 8601).
    pub created_at: String,
    /// SSHSIG over the age bytes, armored and then base64url encoded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
}

impl Header {
    /// A header without sender or signature.
    pub fn new(to: Vec<String>, kind: PayloadKind, created_at: String) -> Self {
        Self {
            v: HEADER_VERSION,
            to,
            from: None,
            kind,
            vars: None,
            created_at,
            sig: None,
        }
    }

    /// Stores an armored SSHSIG in [`Header::sig`].
    pub fn set_signature(&mut self, armored: &str) {
        self.sig = Some(b64url_encode(armored.as_bytes()));
    }

    /// The armored SSHSIG from [`Header::sig`], if any.
    pub fn signature(&self) -> Result<Option<String>> {
        let Some(sig) = &self.sig else {
            return Ok(None);
        };
        let bytes = b64url_decode(sig)
            .map_err(|_| Error::InvalidPayload("the signature is not base64url".into()))?;
        String::from_utf8(bytes)
            .map(Some)
            .map_err(|_| Error::InvalidPayload("the signature is not text".into()))
    }
}

/// What the sender says about the text. It is encrypted together with it, so a signature covers it
/// and nobody else can read or change it.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Terms {
    /// When envsift stops showing the text, in seconds since 1970. Whoever has the key can still
    /// decrypt the payload with other tools.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expires: Option<u64>,
    /// A message for the recipients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
}

/// A decoded payload. Raw `.age` files have no header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    /// Whether [`Terms`] and compressed text are inside (`v2`).
    pub packed: bool,
    /// Envelope header, when the input had one.
    pub header: Option<Header>,
    /// The age file.
    pub age: Vec<u8>,
}

impl Payload {
    /// Encrypts `text` with its terms. The header is added by the caller.
    pub fn seal(recipients: &[PublicKey], text: &[u8], terms: &Terms) -> Result<Self> {
        Ok(Self {
            packed: true,
            header: None,
            age: encrypt(recipients, &pack(text, terms)?)?,
        })
    }

    /// Decrypts the text and its terms, which are empty for old and raw payloads. The caller
    /// decides what to do about [`Terms::expires`].
    pub fn open(&self, identities: &Identities) -> Result<(Terms, Zeroizing<Vec<u8>>)> {
        let content = decrypt(identities, &self.age)?;
        if self.packed {
            unpack(&content)
        } else {
            Ok((Terms::default(), content))
        }
    }

    /// Whether `text` is a link or an encoded payload, and not the name of a file.
    pub fn is_encoded(text: &str) -> bool {
        ["https://", "http://", "v1.", "v2."]
            .iter()
            .any(|start| text.starts_with(start))
    }

    /// `v2.<header>.<age>`. Fails without a header.
    pub fn encode(&self) -> Result<String> {
        let header = self
            .header
            .as_ref()
            .ok_or_else(|| Error::InvalidPayload("a link needs a header".into()))?;
        let json =
            serde_json::to_vec(header).map_err(|error| Error::InvalidPayload(error.to_string()))?;
        let version = if self.packed {
            PACKED_VERSION
        } else {
            PLAIN_VERSION
        };
        Ok(format!(
            "{version}.{}.{}",
            b64url_encode(&json),
            b64url_encode(&self.age)
        ))
    }

    /// The full link.
    pub fn to_link(&self) -> Result<String> {
        Ok(format!("{LINK_PREFIX}{}", self.encode()?))
    }

    /// Decodes a link, encoded text, `.envsift` file content or raw age bytes.
    pub fn decode(input: &[u8]) -> Result<Self> {
        if is_age(input) {
            return Ok(Self {
                packed: false,
                header: None,
                age: input.to_vec(),
            });
        }
        let text = std::str::from_utf8(input)
            .map_err(|_| Error::InvalidPayload("not a link, .envsift or .age file".into()))?;
        Self::decode_text(text)
    }

    /// Decodes a link or encoded text.
    pub fn decode_text(text: &str) -> Result<Self> {
        let text = text.trim();
        let encoded = text.rsplit_once('#').map_or(text, |(_, fragment)| fragment);
        let mut parts = encoded.split('.');
        let (Some(version), Some(header), Some(age), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(Error::InvalidPayload(
                "it is cut off or not an envsift link".into(),
            ));
        };
        let packed = match version {
            PLAIN_VERSION => false,
            PACKED_VERSION => true,
            _ => {
                return Err(Error::InvalidPayload(format!(
                    "unsupported version `{version}`; a newer envsift may open it"
                )));
            }
        };
        let header_bytes = b64url_decode(header)
            .map_err(|_| Error::InvalidPayload("the header is not base64url".into()))?;
        let header: Header = serde_json::from_slice(&header_bytes)
            .map_err(|error| Error::InvalidPayload(format!("bad header: {error}")))?;
        if header.v != HEADER_VERSION {
            return Err(Error::InvalidPayload(format!(
                "unsupported header version {}",
                header.v
            )));
        }
        let age = b64url_decode(age)
            .map_err(|_| Error::InvalidPayload("the payload is not base64url".into()))?;
        if !is_age(&age) {
            return Err(Error::InvalidPayload(
                "the payload is not an age file".into(),
            ));
        }
        Ok(Self {
            packed,
            header: Some(header),
            age,
        })
    }
}

/// One line with the terms, then the text, compressed.
fn pack(text: &[u8], terms: &Terms) -> Result<Zeroizing<Vec<u8>>> {
    let mut content = serde_json::to_vec(terms)
        .map(Zeroizing::new)
        .map_err(|error| Error::Encrypt(error.to_string()))?;
    content.push(b'\n');
    content.extend_from_slice(text);
    if content.len() > MAX_TEXT {
        return Err(Error::Encrypt("the text is larger than 4 MB".into()));
    }
    Ok(Zeroizing::new(compress_to_vec(&content, LEVEL)))
}

fn unpack(packed: &[u8]) -> Result<(Terms, Zeroizing<Vec<u8>>)> {
    let damaged = || Error::InvalidPayload("the decrypted content is damaged or too large".into());
    let mut content = decompress_to_vec_with_limit(packed, MAX_TEXT)
        .map(Zeroizing::new)
        .map_err(|_| damaged())?;
    let end = content
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or_else(damaged)?;
    let terms = serde_json::from_slice(&content[..end]).map_err(|_| damaged())?;
    content.drain(..=end);
    Ok((terms, content))
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;
    use crate::identity::no_passphrase;

    fn sample() -> Payload {
        let mut header = Header::new(
            vec!["octocat".into()],
            PayloadKind::Env,
            "2026-12-09T10:00:00Z".into(),
        );
        header.from = Some("devtalan".into());
        header.vars = Some(2);
        Payload {
            packed: true,
            header: Some(header),
            age: b"age-encryption.org/v1\n-> X25519 abc\n".to_vec(),
        }
    }

    /// The key whose seed is `byte` 32 times, as in the fixture.
    fn test_key(byte: u8) -> ssh_key::PrivateKey {
        ssh_key::PrivateKey::from(ssh_key::private::Ed25519Keypair::from_seed(&[byte; 32]))
    }

    fn public(key: &ssh_key::PrivateKey) -> PublicKey {
        PublicKey::parse(&key.public_key().to_openssh().unwrap()).unwrap()
    }

    fn identities(key: &ssh_key::PrivateKey) -> Identities {
        let pem = key.to_openssh(ssh_key::LineEnding::LF).unwrap();
        let mut identities = Identities::new();
        identities.add_text(&pem, "test", &no_passphrase()).unwrap();
        identities
    }

    #[derive(Deserialize)]
    struct Vectors {
        seed: u8,
        signer: u8,
        text: String,
        links: Vec<Vector>,
    }

    #[derive(Deserialize)]
    struct Vector {
        made: String,
        link: String,
        signed: bool,
        #[serde(flatten)]
        terms: Terms,
    }

    #[test]
    fn opens_every_shared_link() {
        let vectors = include_str!("../../../fixtures/crypto/links.json");
        let vectors: Vectors = serde_json::from_str(vectors).unwrap();
        let identities = identities(&test_key(vectors.seed));
        for vector in vectors.links {
            let made = &vector.made;
            let payload = Payload::decode_text(&vector.link).unwrap();
            let (terms, text) = payload.open(&identities).unwrap();
            assert_eq!(text.as_slice(), vectors.text.as_bytes(), "{made}");
            assert_eq!(terms, vector.terms, "{made}");
            let signature = payload.header.as_ref().unwrap().signature().unwrap();
            assert_eq!(signature.is_some(), vector.signed, "{made}");
            if let Some(signature) = signature {
                let keys = [public(&test_key(vectors.signer))];
                let signer = crate::sign::verify(&signature, &payload.age, &keys).unwrap();
                assert!(signer.is_some(), "{made}");
            }
        }
    }

    #[test]
    fn packed_text_is_shorter_and_keeps_its_terms() {
        let key = test_key(3);
        let text = "# A comment that comes back again and again\nSOME_VALUE=1\n".repeat(50);
        let terms = Terms {
            expires: Some(4_102_444_800),
            note: Some("Only for\nstaging".into()),
        };
        let sealed = Payload::seal(&[public(&key)], text.as_bytes(), &terms).unwrap();
        assert!(sealed.age.len() < text.len() / 4, "{}", sealed.age.len());
        let (found, opened) = sealed.open(&identities(&key)).unwrap();
        assert_eq!(found, terms);
        assert_eq!(opened.as_slice(), text.as_bytes());
    }

    #[test]
    fn unpacks_only_what_it_understands() {
        let content = |bytes: &[u8]| unpack(&compress_to_vec(bytes, LEVEL));
        let (terms, text) = content(b"{\"later\":true}\n\nA=1").unwrap();
        assert_eq!((terms, text.as_slice()), (Terms::default(), &b"\nA=1"[..]));
        for bad in [&b"{}"[..], b"{\"expires\":-1}\nA=1", b"A=1\n"] {
            assert!(content(bad).is_err());
        }
        let large = vec![b'a'; MAX_TEXT + 1];
        assert!(content(&large).is_err());
        assert!(pack(&large, &Terms::default()).is_err());
        assert!(unpack(b"A=1\n").is_err());
    }

    #[test]
    fn kinds_use_header_names() {
        assert_eq!(PayloadKind::RequestResponse.as_str(), "request-response");
        let json = serde_json::to_string(&PayloadKind::RequestResponse).unwrap();
        assert_eq!(json, "\"request-response\"");
    }

    #[test]
    fn header_json_matches_the_contract() {
        let payload = sample();
        let json = serde_json::to_value(payload.header.as_ref().unwrap()).unwrap();
        assert_eq!(
            json,
            serde_json::json!({
                "v": 1,
                "to": ["octocat"],
                "from": "devtalan",
                "kind": "env",
                "vars": 2,
                "createdAt": "2026-12-09T10:00:00Z",
            })
        );
    }

    #[test]
    fn links_and_text_round_trip() {
        let payload = sample();
        let link = payload.to_link().unwrap();
        assert!(link.starts_with("https://envsift.damnlabs.com/o#v2."));
        assert_eq!(Payload::decode_text(&link).unwrap(), payload);
        let text = payload.encode().unwrap();
        assert_eq!(
            Payload::decode(format!("{text}\n").as_bytes()).unwrap(),
            payload
        );
    }

    #[test]
    fn raw_age_has_no_header() {
        let decoded = Payload::decode(b"age-encryption.org/v1\nrest").unwrap();
        assert_eq!(decoded.header, None);
        assert!(decoded.encode().is_err());
    }

    #[test]
    fn signatures_survive_the_header() {
        let mut payload = sample();
        let armored = "-----BEGIN SSH SIGNATURE-----\nU1NIU0lH\n-----END SSH SIGNATURE-----\n";
        payload.header.as_mut().unwrap().set_signature(armored);
        let decoded = Payload::decode_text(&payload.encode().unwrap()).unwrap();
        let header = decoded.header.unwrap();
        assert_eq!(header.signature().unwrap().as_deref(), Some(armored));
    }

    #[test]
    fn rejects_malformed_input() {
        for bad in [
            "",
            "v1",
            "v1.a",
            "v2.e30.YWdl",
            "v3.e30.YWdl",
            "v1.!!.YWdl",
            "v1.e30.YWdl",
            "v1.a.b.c",
            "https://envsift.damnlabs.com/o#nope",
        ] {
            assert!(Payload::decode_text(bad).is_err(), "{bad}");
        }
        assert!(Payload::decode(&[0xff, 0xfe]).is_err());
    }

    proptest! {
        #[test]
        fn any_payload_round_trips(
            to in proptest::collection::vec("[a-z][a-z0-9-]{0,10}", 1..4),
            vars in proptest::option::of(0usize..500),
            packed in any::<bool>(),
            body in proptest::collection::vec(any::<u8>(), 0..256),
        ) {
            let mut header = Header::new(to, PayloadKind::Value, "2026-01-01T00:00:00Z".into());
            header.vars = vars;
            let mut age = b"age-encryption.org/v1\n".to_vec();
            age.extend(body);
            let payload = Payload { packed, header: Some(header), age };
            let link = payload.to_link().unwrap();
            prop_assert_eq!(Payload::decode_text(&link).unwrap(), payload);
        }
    }
}
