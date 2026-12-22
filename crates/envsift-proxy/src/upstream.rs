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

use crate::event::Reason;
use crate::hosts::{Target, is_local};
use crate::stream::Stream;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);

/// Where systems keep their trusted certificates, for the ones a company added.
///
/// Fixed paths on purpose. `SSL_CERT_FILE` would let whoever starts the command choose who may
/// receive the real keys.
const SYSTEM_BUNDLES: [&str; 5] = [
    "/etc/ssl/certs/ca-certificates.crt",
    "/etc/pki/ca-trust/extracted/pem/tls-ca-bundle.pem",
    "/etc/pki/tls/certs/ca-bundle.crt",
    "/etc/ssl/ca-bundle.pem",
    "/etc/ssl/cert.pem",
];

/// The certificates servers are checked against: Mozilla's list and the system's own.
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
        .filter(|certificate| seen.insert(certificate.clone()))
        .collect()
}

/// Opens connections to servers.
pub struct Upstream {
    config: Arc<ClientConfig>,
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
            resolve,
        })
    }

    /// Opens a TCP connection. Addresses of this machine only count when `allow_local`.
    pub fn connect(&self, target: &Target, allow_local: bool) -> Result<TcpStream, Refusal> {
        let fixed = self.resolve.iter().find(|(host, _)| *host == target.host);
        let addresses: Vec<SocketAddr> = match fixed {
            Some((_, address)) => vec![*address],
            None => (target.host.as_str(), target.port)
                .to_socket_addrs()
                .map_err(|error| unreachable(target, &error))?
                .collect(),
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
        let mut last = io::Error::from(io::ErrorKind::NotFound);
        for address in addresses.iter().filter(|address| allowed(address)) {
            match TcpStream::connect_timeout(address, CONNECT_TIMEOUT) {
                Ok(socket) => {
                    let _set = socket.set_nodelay(true);
                    return Ok(socket);
                }
                Err(error) => last = error,
            }
        }
        Err(unreachable(target, &last))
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

fn unreachable(target: &Target, error: &io::Error) -> Refusal {
    Refusal {
        reason: Reason::Unreachable,
        detail: format!("Could not connect to {target}: {error}."),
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
        Upstream::new(&roots, Vec::new()).unwrap();
    }

    #[test]
    fn does_not_connect_to_this_machine() {
        let upstream = Upstream::new(&trusted_roots(), Vec::new()).unwrap();
        for host in ["127.0.0.1", "[::1]", "0.0.0.0"] {
            let target = Target::parse(host, 9).unwrap();
            let error = upstream.connect(&target, false).unwrap_err();
            assert_eq!(error.reason, Reason::LocalAddress, "{host}");
            let error = upstream.connect(&target, true).unwrap_err();
            assert_eq!(error.reason, Reason::Unreachable, "{host}");
        }
    }
}
