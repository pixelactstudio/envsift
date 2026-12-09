//! Send/open payloads: an age file plus a small JSON header, packed into a link or file.
//!
//! - Link: `https://envsift.damnlabs.com/o#v1.<base64url(header JSON)>.<base64url(age bytes)>`.
//!   The payload lives in the fragment, which browsers never send to a server.
//! - `.envsift` file: the same `v1.<header>.<age>` text on one line.
//! - `.age` file: the raw age bytes (no header), readable by `age -d`.

use serde::{Deserialize, Serialize};

use crate::encoding::{b64url_decode, b64url_encode};
use crate::error::{Error, Result};
use crate::seal::is_age;

/// Prefix of a payload link. The payload lives in the fragment, which never reaches a server.
pub const LINK_PREFIX: &str = "https://envsift.damnlabs.com/o#";

/// Version tag at the start of every encoded payload.
pub const PAYLOAD_VERSION: &str = "v1";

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

/// A decoded payload. Raw `.age` files have no header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Payload {
    /// Envelope header, when the input had one.
    pub header: Option<Header>,
    /// The age file.
    pub age: Vec<u8>,
}

impl Payload {
    /// `v1.<header>.<age>`. Fails without a header.
    pub fn encode(&self) -> Result<String> {
        let header = self
            .header
            .as_ref()
            .ok_or_else(|| Error::InvalidPayload("a link needs a header".into()))?;
        let json =
            serde_json::to_vec(header).map_err(|error| Error::InvalidPayload(error.to_string()))?;
        Ok(format!(
            "{PAYLOAD_VERSION}.{}.{}",
            b64url_encode(&json),
            b64url_encode(&self.age)
        ))
    }

    /// The full link.
    pub fn to_link(&self) -> Result<String> {
        Ok(format!("{LINK_PREFIX}{}", self.encode()?))
    }

    /// Decodes a link, `v1.` text, `.envsift` file content or raw age bytes.
    pub fn decode(input: &[u8]) -> Result<Self> {
        if is_age(input) {
            return Ok(Self {
                header: None,
                age: input.to_vec(),
            });
        }
        let text = std::str::from_utf8(input)
            .map_err(|_| Error::InvalidPayload("not a link, .envsift or .age file".into()))?;
        Self::decode_text(text)
    }

    /// Decodes a link or `v1.` text.
    pub fn decode_text(text: &str) -> Result<Self> {
        let text = text.trim();
        let encoded = text.rsplit_once('#').map_or(text, |(_, fragment)| fragment);
        let mut parts = encoded.split('.');
        let (Some(version), Some(header), Some(age), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return Err(Error::InvalidPayload(
                "expected `v1.<header>.<payload>`".into(),
            ));
        };
        if version != PAYLOAD_VERSION {
            return Err(Error::InvalidPayload(format!(
                "unsupported version `{version}` (this envsift reads {PAYLOAD_VERSION})"
            )));
        }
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
            header: Some(header),
            age,
        })
    }
}

#[cfg(test)]
mod tests {
    use proptest::prelude::*;

    use super::*;

    fn sample() -> Payload {
        let mut header = Header::new(
            vec!["octocat".into()],
            PayloadKind::Env,
            "2026-12-09T10:00:00Z".into(),
        );
        header.from = Some("devtalan".into());
        header.vars = Some(2);
        Payload {
            header: Some(header),
            age: b"age-encryption.org/v1\n-> X25519 abc\n".to_vec(),
        }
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
        assert!(link.starts_with("https://envsift.damnlabs.com/o#v1."));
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
            body in proptest::collection::vec(any::<u8>(), 0..256),
        ) {
            let mut header = Header::new(to, PayloadKind::Value, "2026-01-01T00:00:00Z".into());
            header.vars = vars;
            let mut age = b"age-encryption.org/v1\n".to_vec();
            age.extend(body);
            let payload = Payload { header: Some(header), age };
            let link = payload.to_link().unwrap();
            prop_assert_eq!(Payload::decode_text(&link).unwrap(), payload);
        }
    }
}
