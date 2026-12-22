//! Host names: what a client asked for, and which hosts a key or a run may reach.

use std::fmt;
use std::net::{IpAddr, Ipv6Addr};

/// A host and port, normalized: lowercase, no trailing dot, no brackets.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Target {
    /// Host name or IP address.
    pub host: String,
    /// Port.
    pub port: u16,
}

impl Target {
    /// Reads `host`, `host:port` or `[ipv6]:port`. Anything that is not plainly a host is `None`.
    pub fn parse(authority: &str, default_port: u16) -> Option<Self> {
        let port_or_default = |port: Option<&str>| match port {
            None => Some(default_port),
            Some(port) if port.bytes().all(|byte| byte.is_ascii_digit()) => port.parse().ok(),
            Some(_) => None,
        };
        if let Some(rest) = authority.strip_prefix('[') {
            let (address, rest) = rest.split_once(']')?;
            let port = match rest {
                "" => None,
                rest => Some(rest.strip_prefix(':')?),
            };
            return Some(Self {
                host: address.parse::<Ipv6Addr>().ok()?.to_string(),
                port: port_or_default(port)?,
            });
        }
        let (host, port) = match authority.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (authority, None),
        };
        let host = host.strip_suffix('.').unwrap_or(host);
        let is_label = |label: &str| {
            !label.is_empty()
                && label
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        };
        if host.len() > 253 || !host.split('.').all(is_label) {
            return None;
        }
        Some(Self {
            host: host.to_ascii_lowercase(),
            port: port_or_default(port)?,
        })
    }

    /// Host and port, as `CONNECT` names them.
    pub fn authority(&self) -> String {
        if self.host.contains(':') {
            format!("[{}]:{}", self.host, self.port)
        } else {
            format!("{}:{}", self.host, self.port)
        }
    }
}

/// The host in an address, or in a full host name by itself, as [`HostPattern`] reads it. An
/// `http://` address only counts on this machine: anywhere else others could read the key.
pub fn host_in(address: &str) -> Option<String> {
    let address = address.trim();
    let (is_plain, rest) = match address.strip_prefix("http://") {
        Some(rest) => (true, rest),
        None => (false, address.strip_prefix("https://").unwrap_or(address)),
    };
    let authority = rest.split(['/', '?', '#']).next()?;
    let target = Target::parse(authority, if is_plain { 80 } else { 443 })?;
    if is_plain {
        let is_here = is_local_name(&target.host);
        return is_here.then(|| format!("http://{}", target.authority()));
    }
    target.host.contains('.').then(|| target.to_string())
}

impl fmt::Display for Target {
    fn fmt(&self, out: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.host.contains(':') {
            write!(out, "[{}]", self.host)?;
        } else {
            out.write_str(&self.host)?;
        }
        if self.port == 443 {
            return Ok(());
        }
        write!(out, ":{}", self.port)
    }
}

/// A host in a list: `api.example.com`, `*.example.com`, `host:8443` or `http://localhost:3000`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HostPattern {
    name: String,
    subdomains: bool,
    port: Option<u16>,
    /// Without TLS. Only when written as `http://`.
    plain: bool,
}

impl HostPattern {
    /// Reads a pattern. `None` when it is not a host.
    pub fn parse(text: &str) -> Option<Self> {
        let (plain, rest) = match text.trim().strip_prefix("http://") {
            Some(rest) => (true, rest),
            None => (false, text.trim()),
        };
        let rest = rest.strip_prefix("https://").unwrap_or(rest);
        let rest = rest.strip_suffix('/').unwrap_or(rest);
        let (subdomains, rest) = match rest.strip_prefix("*.") {
            Some(rest) => (true, rest),
            None => (false, rest),
        };
        let target = Target::parse(rest, 0)?;
        Some(Self {
            name: target.host,
            subdomains,
            port: (target.port != 0).then_some(target.port),
            plain,
        })
    }

    fn matches_name(&self, host: &str) -> bool {
        if self.subdomains {
            host.strip_suffix(self.name.as_str())
                .and_then(|rest| rest.strip_suffix('.'))
                .is_some_and(|label| !label.is_empty())
        } else {
            host == self.name
        }
    }

    /// Whether a key of this host may go to `target`. Without a port only the usual one counts,
    /// and a connection without TLS only when the pattern asks for it.
    pub fn takes_key(&self, target: &Target, tls: bool) -> bool {
        let port = self.port.unwrap_or(if self.plain { 80 } else { 443 });
        self.plain != tls && port == target.port && self.matches_name(&target.host)
    }

    /// Whether `target` is this host. Without a port in the pattern every port counts.
    pub fn covers(&self, target: &Target) -> bool {
        self.port.is_none_or(|port| port == target.port) && self.matches_name(&target.host)
    }

    /// Whether the pattern names exactly this host, on any port, without a wildcard.
    pub fn names(&self, host: &str) -> bool {
        !self.subdomains && self.name == host
    }
}

/// Whether `host`, the way [`Event::host`](crate::Event::host) names it, is one that `pattern`
/// stands for.
pub fn is_host_of(pattern: &str, host: &str) -> bool {
    let target = Target::parse(host, 443);
    let pattern = HostPattern::parse(pattern);
    pattern
        .zip(target)
        .is_some_and(|(pattern, target)| pattern.takes_key(&target, !pattern.plain))
}

/// How to write a host on this machine that has no TLS: `http://127.0.0.1:3000` for
/// `127.0.0.1:3000`. `None` for other machines, and when `host` says how to connect already.
pub fn without_tls(host: &str) -> Option<String> {
    let target = Target::parse(host, 443)?;
    is_local_name(&target.host).then(|| format!("http://{host}"))
}

/// Whether a host is this machine or this link by its name alone, without asking DNS.
pub fn is_local_name(host: &str) -> bool {
    match host.parse() {
        Ok(address) => is_local(address),
        Err(_) => host == "localhost" || host.ends_with(".localhost"),
    }
}

/// Whether an address belongs to this machine or this link: loopback, "any" and link-local
/// addresses, which include the metadata services of cloud machines.
pub fn is_local(address: IpAddr) -> bool {
    match address.to_canonical() {
        IpAddr::V4(address) => {
            address.is_loopback()
                || address.is_link_local()
                || address.is_broadcast()
                || address.octets()[0] == 0
        }
        IpAddr::V6(address) => {
            address.is_loopback() || address.is_unspecified() || address.is_unicast_link_local()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_how_to_write_a_local_host_without_tls() {
        for (host, plain) in [
            ("127.0.0.1:3000", Some("http://127.0.0.1:3000")),
            ("localhost", Some("http://localhost")),
            ("[::1]:3000", Some("http://[::1]:3000")),
            ("http://127.0.0.1:3000", None),
            ("https://localhost:3000", None),
            ("api.example.com", None),
        ] {
            assert_eq!(without_tls(host).as_deref(), plain, "{host}");
        }
    }

    fn target(text: &str) -> Target {
        Target::parse(text, 443).unwrap()
    }

    #[test]
    fn normalizes_hosts() {
        assert_eq!(target("API.Example.com."), target("api.example.com:443"));
        assert_eq!(target("[::1]:8443").host, "::1");
        assert_eq!(target("[0:0::1]").to_string(), "[::1]");
        assert_eq!(
            target("api.example.com:8443").to_string(),
            "api.example.com:8443"
        );
        for authority in ["[::1]:8443", "api.example.com:443"] {
            assert_eq!(target(authority).authority(), authority);
        }
        for bad in [
            "",
            ".",
            "a..b",
            "a b",
            "user@host",
            "host/path",
            "host:",
            "host:+443",
            "host:99999",
            "::1",
            "[::1",
            "[::1]443",
            "[host]:1",
            "ex\u{e4}mple.com",
        ] {
            assert_eq!(Target::parse(bad, 443), None, "{bad}");
        }
    }

    #[test]
    fn reads_the_host_of_an_address() {
        for (address, host) in [
            ("https://ab.supabase.co/x", "ab.supabase.co"),
            ("https://ab.test:8443?x", "ab.test:8443"),
            ("shop.myshopify.com", "shop.myshopify.com"),
            ("http://127.0.0.1:54321/rest", "http://127.0.0.1:54321"),
            ("http://localhost", "http://localhost:80"),
            ("http://[::1]:54321", "http://[::1]:54321"),
        ] {
            assert_eq!(host_in(address).as_deref(), Some(host));
            assert!(HostPattern::parse(host).is_some(), "{host}");
        }
        for address in [
            "",
            "http://ab.supabase.co",
            "shop",
            "*.myshopify.com",
            "https://user:pw@evil.test",
            "http://localhost@evil.test",
        ] {
            assert_eq!(host_in(address), None, "{address}");
        }
    }

    #[test]
    fn keys_only_go_to_their_host() {
        let stripe = HostPattern::parse("api.stripe.com").unwrap();
        assert!(stripe.takes_key(&target("api.stripe.com"), true));
        assert!(!stripe.takes_key(&target("api.stripe.com"), false));
        assert!(!stripe.takes_key(&target("api.stripe.com:80"), false));
        assert!(!stripe.takes_key(&target("api.stripe.com:8443"), true));
        assert!(!stripe.takes_key(&target("evil.api.stripe.com"), true));
        assert!(!stripe.takes_key(&target("api.stripe.com.evil.test"), true));

        let shops = HostPattern::parse("*.myshopify.com").unwrap();
        assert!(shops.takes_key(&target("one.myshopify.com"), true));
        assert!(shops.takes_key(&target("a.b.myshopify.com"), true));
        assert!(!shops.takes_key(&target("myshopify.com"), true));
        assert!(!shops.takes_key(&target("evilmyshopify.com"), true));

        let local = HostPattern::parse("http://localhost:3000/").unwrap();
        assert!(local.takes_key(&target("localhost:3000"), false));
        assert!(!local.takes_key(&target("localhost:3000"), true));
        assert!(!local.takes_key(&target("localhost:3001"), false));
    }

    #[test]
    fn allowed_hosts_cover_every_port() {
        let host = HostPattern::parse("https://api.example.com").unwrap();
        assert!(host.covers(&target("api.example.com:8443")));
        assert!(!host.covers(&target("example.com")));
        let host = HostPattern::parse("api.example.com:443").unwrap();
        assert!(!host.covers(&target("api.example.com:8443")));
        assert!(HostPattern::parse("not a host").is_none());
        assert!(HostPattern::parse("*").is_none());
    }

    #[test]
    fn knows_local_addresses() {
        for local in [
            "127.0.0.1",
            "127.1.2.3",
            "0.0.0.0",
            "169.254.169.254",
            "::1",
            "::",
            "fe80::1",
            "::ffff:127.0.0.1",
        ] {
            assert!(is_local(local.parse().unwrap()), "{local}");
        }
        for remote in ["1.1.1.1", "10.0.0.1", "192.168.1.1", "2606:4700::1111"] {
            assert!(!is_local(remote.parse().unwrap()), "{remote}");
        }
        for local in ["localhost", "app.localhost", "169.254.169.254", "::1"] {
            assert!(is_local_name(local), "{local}");
        }
        for remote in ["localhost.example.com", "10.0.0.1", "api.example.com"] {
            assert!(!is_local_name(remote), "{remote}");
        }
    }
}
