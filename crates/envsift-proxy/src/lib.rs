//! A local proxy that lets a program work with keys it never sees.
//!
//! `envsift` starts a program with **fake keys** in its environment. The program's web requests
//! go through this proxy, on the same machine and only for this one run. The proxy puts the real
//! key into a request when, and only when, the request goes to a host that key belongs to. If
//! the program prints, encodes, reverses or uploads what it has, it gives away a fake.
//!
//! ```no_run
//! use envsift_proxy::{Plan, ProxyConfig, plan, start};
//!
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! # let real = String::new();
//! let mut command = std::process::Command::new("node");
//! let mut config = ProxyConfig::default();
//! match plan("STRIPE_SECRET_KEY", &real, &|_| None) {
//!     Plan::Fake(secret) => {
//!         command.env(&secret.name, &secret.fake);
//!         config.secrets.push(secret);
//!     }
//!     Plan::Keep(why) => eprintln!("{}", why.explain()),
//! }
//! let proxy = start(config)?;
//! let settings = proxy.child_env(&|name| std::env::var(name).ok());
//! command.arg("server.js").envs(settings).status()?;
//! proxy.stop();
//! # Ok(())
//! # }
//! ```
//!
//! # What it protects
//!
//! - The real key is never in the program's environment, memory, output or files. It exists in
//!   the proxy's memory and on its connection to the key's own host.
//! - **Only the right host.** The address the program connects to, the name in its TLS handshake
//!   and the `Host` of each request must agree, and the server must prove that name with a
//!   certificate from a public authority or from the machine's own list. That list is read from
//!   places that only an administrator can change: no environment variable can add an authority.
//! - **Nobody else picks the host.** Most hosts come from the provider rules, or from the key
//!   itself when it names its project. Some keys do not say where they belong, such as the newer
//!   Supabase keys and Shopify tokens, and the only hint is another variable like
//!   `SUPABASE_URL`. Whoever can write an env file could put a host of their own there, also one
//!   at the same provider. Such a host is listed in [`FakeSecret::asked_hosts`] and the key stays
//!   fake until a person has agreed and [`FakeSecret::approve`] was called with that exact host.
//!   When the variable changes later, the old approval no longer fits. Rules never contain a
//!   wildcard, because on a domain like `*.myshopify.com` every customer has a host.
//! - **Only the right place.** Each provider rule says where its key belongs, usually the
//!   `Authorization` header. A fake that shows up in the text of an issue, a file name or a
//!   deployed script stays fake, so it cannot be published in its real form. The same goes for
//!   WebSocket messages: a Discord bot logs in with a field called `token`, and only there its
//!   token becomes real.
//! - **Only encrypted.** Real keys are not put into plain HTTP requests, except to a local
//!   service the user named with `http://`.
//! - **It does not come back.** An answer that repeats the real key is changed back to the fake
//!   one, in the head and the body, also when it is percent-encoded, escaped, hex or base64.
//!   Answers from these hosts are requested uncompressed and in one piece, so that they can be
//!   checked; one that is compressed anyway is not passed on. WebSocket messages are checked the
//!   same way.
//! - **Only this program.** The proxy listens on the loopback address and asks for credentials
//!   that are made for the run. Its certificate authority also lives only as long as the run:
//!   the keys stay in memory and the certificate is in a private folder that is removed at the
//!   end. Nothing is added to the system's trusted certificates.
//! - The proxy does not connect to addresses of this machine or link, such as other local
//!   services or a cloud's metadata service, unless the host was named by the user.
//! - A company proxy is only used when [`ProxyConfig::company_proxy`] says so. It sees the names
//!   of hosts and, as without EnvSift, requests without encryption, but never one that may carry
//!   a real key.
//!
//! # What it does not protect
//!
//! - **Using** the key. The program can do everything the key allows at its own host. Use
//!   restricted keys, and keep live keys behind an approval.
//! - A program that can read the `.env` file, the memory of other processes, or change the
//!   `envsift` binary does not need the proxy. Keep agents away from those files as well.
//! - Keys that are never sent. A signature (AWS, webhooks, JWT) is computed inside the program,
//!   and databases do not speak HTTP. [`plan`] says so instead of handing out a fake that cannot
//!   work.
//! - A server that sends the key back in a form of its own, for example reversed, split up, or in
//!   data that the program unpacks itself. With base64, up to two characters at either end of the
//!   key can come through.
//! - Programs that ignore the proxy settings. They reach the provider with the fake key and are
//!   turned away, which is safe but does not work. See [`ProxyHandle::child_env`].
//! - Company proxies that ask for Kerberos or NTLM, or speak TLS or SOCKS themselves. They cannot
//!   be used.
//!
//! # How it works
//!
//! One thread per connection, and a second one while data flows in both directions. There is no
//! async runtime: a run has a handful of connections, and the time goes into waiting for the
//! network. Both sides speak HTTP/1.1. A connection on which the program insists on HTTP/2, such
//! as gRPC, passes through unread when none of the keys belongs to that host, and is refused
//! otherwise.
//!
//! A fake has the length of its key and the same punctuation (see [`fake_for`]). Every encoding
//! of the two is therefore equally long, and keys are replaced in place while the data streams.

#![forbid(unsafe_code)]

mod ca;
mod company;
mod event;
mod fake;
mod hosts;
mod http;
mod keys;
mod live;
mod session;
mod stream;
mod upstream;
mod websocket;

use std::fmt::Write as _;
use std::fs;
use std::io::{self, Write as _};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::path::{self, Path, PathBuf};
use std::sync::Arc;
use std::thread::{self, JoinHandle};
use std::time::Duration;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use rustls::pki_types::CertificateDer;
use tempfile::TempDir;

pub use crate::company::CompanyProxy;
pub use crate::event::{Action, Event, Reason};
pub use crate::fake::{AskedHost, FakeSecret, Plan, Unfaked, fake_for, is_fake, plan};
pub use crate::hosts::{is_host_of, without_tls};
pub use crate::keys::Places;

use crate::ca::{Authority, CaError};
use crate::hosts::HostPattern;
use crate::keys::{Key, Keyring};
use crate::live::Live;
use crate::session::Shared;
use crate::upstream::{Upstream, trusted_roots};

/// Receives events. Called from the proxy's threads, so it should return quickly.
pub type EventSink = Box<dyn Fn(Event) + Send + Sync>;

const USER: &str = "envsift";
/// Hosts the program should reach without the proxy: its own local services.
const DIRECT: [&str; 3] = ["localhost", "127.0.0.1", "::1"];
const CA_FILE: &str = "ca.pem";
const BUNDLE_FILE: &str = "bundle.pem";
/// Makes the `ws` package for Node.js, which discord.js and OpenAI's SDK use, go through the proxy.
///
/// Node's proxy settings cover `fetch`, `http`, `https` and `WebSocket`. `ws` opens its connections
/// itself. A request without its own `createConnection` uses the settings.
const NODE_HOOK: &str = include_str!("node-hook.cjs");
const NODE_HOOK_FILE: &str = "proxy-node-hook.cjs";

/// What to start the proxy with.
#[derive(Default)]
pub struct ProxyConfig {
    /// The keys, with the fakes the program has.
    pub secrets: Vec<FakeSecret>,
    /// The only hosts the program may reach through the proxy, for example `api.example.com` or
    /// `*.example.com`. `None` allows every host. The hosts of `secrets` are not added.
    pub allow_hosts: Option<Vec<String>>,
    /// The proxy that the network requires, once a person has agreed to use it.
    pub company_proxy: Option<CompanyProxy>,
    /// A folder for a small file that every Node.js process of the program loads. It stays after
    /// the run: a process that lives longer, such as a build daemon, still starts others with the
    /// same settings, and Node.js does not start without the file. `None`, or a folder that cannot
    /// be written, means that the `ws` package goes around the proxy.
    pub cache_dir: Option<PathBuf>,
    /// Told about swapped keys, keys that stayed fake and refused requests.
    pub on_event: Option<EventSink>,
    /// Stand-ins for real servers.
    #[doc(hidden)]
    pub testing: Testing,
}

/// Lets tests stand in for real servers. Whoever sets this decides who receives the real keys:
/// never fill it from anything outside the process.
#[doc(hidden)]
#[derive(Default)]
pub struct Testing {
    /// More trusted authorities, as DER certificates.
    pub roots: Vec<Vec<u8>>,
    /// Addresses to use for some hosts instead of asking DNS.
    pub resolve: Vec<(String, SocketAddr)>,
}

/// Certificates for stand-in servers in tests.
#[doc(hidden)]
pub mod testing {
    pub use crate::ca::{Authority, CaError};
}

/// The proxy could not start.
#[derive(Debug, thiserror::Error)]
pub enum ProxyError {
    /// The fake and the real key do not have the same shape.
    #[error("the fake value of {0} does not have the shape of the real one")]
    Fake(String),
    /// A host in the configuration is not a host.
    #[error("`{0}` is not a host name")]
    Host(String),
    /// The certificates could not be created.
    #[error(transparent)]
    Certificates(#[from] CaError),
    /// TLS could not be set up.
    #[error("could not set up TLS: {0}")]
    Tls(#[from] rustls::Error),
    /// The keys could not be prepared for searching.
    #[error("could not prepare the keys: {0}")]
    Keys(#[from] aho_corasick::BuildError),
    /// No random numbers.
    #[error("could not create the credentials of this run")]
    Random,
    /// The port or the certificate files could not be set up.
    #[error("could not start the proxy: {0}")]
    Io(#[from] io::Error),
}

/// A running proxy. Stops when dropped.
pub struct ProxyHandle {
    address: SocketAddr,
    token: String,
    folder: TempDir,
    node_hook: Option<PathBuf>,
    shared: Arc<Shared>,
    accepting: Option<JoinHandle<()>>,
}

/// Starts a proxy for one run of one program.
pub fn start(config: ProxyConfig) -> Result<ProxyHandle, ProxyError> {
    let keys = config
        .secrets
        .into_iter()
        .map(prepare)
        .collect::<Result<Vec<_>, _>>()?;
    let allow = config
        .allow_hosts
        .map(|hosts| {
            let hosts = hosts.iter().map(|host| pattern(host));
            hosts.collect::<Result<Vec<_>, _>>()
        })
        .transpose()?;

    let authority = Authority::new()?;
    let mut roots = trusted_roots();
    let folder = private_folder()?;
    let own = pem(authority.certificate());
    let mut bundle = own.clone();
    for root in &roots {
        bundle.push_str(&pem(root));
    }
    fs::write(folder.path().join(CA_FILE), own)?;
    fs::write(folder.path().join(BUNDLE_FILE), bundle)?;
    roots.extend(config.testing.roots.into_iter().map(CertificateDer::from));

    let token = token()?;
    let credentials = STANDARD.encode(format!("{USER}:{token}"));
    let shared = Arc::new(Shared {
        keys: Keyring::new(keys)?,
        authority,
        upstream: Upstream::new(&roots, config.company_proxy, config.testing.resolve)?,
        allow,
        credentials: format!("Basic {credentials}"),
        on_event: config.on_event,
        live: Live::default(),
    });

    let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
    let address = listener.local_addr()?;
    let accepting = {
        let shared = Arc::clone(&shared);
        thread::Builder::new()
            .name("envsift-proxy".to_owned())
            .spawn(move || accept(&listener, &shared))?
    };
    Ok(ProxyHandle {
        address,
        token,
        folder,
        node_hook: config.cache_dir.and_then(|cache| node_hook(&cache).ok()),
        shared,
        accepting: Some(accepting),
    })
}

impl ProxyHandle {
    /// Where the proxy listens.
    pub fn addr(&self) -> SocketAddr {
        self.address
    }

    /// The certificate of the run's authority (PEM). Removed when the proxy stops.
    pub fn ca_path(&self) -> PathBuf {
        self.folder.path().join(CA_FILE)
    }

    /// Settings that send a program's web requests through the proxy and make it trust the
    /// run's certificates. They come on top of the variables with the fake keys. `var` looks up
    /// what the program would get without them: `NODE_OPTIONS` is added to, not replaced.
    ///
    /// Covers curl, git, Node.js (22.21, 24 and later), Bun, Deno, Python, Ruby, Cargo, and on
    /// Linux also .NET, Go and Rust programs that use the system's certificates. Go only trusts
    /// the system's own list on macOS and Windows. PHP has no such settings. Java cannot be told
    /// the password of a proxy from outside the program. Python's `aiohttp`, and with it
    /// discord.py, only uses the proxy when the program passes it on.
    pub fn child_env(&self, var: &dyn Fn(&str) -> Option<String>) -> Vec<(String, String)> {
        let proxy = format!("http://{USER}:{}@{}", self.token, self.address);
        // A local service that takes a key has to be reached through the proxy.
        let mut direct = DIRECT.to_vec();
        direct.retain(|host| !self.shared.keys.names(host));
        let direct = direct.join(",");
        let file = |name| self.folder.path().join(name).to_string_lossy().into_owned();
        // Tools that add certificates to their own list get the authority alone. The others
        // replace their list, so theirs also has the usual authorities.
        let (own, bundle) = (file(CA_FILE), file(BUNDLE_FILE));
        let hook = self.node_hook.as_deref().and_then(Path::to_str);
        let node_options = hook.map(|hook| {
            let hook = format!("--require={}", node_quoted(hook));
            match var("NODE_OPTIONS") {
                Some(options) => format!("{options} {hook}"),
                None => hook,
            }
        });
        let mut settings = vec![
            ("HTTPS_PROXY", proxy.as_str()),
            ("https_proxy", proxy.as_str()),
            ("HTTP_PROXY", proxy.as_str()),
            ("http_proxy", proxy.as_str()),
            ("NO_PROXY", direct.as_str()),
            ("no_proxy", direct.as_str()),
            ("NODE_USE_ENV_PROXY", "1"),
            ("NODE_EXTRA_CA_CERTS", own.as_str()),
            ("DENO_CERT", own.as_str()),
            ("SSL_CERT_FILE", bundle.as_str()),
            ("REQUESTS_CA_BUNDLE", bundle.as_str()),
            ("CURL_CA_BUNDLE", bundle.as_str()),
            ("PIP_CERT", bundle.as_str()),
            ("AWS_CA_BUNDLE", bundle.as_str()),
            ("GIT_SSL_CAINFO", bundle.as_str()),
            ("CARGO_HTTP_CAINFO", bundle.as_str()),
        ];
        if let Some(options) = &node_options {
            settings.push(("NODE_OPTIONS", options.as_str()));
        }
        settings
            .into_iter()
            .map(|(name, value)| (name.to_owned(), value.to_owned()))
            .collect()
    }

    /// Closes every connection, forgets the keys and removes the certificate.
    pub fn stop(self) {
        drop(self);
    }
}

impl Drop for ProxyHandle {
    fn drop(&mut self) {
        self.shared.live.stop();
        // Wakes the thread that waits for connections, so that it sees the end.
        let _woken = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        if let Some(accepting) = self.accepting.take() {
            let _joined = accepting.join();
        }
    }
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    for socket in listener.incoming() {
        if shared.live.is_stopped() {
            return;
        }
        let Ok(socket) = socket else {
            // Out of file descriptors, most likely. Trying again at once would not help.
            thread::sleep(Duration::from_millis(20));
            continue;
        };
        let shared = Arc::clone(shared);
        // Errors end one connection; the program sees them there.
        let _started = thread::Builder::new()
            .name("envsift-proxy".to_owned())
            .spawn(move || {
                let _ended = session::serve(&shared, socket);
            });
    }
}

fn prepare(secret: FakeSecret) -> Result<Key, ProxyError> {
    let same_shape = secret.real.len() == secret.fake.len()
        && secret.real.len() >= keys::MIN_PATTERN
        && *secret.real != secret.fake
        && secret
            .real
            .bytes()
            .zip(secret.fake.bytes())
            .all(|(real, fake)| {
                real == fake || (real.is_ascii_alphanumeric() && fake.is_ascii_alphanumeric())
            });
    if !same_shape {
        return Err(ProxyError::Fake(secret.name));
    }
    let hosts = secret.hosts.iter().map(|host| pattern(host));
    let asked = secret.asked_hosts.iter().map(|asked| pattern(&asked.host));
    Ok(Key {
        hosts: hosts.collect::<Result<_, _>>()?,
        asked: asked.collect::<Result<_, _>>()?,
        name: secret.name,
        real: secret.real,
        fake: secret.fake,
        places: secret.places,
    })
}

fn pattern(host: &str) -> Result<HostPattern, ProxyError> {
    HostPattern::parse(host).ok_or_else(|| ProxyError::Host(host.to_owned()))
}

/// Puts the hook for Node.js into `folder`, unless it is there.
fn node_hook(folder: &Path) -> io::Result<PathBuf> {
    let path = path::absolute(folder)?.join(NODE_HOOK_FILE);
    if fs::read(&path).ok().as_deref() != Some(NODE_HOOK.as_bytes()) {
        fs::create_dir_all(folder)?;
        // Another run may load the file at this moment, so it is replaced as a whole.
        let mut file = tempfile::NamedTempFile::new_in(folder)?;
        file.write_all(NODE_HOOK.as_bytes())?;
        file.persist(&path)?;
    }
    Ok(path)
}

/// A path the way `NODE_OPTIONS` needs it. Only with quotes when it has to be, because some tools
/// split the variable themselves and do not know them.
fn node_quoted(path: &str) -> String {
    let path = if cfg!(windows) {
        path.replace('\\', "/")
    } else {
        path.replace('\\', "\\\\")
    };
    if path.contains([' ', '"', '\\']) {
        format!("\"{}\"", path.replace('"', "\\\""))
    } else {
        path
    }
}

/// A folder that only this user can open.
fn private_folder() -> io::Result<TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix("envsift-proxy-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        builder.permissions(fs::Permissions::from_mode(0o700));
    }
    builder.tempdir()
}

fn token() -> Result<String, ProxyError> {
    let mut bytes = [0u8; 16];
    getrandom::fill(&mut bytes).map_err(|_| ProxyError::Random)?;
    let mut token = String::new();
    for byte in bytes {
        // Writing to a string cannot fail.
        let _ = write!(token, "{byte:02x}");
    }
    Ok(token)
}

fn pem(certificate: &CertificateDer<'_>) -> String {
    let encoded = STANDARD.encode(certificate);
    let mut out = "-----BEGIN CERTIFICATE-----\n".to_owned();
    let mut rest = encoded.as_str();
    while !rest.is_empty() {
        let (line, after) = rest.split_at(rest.len().min(64));
        out.push_str(line);
        out.push('\n');
        rest = after;
    }
    out.push_str("-----END CERTIFICATE-----\n");
    out
}

#[cfg(test)]
mod tests {
    use rustls::pki_types::pem::PemObject as _;

    use super::*;

    const REAL: &str = "first-secret-value-1234567890";

    fn secret() -> FakeSecret {
        FakeSecret::new("KEY", REAL, vec!["api.example.test".to_owned()]).unwrap()
    }

    fn start_with(secret: FakeSecret) -> Result<ProxyHandle, ProxyError> {
        start(ProxyConfig {
            secrets: vec![secret],
            ..ProxyConfig::default()
        })
    }

    #[test]
    fn the_program_gets_settings_but_no_key() {
        let proxy = start_with(secret()).unwrap();
        let env = proxy.child_env(&|_| None);
        let get = |name: &str| {
            let found = env.iter().find(|(known, _)| known == name);
            found.map(|(_, value)| value.as_str()).unwrap()
        };
        assert!(env.iter().all(|(_, value)| !value.contains(REAL)));
        let ending = format!("@{}", proxy.addr());
        assert!(get("HTTPS_PROXY").starts_with("http://envsift:"));
        assert!(get("https_proxy").ends_with(&ending));
        assert!(proxy.addr().ip().is_loopback());

        let count = |name: &str| {
            CertificateDer::pem_file_iter(get(name))
                .unwrap()
                .map(Result::unwrap)
                .count()
        };
        assert_eq!(count("NODE_EXTRA_CA_CERTS"), 1);
        assert!(count("SSL_CERT_FILE") > 100, "the usual authorities stay");
    }

    #[test]
    fn node_programs_load_a_file_that_outlives_the_run() {
        let cache = tempfile::tempdir().unwrap();
        let options = |cache_dir: Option<PathBuf>, before: Option<&str>| {
            let proxy = start(ProxyConfig {
                cache_dir,
                ..ProxyConfig::default()
            });
            let var = |name: &str| before.filter(|_| name == "NODE_OPTIONS").map(str::to_owned);
            let env = proxy.unwrap().child_env(&var);
            let mut env = env.into_iter();
            env.find(|(name, _)| name == "NODE_OPTIONS")
                .map(|(_, value)| value)
        };
        let folder = cache.path().join("en v");
        let hook = folder.join(NODE_HOOK_FILE);
        let flag = format!("--require={}", node_quoted(&hook.to_string_lossy()));
        assert_eq!(options(Some(folder.clone()), None), Some(flag.clone()));
        let both = options(Some(folder), Some("--no-warnings"));
        assert_eq!(both, Some(format!("--no-warnings {flag}")));
        assert_eq!(fs::read_to_string(&hook).unwrap(), NODE_HOOK);

        // Without a place for it, nothing is loaded and nothing fails.
        assert_eq!(options(None, Some("--no-warnings")), None);
        assert_eq!(options(Some(hook), None), None);
    }

    #[test]
    fn quotes_paths_for_node_only_when_needed() {
        assert_eq!(node_quoted("/home/ann/x.cjs"), "/home/ann/x.cjs");
        assert_eq!(node_quoted("/a b/x.cjs"), "\"/a b/x.cjs\"");
        assert_eq!(node_quoted("/a\"b/x.cjs"), "\"/a\\\"b/x.cjs\"");
        let backslash = if cfg!(windows) { "C:/x" } else { "\"C:\\\\x\"" };
        assert_eq!(node_quoted("C:\\x"), backslash);
    }

    #[test]
    fn stopping_removes_the_certificate_and_closes_the_port() {
        let proxy = start_with(secret()).unwrap();
        let (address, certificate) = (proxy.addr(), proxy.ca_path());
        assert!(certificate.is_file());
        proxy.stop();
        assert!(!certificate.exists());
        assert!(!certificate.parent().unwrap().exists());
        assert!(TcpStream::connect(address).is_err());
    }

    #[cfg(unix)]
    #[test]
    fn other_users_cannot_open_the_folder() {
        use std::os::unix::fs::PermissionsExt as _;
        let proxy = start_with(secret()).unwrap();
        let folder = proxy.ca_path().parent().unwrap().to_owned();
        let mode = fs::metadata(folder).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
    }

    #[test]
    fn refuses_fakes_that_do_not_fit() {
        for fake in [REAL, "short", "first_secret_value_1234567890"] {
            let mut secret = secret();
            secret.fake = fake.to_owned();
            let result = start_with(secret);
            assert!(matches!(result, Err(ProxyError::Fake(_))), "{fake}");
        }
        let mut secret = secret();
        secret
            .hosts
            .push("https://api.example.test/path".to_owned());
        assert!(matches!(start_with(secret), Err(ProxyError::Host(_))));
    }
}
