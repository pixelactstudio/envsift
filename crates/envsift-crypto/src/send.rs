//! Send/open payloads: an age file plus a small JSON header, packed into a link or file.

/// Prefix of a payload link. The payload lives in the fragment, which never reaches a server.
pub const LINK_PREFIX: &str = "https://envsift.damnlabs.com/o#";

/// Version tag at the start of every encoded payload.
pub const PAYLOAD_VERSION: &str = "v1";

/// What a payload contains.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_use_header_names() {
        assert_eq!(PayloadKind::RequestResponse.as_str(), "request-response");
    }
}
