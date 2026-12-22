//! Connecting to the real servers.

use std::collections::HashSet;
use std::io;
use std::net::{SocketAddr, TcpStream, ToSocketAddrs as _};
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use rustls::crypto::aws_lc_rs::default_provider;
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::{ClientConfig, ClientConnection, RootCertStore};

use crate::company::CompanyProxy;
use crate::event::Reason;
use crate::hosts::{Target, is_local, is_local_name};
use crate::stream::{Stream, is_timeout};

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// How long the first exchange on a new connection may take.
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Where systems keep their trusted certificates, for the ones a company added.
///
/// Fixed paths on purpose. `SSL_CERT_FILE` would let whoever starts the command choose who may
/// receive the real keys. On Windows these paths are folders that every user can create.
const SYSTEM_BUNDLES: &[&str] = if cfg!(unix) {
    &[
        "/etc/ssl/certs/ca-certificates.crt",
        "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
        "/etc/pki/tls/certs/ca-bundle.crt",
        "/etc/ssl/ca-bundle.pem",
        "/etc/ssl/cert.pem",
    ]
} else {
    &[]
};

/// Certificates that an administrator of this Mac trusts for TLS, also through a device
/// management profile. The user's own trust settings do not count, because they can be changed
/// without administrator rights.
#[cfg(target_os = "macos")]
fn administrator_roots() -> Vec<CertificateDer<'static>> {
    use security_framework::trust_settings::{
        Domain, TrustSettings, TrustSettingsForCertificate as Trust,
    };

    let settings = TrustSettings::new(Domain::Admin);
    let Ok(certificates) = settings.iter() else {
        return Vec::new();
    };
    certificates
        .filter(|certificate| {
            // No particular setting means that the certificate is trusted.
            let trust = settings.tls_trust_settings_for_certificate(certificate);
            matches!(
                trust,
                Ok(None | Some(Trust::TrustRoot | Trust::TrustAsRoot))
            )
        })
        .map(|certificate| CertificateDer::from(certificate.to_der()))
        .collect()
}

/// Certificates that this Windows machine trusts for TLS, also through a group policy. The
/// user's own list does not count, because it can be changed without administrator rights.
#[cfg(windows)]
fn administrator_roots() -> Vec<CertificateDer<'static>> {
    use schannel::cert_context::ValidUses;
    use schannel::cert_store::CertStore;

    const SERVER_AUTHENTICATION: &str = "1.3.6.1.5.5.7.3.1";
    let Ok(store) = CertStore::open_local_machine("ROOT") else {
        return Vec::new();
    };
    store
        .certs()
        .filter(|certificate| match certificate.valid_uses() {
            Ok(ValidUses::All) => true,
            Ok(ValidUses::Oids(uses)) => uses.iter().any(|usage| usage == SERVER_AUTHENTICATION),
            Err(_) => false,
        })
        .filter(|certificate| certificate.is_time_valid().unwrap_or(false))
        .map(|certificate| CertificateDer::from(certificate.to_der().to_vec()))
        .collect()
}

/// Everywhere else the list is a file.
#[cfg(not(any(target_os = "macos", windows)))]
fn administrator_roots() -> Vec<CertificateDer<'static>> {
    Vec::new()
}

/// The certificates servers are checked against: Mozilla's list and the system's own. Changing
/// the latter takes administrator rights.
pub fn trusted_roots() -> Vec<CertificateDer<'static>> {
    let system = SYSTEM_BUNDLES
        .iter()
        .map(Path::new)
        .find(|path| path.is_file())
        .and_then(|path| CertificateDer::pem_file_iter(path).ok());
    let mut seen = HashSet::new();
    webpki_root_certs::TLS_SERVER_ROOT_CERTS
        .iter()
        .cloned()
        .chain(system.into_iter().flatten().flatten())
        .chain(administrator_roots())
        .filter(|certificate| seen.insert(certificate.clone()))
        .collect()
}

/// Opens connections to servers.
pub struct Upstream {
    config: Arc<ClientConfig>,
    company: Option<CompanyProxy>,
    /// Fixed addresses for some hosts, for tests.
    resolve: Vec<(String, SocketAddr)>,
}

/// Why a request does not go out, for the log and in words.
#[derive(Debug)]
pub struct Refusal {
    pub reason: Reason,
    pub detail: String,
}

impl Upstream {
    /// Trusts `roots` and nothing else.
    pub fn new(
        roots: &[CertificateDer<'static>],
        company: Option<CompanyProxy>,
        resolve: Vec<(String, SocketAddr)>,
    ) -> Result<Self, rustls::Error> {
        let mut store = RootCertStore::empty();
        store.add_parsable_certificates(roots.iter().cloned());
        let mut config = ClientConfig::builder_with_provider(Arc::new(default_provider()))
            .with_safe_default_protocol_versions()?
            .with_root_certificates(store)
            .with_no_client_auth();
        config.alpn_protocols = vec![b"http/1.1".to_vec()];
        Ok(Self {
            config: Arc::new(config),
            company,
            resolve,
        })
    }

    /// The company proxy, when connections to `target` go through it. This machine is not
    /// outside: the proxy would connect to its own.
    pub fn company(&self, target: &Target) -> Option<&CompanyProxy> {
        let host = target.host.as_str();
        let company = self.company.as_ref();
        company.filter(|proxy| !is_local_name(host) && proxy.serves(host))
    }

    /// Opens a TCP connection, through the company proxy when there is one.
    pub fn connect(&self, target: &Target, allow_local: bool) -> Result<TcpStream, Refusal> {
        match self.company(target) {
            Some(proxy) => proxy.tunnel(target),
            None => self.connect_directly(target, allow_local),
        }
    }

    /// Opens a TCP connection. Addresses of this machine only count when `allow_local`.
    pub fn connect_directly(
        &self,
        target: &Target,
        allow_local: bool,
    ) -> Result<TcpStream, Refusal> {
        let fixed = self.resolve.iter().find(|(host, _)| *host == target.host);
        let mut addresses = match fixed {
            Some((_, address)) => vec![*address],
            None => look_up(target).map_err(|error| unreachable(target, &error))?,
        };
        let allowed =
            |address: &SocketAddr| fixed.is_some() || allow_local || !is_local(address.ip());
        if !addresses.is_empty() && !addresses.iter().any(allowed) {
            return Err(Refusal {
                reason: Reason::LocalAddress,
                detail: format!(
                    "{target} is an address of this machine. Connect to it directly, or add the \
                     host to the allowed hosts."
                ),
            });
        }
        addresses.retain(allowed);
        dial(&addresses).map_err(|error| unreachable(target, &error))
    }

    /// Starts TLS on a connection and checks that the server is `target`.
    pub fn encrypt(&self, socket: TcpStream, target: &Target) -> Result<Stream, Refusal> {
        let start = || -> io::Result<Stream> {
            socket.set_read_timeout(Some(HANDSHAKE_TIMEOUT))?;
            let name = ServerName::try_from(target.host.clone()).map_err(io::Error::other)?;
            let connection =
                ClientConnection::new(Arc::clone(&self.config), name).map_err(io::Error::other)?;
            let stream = Stream::tls(socket, connection, Vec::new())?;
            stream.socket().set_read_timeout(None)?;
            Ok(stream)
        };
        start().map_err(|error| {
            let tls = error
                .get_ref()
                .and_then(|inner| inner.downcast_ref::<rustls::Error>());
            match tls {
                Some(rustls::Error::InvalidCertificate(_)) => Refusal {
                    reason: Reason::UntrustedServer,
                    detail: format!("The certificate of {target} is not trusted: {error}."),
                },
                _ => unreachable(target, &error),
            }
        })
    }
}

/// The addresses of a host.
pub fn look_up(target: &Target) -> io::Result<Vec<SocketAddr>> {
    let addresses = (target.host.as_str(), target.port).to_socket_addrs()?;
    Ok(addresses.collect())
}

/// Connects to the first address that answers.
pub fn dial(addresses: &[SocketAddr]) -> io::Result<TcpStream> {
    let mut last = io::Error::from(io::ErrorKind::NotFound);
    for address in addresses {
        match TcpStream::connect_timeout(address, CONNECT_TIMEOUT) {
            Ok(socket) => {
                let _set = socket.set_nodelay(true);
                return Ok(socket);
            }
            Err(error) => last = error,
        }
    }
    Err(last)
}

fn unreachable(target: &Target, error: &io::Error) -> Refusal {
    let error = in_words(error);
    Refusal {
        reason: Reason::Unreachable,
        detail: format!("Could not connect to {target}: {error}."),
    }
}

/// What went wrong with a connection. Systems call a timeout "resource temporarily unavailable".
pub fn in_words(error: &io::Error) -> String {
    if is_timeout(error) {
        "it took too long".to_owned()
    } else {
        error.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_public_authorities() {
        let roots = trusted_roots();
        assert!(roots.len() >= 100, "{}", roots.len());
        let distinct: HashSet<_> = roots.iter().collect();
        assert_eq!(distinct.len(), roots.len());
        Upstream::new(&roots, None, Vec::new()).unwrap();
    }

    /// Every Windows machine comes with a few.
    #[cfg(windows)]
    #[test]
    fn reads_the_list_of_the_machine() {
        assert_ne!(administrator_roots().len(), 0);
    }

    /// There may be none, but asking has to work.
    #[cfg(target_os = "macos")]
    #[test]
    fn reads_the_settings_of_the_administrator() {
        for certificate in administrator_roots() {
            assert_ne!(certificate.len(), 0);
        }
    }

    #[test]
    fn a_timeout_is_called_one() {
        let target = Target::parse("api.example.test", 443).unwrap();
        for kind in [io::ErrorKind::WouldBlock, io::ErrorKind::TimedOut] {
            let refusal = unreachable(&target, &kind.into());
            let expected = "Could not connect to api.example.test: it took too long.";
            assert_eq!(refusal.detail, expected);
        }
    }

    #[test]
    fn does_not_connect_to_this_machine() {
        // A company proxy does not change that.
        let company = CompanyProxy::parse("http://127.0.0.1:9");
        let upstream = Upstream::new(&trusted_roots(), company, Vec::new()).unwrap();
        for host in ["127.0.0.1", "[::1]", "0.0.0.0"] {
            let target = Target::parse(host, 9).unwrap();
            let error = upstream.connect(&target, false).unwrap_err();
            assert_eq!(error.reason, Reason::LocalAddress, "{host}");
            let error = upstream.connect(&target, true).unwrap_err();
            assert_eq!(error.reason, Reason::Unreachable, "{host}");
        }
    }
}
