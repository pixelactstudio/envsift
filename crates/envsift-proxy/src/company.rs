//! Going through the proxy of a company network.

use std::fmt;
use std::io;
use std::net::TcpStream;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use zeroize::Zeroizing;

use crate::event::Reason;
use crate::hosts::Target;
use crate::http::{self, Headers};
use crate::stream::{Reader, Stream};
use crate::upstream::{HANDSHAKE_TIMEOUT, Refusal, dial, in_words, look_up};

/// The proxy that a network requires for connections to the outside.
///
/// Nothing in this crate looks for one. `HTTPS_PROXY` may come from whoever starts the command, so
/// a person has to agree first, and the caller has to remember what they agreed to: its text form
/// (`to_string`) is the address without the password.
///
/// It sees which hosts are asked for, and never a real key: connections stay encrypted up to the
/// server, whose certificate is checked as usual. When the company opens encrypted traffic, its
/// authority has to be in the system's list, and then it can read everything, as without EnvSift.
#[derive(Clone)]
pub struct CompanyProxy {
    address: Target,
    /// What to send as `Proxy-Authorization`.
    credentials: Option<Zeroizing<String>>,
    /// Hosts to reach without it, written like `NO_PROXY`: `intranet.example.com,.corp.example`.
    /// Every name also covers the names below it. Taking it from the environment is fine: it only
    /// changes the way to a server, not which server gets a key.
    pub no_proxy: String,
}

impl fmt::Display for CompanyProxy {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(out, "http://{}", self.address.authority())
    }
}

impl CompanyProxy {
    /// Reads `http://proxy.example.com:8080` or `http://user:password@proxy.example.com:8080`.
    /// `None` for everything else, also for proxies that speak TLS or SOCKS themselves.
    pub fn parse(address: &str) -> Option<Self> {
        let address = address.trim();
        let rest = address.strip_prefix("http://").unwrap_or(address);
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (user, host) = match rest.rsplit_once('@') {
            Some((user, host)) => (Some(user), host),
            None => (None, rest),
        };
        let credentials = match user {
            Some(user) => {
                let user = if user.contains(':') {
                    percent_decode(user)?
                } else {
                    percent_decode(&format!("{user}:"))?
                };
                Some(Zeroizing::new(format!("Basic {}", STANDARD.encode(&*user))))
            }
            None => None,
        };
        Some(Self {
            address: Target::parse(host, 80)?,
            credentials,
            no_proxy: String::new(),
        })
    }

    /// Whether connections to `host` go through it.
    pub(crate) fn serves(&self, host: &str) -> bool {
        !self.no_proxy.split(',').any(|entry| {
            let entry = entry.trim().to_ascii_lowercase();
            let name = entry.strip_prefix('*').unwrap_or(&entry);
            let name = name.strip_prefix('.').unwrap_or(name);
            let below = host.strip_suffix(name);
            entry == "*" || below.is_some_and(|rest| rest.is_empty() || rest.ends_with('.'))
        })
    }

    /// Opens a connection to the proxy itself.
    pub(crate) fn open(&self) -> Result<TcpStream, Refusal> {
        look_up(&self.address)
            .and_then(|addresses| dial(&addresses))
            .map_err(|error| {
                let error = in_words(&error);
                refusal(format!(
                    "Could not connect to the company proxy {self}: {error}."
                ))
            })
    }

    /// Opens a connection to `target` through the proxy.
    pub(crate) fn tunnel(&self, target: &Target) -> Result<TcpStream, Refusal> {
        let socket = self.open()?;
        let status = self.ask(&socket, target).map_err(|error| {
            let error = in_words(&error);
            refusal(format!("The company proxy {self} did not answer: {error}."))
        })?;
        match status {
            200..=299 => Ok(socket),
            407 if self.credentials.is_none() => Err(refusal(format!(
                "The company proxy {self} asks for a user name and password."
            ))),
            407 => Err(refusal(format!(
                "The company proxy {self} did not accept the user name and password."
            ))),
            _ => Err(refusal(format!(
                "The company proxy {self} answered {status} for {target}."
            ))),
        }
    }

    /// Asks for a tunnel and returns the status of the answer.
    fn ask(&self, socket: &TcpStream, target: &Target) -> io::Result<u16> {
        let authority = target.authority();
        let mut headers = Headers::default();
        headers.set("Host", &authority);
        self.authorize(&mut headers);
        let request = http::Request {
            method: "CONNECT".to_owned(),
            target: String::new(),
            version: 1,
            headers,
        };
        let mut reader = Reader::new(Stream::plain(socket.try_clone()?));
        reader.set_timeout(Some(HANDSHAKE_TIMEOUT))?;
        reader
            .stream()
            .write_all(&request.to_bytes(authority.as_bytes()))?;
        let answer = http::read_response(&mut reader)?;
        reader.set_timeout(None)?;
        if matches!(answer.status, 200..=299) && !reader.available().is_empty() {
            // The server waits for the client to begin, so this is not from the server.
            return Err(io::Error::other("it sent more than an answer"));
        }
        Ok(answer.status)
    }

    /// Adds the credentials for the proxy.
    pub(crate) fn authorize(&self, headers: &mut Headers) {
        if let Some(credentials) = &self.credentials {
            headers.set("Proxy-Authorization", credentials);
        }
    }
}

fn refusal(detail: String) -> Refusal {
    Refusal {
        reason: Reason::CompanyProxy,
        detail,
    }
}

/// Decodes `%40` and the like. `None` when a sign is cut off.
fn percent_decode(text: &str) -> Option<Zeroizing<Vec<u8>>> {
    let mut out = Zeroizing::new(Vec::with_capacity(text.len()));
    let mut rest = text.as_bytes();
    while let [first, after @ ..] = rest {
        rest = after;
        if *first == b'%' {
            let digits = std::str::from_utf8(after.get(..2)?).ok()?;
            out.push(u8::from_str_radix(digits, 16).ok()?);
            rest = &after[2..];
        } else {
            out.push(*first);
        }
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn credentials(address: &str) -> Option<String> {
        let proxy = CompanyProxy::parse(address).unwrap();
        let encoded = proxy.credentials?;
        let decoded = STANDARD.decode(encoded.strip_prefix("Basic ").unwrap());
        Some(String::from_utf8(decoded.unwrap()).unwrap())
    }

    #[test]
    fn reads_addresses_and_shows_them_without_the_password() {
        let secret = "http://ann:p%40ss@proxy.example.com:8080/";
        let shown = CompanyProxy::parse(secret).unwrap().to_string();
        assert_eq!(shown, "http://proxy.example.com:8080");
        assert_eq!(credentials(secret), Some("ann:p@ss".to_owned()));
        assert_eq!(credentials("ann@10.0.0.1:3128"), Some("ann:".to_owned()));
        assert_eq!(credentials(&shown), None);
        // The text form can be read again, also with an unusual port.
        for address in ["http://[::1]:3128", "http://proxy:443", "http://proxy:80"] {
            assert_eq!(CompanyProxy::parse(address).unwrap().to_string(), address);
        }
        for other in [
            "",
            "https://proxy.example.com:8443",
            "socks5://proxy.example.com:1080",
            "http://proxy.example.com:8080/path",
            "http://ann:p%4@proxy.example.com",
        ] {
            assert!(CompanyProxy::parse(other).is_none(), "{other}");
        }
    }

    #[test]
    fn some_hosts_do_not_go_through_it() {
        let mut proxy = CompanyProxy::parse("http://proxy:8080").unwrap();
        assert!(proxy.serves("api.example.com"));
        proxy.no_proxy = "10.0.0.1, .corp.example,*.lab.example, Intranet".to_owned();
        for host in [
            "10.0.0.1",
            "git.corp.example",
            "a.b.lab.example",
            "intranet",
        ] {
            assert!(!proxy.serves(host), "{host}");
        }
        for host in [
            "110.0.0.1",
            "evilcorp.example",
            "example",
            "corp.example.com",
        ] {
            assert!(proxy.serves(host), "{host}");
        }
        proxy.no_proxy = "*".to_owned();
        assert!(!proxy.serves("api.example.com"));
    }
}
