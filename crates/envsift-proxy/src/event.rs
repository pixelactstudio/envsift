//! What the proxy did, for the agent log and the terminal app.

use std::fmt;

use envsift_core::time::{iso_from_unix, now_unix};
use serde::Serialize;

/// One thing that happened to a request. Holds names only: no values, no query, no body.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Event {
    /// When it happened (RFC 3339, UTC).
    pub time: String,
    /// The host, with the port unless it is 443.
    pub host: String,
    /// The request method.
    pub method: String,
    /// The path without the query. A key in the path shows as its fake.
    pub path: String,
    /// Names of the keys it is about.
    pub keys: Vec<String>,
    /// What happened.
    pub action: Action,
    /// Why, unless the key was simply added.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<Reason>,
}

impl Event {
    /// An event stamped with the current time.
    pub(crate) fn new(host: String, action: Action, reason: Option<Reason>) -> Self {
        Self {
            time: iso_from_unix(now_unix()),
            host,
            method: String::new(),
            path: String::new(),
            keys: Vec::new(),
            action,
            reason,
        }
    }
}

impl fmt::Display for Event {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        let request = format!("{} {}{}", self.method, self.host, self.path);
        let keys = self.keys.join(", ");
        match self.action {
            Action::Swapped => write!(out, "{request}: real {keys} added")?,
            Action::KeptFake => write!(out, "{request}: {keys} stayed fake")?,
            Action::Hidden => write!(out, "{request}: {keys} hidden in the answer")?,
            Action::Refused => write!(out, "{request}: refused")?,
        }
        match self.reason {
            Some(reason) => write!(out, ", {reason}"),
            None => Ok(()),
        }
    }
}

/// What happened to a request.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Action {
    /// The real key went out.
    Swapped,
    /// The request went out with the fake key.
    KeptFake,
    /// The answer contained the real key; the program got the fake one.
    Hidden,
    /// The request did not go out, or its answer did not come back.
    Refused,
}

/// Why a key stayed fake or a request was refused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Reason {
    /// The key does not belong to this host.
    WrongHost,
    /// The host was read from another variable, and nobody has approved it.
    NotApproved,
    /// The host is right, but the key was somewhere its provider does not expect it.
    WrongPlace,
    /// The host is right, but the connection is not encrypted.
    NotEncrypted,
    /// The run may only reach the hosts on its list.
    HostNotAllowed,
    /// The address belongs to this machine or this link.
    LocalAddress,
    /// The connection, the certificate name and the request name different hosts.
    HostMismatch,
    /// The request breaks the rules of HTTP.
    BadRequest,
    /// The server could not be reached or stopped answering.
    Unreachable,
    /// The server's certificate could not be verified.
    UntrustedServer,
    /// The program does not trust the proxy's certificate.
    ProxyNotTrusted,
    /// The program only speaks HTTP/2 here, and the proxy speaks HTTP/1.1.
    NeedsHttp2,
    /// The answer is compressed although that was declined, so it cannot be checked for keys.
    CompressedAnswer,
    /// A WebSocket message is compressed although that was declined, or breaks the rules, so it
    /// cannot be checked for keys.
    UnreadableMessage,
    /// The company proxy could not be reached or did not let the connection through.
    CompanyProxy,
}

impl Reason {
    /// One plain sentence part, for example "the key does not belong to this host".
    pub fn explain(self) -> &'static str {
        match self {
            Self::WrongHost => "the key does not belong to this host",
            Self::NotApproved => "nobody has approved this host for the key",
            Self::WrongPlace => "its provider does not take the key in this part of a request",
            Self::NotEncrypted => "real keys only go out over HTTPS",
            Self::HostNotAllowed => "this run may not reach the host",
            Self::LocalAddress => "the proxy does not connect to this machine",
            Self::HostMismatch => "the connection and the request name different hosts",
            Self::BadRequest => "the request is not valid HTTP/1.1",
            Self::Unreachable => "the server could not be reached",
            Self::UntrustedServer => "the server's certificate could not be verified",
            Self::ProxyNotTrusted => "the program does not trust the proxy's certificate",
            Self::NeedsHttp2 => "the program insists on HTTP/2, which the proxy does not speak",
            Self::CompressedAnswer => "the answer is compressed and cannot be checked for keys",
            Self::UnreadableMessage => {
                "a WebSocket message is compressed or broken and cannot be checked for keys"
            }
            Self::CompanyProxy => "the company proxy did not let the connection through",
        }
    }
}

impl fmt::Display for Reason {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        out.write_str(self.explain())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_well_and_serializes() {
        let mut event = Event::new(
            "evil.test".to_owned(),
            Action::KeptFake,
            Some(Reason::WrongHost),
        );
        event.method = "POST".to_owned();
        event.path = "/collect".to_owned();
        event.keys = vec!["STRIPE_SECRET_KEY".to_owned()];
        assert_eq!(
            event.to_string(),
            "POST evil.test/collect: STRIPE_SECRET_KEY stayed fake, \
             the key does not belong to this host"
        );
        let json = serde_json::to_value(&event).unwrap();
        assert_eq!(json["action"], "kept-fake");
        assert_eq!(json["reason"], "wrong-host");
        assert_eq!(json["keys"][0], "STRIPE_SECRET_KEY");
    }
}
