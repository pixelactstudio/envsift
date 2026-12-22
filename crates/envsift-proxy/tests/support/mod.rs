//! A server that says back what it got, a proxy in front of it, and a client that speaks through
//! the proxy.

#![allow(dead_code)]

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use aws_lc_rs::digest::{SHA1_FOR_LEGACY_USE_ONLY, digest};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use envsift_proxy::testing::Authority;
use envsift_proxy::{
    Action, Event, FakeSecret, Places, ProxyConfig, ProxyHandle, Reason, Testing, start,
};
use rustls::pki_types::pem::PemObject as _;
use rustls::pki_types::{CertificateDer, ServerName};
use rustls::server::Acceptor;
use rustls::{ClientConfig, ClientConnection, RootCertStore, StreamOwned};
use tempfile::TempDir;

/// The host the key belongs to.
pub const HOST: &str = "api.provider.test";
/// A host that has nothing to do with the key.
pub const OTHER: &str = "other.test";
/// How long the server pauses in `/events`.
pub const PAUSE: Duration = Duration::from_secs(3);

/// What the server wants to hear before it acts as a company proxy.
pub const COMPANY_USER: &str = "ann:secret";
const COMPANY_REFUSAL: &[u8] = b"HTTP/1.1 407 Who are you\r\nContent-Length: 4\r\n\r\nstop";

const WAIT: Duration = Duration::from_secs(20);

trait Duplex: Read + Write + Send {}
impl<T: Read + Write + Send> Duplex for T {}

/// Answers over TLS and in plain text on the same port. It is also a company proxy that takes
/// every tunnel to itself.
pub struct Server {
    pub address: SocketAddr,
    pub authority: Arc<Authority>,
    requests: Arc<Mutex<Vec<String>>>,
}

impl Server {
    pub fn start() -> Self {
        let authority = Arc::new(Authority::new().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let server = Self {
            address: listener.local_addr().unwrap(),
            authority: Arc::clone(&authority),
            requests: Arc::clone(&requests),
        };
        thread::spawn(move || {
            for socket in listener.incoming().flatten() {
                let (authority, requests) = (Arc::clone(&authority), Arc::clone(&requests));
                thread::spawn(move || {
                    if let Some(stream) = accept(socket, &authority, &requests) {
                        // A client that leaves early ends the conversation.
                        let _ended = converse(stream, &requests);
                    }
                });
            }
        });
        server
    }

    /// Every request so far, head and body.
    pub fn requests(&self) -> Vec<String> {
        self.requests.lock().unwrap().clone()
    }

    /// The only request so far.
    pub fn request(&self) -> String {
        let requests = self.requests();
        assert_eq!(requests.len(), 1, "{requests:#?}");
        requests[0].clone()
    }
}

fn is_company_user(head: &str) -> bool {
    let user = format!("Basic {}", STANDARD.encode(COMPANY_USER));
    header(head, "proxy-authorization") == Some(user)
}

fn accept(
    mut socket: TcpStream,
    authority: &Authority,
    requests: &Mutex<Vec<String>>,
) -> Option<Box<dyn Duplex>> {
    socket.set_nodelay(true).ok()?;
    let mut first = [0u8; 7];
    let mut read = socket.peek(&mut first).ok()?;
    if &first == b"CONNECT" {
        let head = read_bytes(&mut socket);
        let known = is_company_user(&head);
        requests.lock().unwrap().push(head);
        if !known {
            socket.write_all(COMPANY_REFUSAL).ok()?;
            return None;
        }
        socket.write_all(b"HTTP/1.1 200 OK\r\n\r\n").ok()?;
        read = socket.peek(&mut first).ok()?;
    }
    if read == 0 {
        return None;
    }
    if first[0] != 0x16 {
        return Some(Box::new(socket));
    }
    let mut acceptor = Acceptor::default();
    let accepted = loop {
        acceptor.read_tls(&mut socket).ok()?;
        if let Some(accepted) = acceptor.accept().ok()? {
            break accepted;
        }
    };
    let host = accepted.client_hello().server_name()?.to_owned();
    let mut config = (*authority.server_config(&host).ok()?).clone();
    // Accept any protocol, so that a test can see an HTTP/2 client get through.
    config.alpn_protocols.clear();
    let connection = accepted.into_connection(Arc::new(config)).ok()?;
    Some(Box::new(StreamOwned::new(connection, socket)))
}

#[allow(clippy::too_many_lines)]
fn converse(stream: Box<dyn Duplex>, requests: &Mutex<Vec<String>>) -> std::io::Result<()> {
    let mut stream = BufReader::new(stream);
    loop {
        let head = read_head(&mut stream)?;
        if head.is_empty() {
            return Ok(());
        }
        let path = head.split(' ').nth(1).unwrap_or_default().to_owned();
        let path = path.split('?').next().unwrap_or_default();
        if path == "/early" {
            // Before the body has arrived.
            requests.lock().unwrap().push(head);
            stream.get_mut().write_all(
                b"HTTP/1.1 413 Too Large\r\nContent-Length: 4\r\nConnection: close\r\n\r\nstop",
            )?;
            stream.get_mut().flush()?;
            return std::io::copy(&mut stream, &mut std::io::sink()).map(drop);
        }
        if header(&head, "expect").is_some() {
            stream
                .get_mut()
                .write_all(b"HTTP/1.1 100 Continue\r\n\r\n")?;
            stream.get_mut().flush()?;
        }
        let body = read_body(&mut stream, &head, false)?;
        let request = format!("{head}{}", String::from_utf8_lossy(&body));
        requests.lock().unwrap().push(request.clone());
        let out = stream.get_mut();
        if path.starts_with("http://") && !is_company_user(&head) {
            out.write_all(COMPANY_REFUSAL)?;
            return out.flush();
        }
        let length = request.len();
        match path {
            "/chunked" => {
                out.write_all(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n")?;
                for piece in request.as_bytes().chunks(7) {
                    write!(out, "{:x}\r\n", piece.len())?;
                    out.write_all(piece)?;
                    out.write_all(b"\r\n")?;
                    out.flush()?;
                }
                out.write_all(b"0\r\n\r\n")?;
            }
            "/close" => {
                write!(out, "HTTP/1.1 200 OK\r\n\r\n{request}")?;
                return out.flush();
            }
            "/events" => {
                // The first event ends like the start of a key.
                out.write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n6\r\nfirst \r\n1\r\ns\r\n",
                )?;
                out.flush()?;
                thread::sleep(PAUSE);
                out.write_all(b"6\r\nsecond\r\n0\r\n\r\n")?;
            }
            "/gzip" => {
                write!(
                    out,
                    "HTTP/1.1 200 OK\r\nContent-Encoding: gzip\r\nContent-Length: {length}\r\n\r\n\
                     {request}"
                )?;
            }
            "/socket" => {
                let mut key = header(&head, "sec-websocket-key").unwrap_or_default();
                key.push_str("258EAFA5-E914-47DA-95CA-C5AB0DC85B11");
                let key = digest(&SHA1_FOR_LEGACY_USE_ONLY, key.as_bytes());
                let accept = STANDARD.encode(key);
                write!(
                    out,
                    "HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\
                     Upgrade: websocket\r\nSec-WebSocket-Accept: {accept}\r\n\r\n"
                )?;
                out.flush()?;
                while let Some(message) = read_message(&mut stream)? {
                    requests.lock().unwrap().push(message.clone());
                    stream
                        .get_mut()
                        .write_all(&message_frame(&message, false))?;
                    stream.get_mut().flush()?;
                }
                return Ok(());
            }
            "/raw" => {
                out.write_all(
                    b"HTTP/1.1 101 Switching Protocols\r\nConnection: Upgrade\r\n\
                      Upgrade: raw\r\n\r\n",
                )?;
                out.flush()?;
                let mut buffer = [0u8; 1024];
                loop {
                    let read = stream.read(&mut buffer)?;
                    if read == 0 {
                        return Ok(());
                    }
                    stream.get_mut().write_all(&buffer[..read])?;
                    stream.get_mut().flush()?;
                }
            }
            _ => {
                let authorization = header(&head, "authorization").unwrap_or_default();
                write!(
                    out,
                    "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nX-Seen: {authorization}\r\n\r\n\
                     {request}"
                )?;
            }
        }
        stream.get_mut().flush()?;
        if path == "/bye" {
            // Without a word, as servers do with connections that were idle for too long.
            return Ok(());
        }
    }
}

fn read_head(stream: &mut impl BufRead) -> std::io::Result<String> {
    let mut head = String::new();
    while !head.ends_with("\r\n\r\n") {
        if stream.read_line(&mut head)? == 0 {
            break;
        }
    }
    Ok(head)
}

/// Reads a head byte by byte, so that nothing of what follows is lost.
fn read_bytes(stream: &mut impl Read) -> String {
    let mut head = Vec::new();
    let mut byte = [0u8; 1];
    while !head.ends_with(b"\r\n\r\n") && stream.read(&mut byte).unwrap_or_default() == 1 {
        head.push(byte[0]);
    }
    String::from_utf8(head).unwrap()
}

/// A WebSocket text message in one frame. Clients have to use a mask.
pub fn message_frame(text: &str, mask: bool) -> Vec<u8> {
    let length = u8::try_from(text.len()).unwrap();
    assert!(length < 126);
    let mut frame = vec![0x81, length];
    let mut content = text.as_bytes().to_vec();
    if mask {
        frame[1] |= 0x80;
        frame.extend([1, 2, 3, 4]);
        for (index, byte) in content.iter_mut().enumerate() {
            *byte ^= frame[2 + index % 4];
        }
    }
    frame.append(&mut content);
    frame
}

/// Reads a short WebSocket text message. `None` when the other side is done.
fn read_message(stream: &mut impl Read) -> std::io::Result<Option<String>> {
    let mut start = [0u8; 2];
    stream.read_exact(&mut start)?;
    if start[0] != 0x81 {
        return Ok(None);
    }
    let mut mask = [0u8; 4];
    if start[1] & 0x80 != 0 {
        stream.read_exact(&mut mask)?;
    }
    let mut content = vec![0u8; usize::from(start[1] & 0x7f)];
    stream.read_exact(&mut content)?;
    for (byte, mask) in content.iter_mut().zip(mask.iter().cycle()) {
        *byte ^= mask;
    }
    Ok(Some(String::from_utf8(content).unwrap()))
}

/// The value of a header, by lowercase name.
pub fn header(head: &str, name: &str) -> Option<String> {
    head.lines().find_map(|line| {
        let (known, value) = line.split_once(':')?;
        known
            .eq_ignore_ascii_case(name)
            .then(|| value.trim().to_owned())
    })
}

fn read_body(stream: &mut impl BufRead, head: &str, until_close: bool) -> std::io::Result<Vec<u8>> {
    let mut body = Vec::new();
    if header(head, "transfer-encoding").is_some() {
        loop {
            let mut line = String::new();
            stream.read_line(&mut line)?;
            let size = usize::from_str_radix(line.trim(), 16).unwrap_or_default();
            let mut chunk = vec![0u8; size + 2];
            stream.read_exact(&mut chunk)?;
            if size == 0 {
                break;
            }
            body.extend_from_slice(&chunk[..size]);
        }
    } else if let Some(length) = header(head, "content-length") {
        body = vec![0u8; length.parse().unwrap()];
        stream.read_exact(&mut body)?;
    } else if until_close {
        stream.read_to_end(&mut body)?;
    }
    Ok(body)
}

/// A server, a proxy with one key for [`HOST`], and what the proxy reported.
pub struct Lab {
    pub server: Server,
    pub proxy: ProxyHandle,
    pub real: String,
    pub fake: String,
    events: Arc<Mutex<Vec<Event>>>,
    _cache: TempDir,
}

impl Lab {
    /// With the key allowed in the `Authorization` header only.
    pub fn new() -> Self {
        Self::with(Places::from_rule(&[]), None, true)
    }

    /// With the key allowed everywhere in a request.
    pub fn anywhere() -> Self {
        Self::with(Places::anywhere(), None, true)
    }

    pub fn with(places: Places, allow_hosts: Option<Vec<String>>, trusted: bool) -> Self {
        Self::changed(trusted, |config, _| {
            config.secrets[0].places = places;
            config.allow_hosts = allow_hosts;
        })
    }

    /// With a key for [`HOST`] and settings that `change` can adjust. It also gets the server's
    /// address.
    pub fn changed(trusted: bool, change: impl FnOnce(&mut ProxyConfig, SocketAddr)) -> Self {
        let server = Server::start();
        let real = format!("sk_live_{}/{}+==", "aB3dE6gH9jK2mN5p", "Q8sT1vW4yZ7bC0eF");
        let secret = FakeSecret::new("PROVIDER_KEY", &real, vec![HOST.to_owned()]).unwrap();
        let fake = secret.fake.clone();
        let events = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&events);
        let roots = if trusted {
            vec![server.authority.certificate().to_vec()]
        } else {
            Vec::new()
        };
        let cache = tempfile::tempdir().unwrap();
        let mut config = ProxyConfig {
            secrets: vec![secret],
            cache_dir: Some(cache.path().to_owned()),
            on_event: Some(Box::new(move |event| sink.lock().unwrap().push(event))),
            testing: Testing {
                roots,
                resolve: vec![
                    (HOST.to_owned(), server.address),
                    (OTHER.to_owned(), server.address),
                ],
            },
            ..ProxyConfig::default()
        };
        change(&mut config, server.address);
        Self {
            server,
            proxy: start(config).unwrap(),
            real,
            fake,
            events,
            _cache: cache,
        }
    }

    /// Waits for an event of this kind.
    pub fn event(&self, action: Action, reason: Option<Reason>) -> Event {
        let deadline = Instant::now() + WAIT;
        loop {
            let events = self.events();
            let found = events
                .iter()
                .find(|event| event.action == action && event.reason == reason);
            if let Some(event) = found {
                return event.clone();
            }
            assert!(
                Instant::now() < deadline,
                "{action:?} {reason:?}: {events:#?}"
            );
            thread::sleep(Duration::from_millis(10));
        }
    }

    pub fn events(&self) -> Vec<Event> {
        self.events.lock().unwrap().clone()
    }

    /// The value of a setting for the program.
    pub fn setting(&self, name: &str) -> String {
        let env = self.proxy.child_env(&|_| None);
        let found = env.into_iter().find(|(known, _)| known == name);
        found.unwrap().1
    }

    /// The `Proxy-Authorization` header a program sends.
    pub fn credentials(&self) -> String {
        let url = self.setting("HTTPS_PROXY");
        let user = url.strip_prefix("http://").unwrap();
        let user = user.split('@').next().unwrap();
        format!("Proxy-Authorization: Basic {}\r\n", STANDARD.encode(user))
    }

    /// Sends bytes to the proxy itself and reads the head of the answer.
    pub fn ask_proxy(&self, request: &str) -> (TcpStream, String) {
        let mut socket = TcpStream::connect(self.proxy.addr()).unwrap();
        socket.set_read_timeout(Some(WAIT)).unwrap();
        socket.write_all(request.as_bytes()).unwrap();
        let head = read_bytes(&mut socket);
        (socket, head)
    }

    /// Asks the proxy for a tunnel to `target`.
    pub fn tunnel(&self, target: &str) -> (TcpStream, String) {
        let credentials = self.credentials();
        self.ask_proxy(&format!(
            "CONNECT {target} HTTP/1.1\r\nHost: {target}\r\n{credentials}\r\n"
        ))
    }

    /// Connects to `host` through the proxy, as a program with the proxy's settings does.
    pub fn client(&self, host: &str) -> Client {
        let (socket, answer) = self.tunnel(&format!("{host}:443"));
        assert!(answer.starts_with("HTTP/1.1 200"), "{answer}");
        let root = CertificateDer::from_pem_file(self.setting("NODE_EXTRA_CA_CERTS")).unwrap();
        Client::start(socket, host, root, &[b"http/1.1"]).unwrap()
    }
}

/// An encrypted connection of a program.
pub struct Client(BufReader<StreamOwned<ClientConnection, TcpStream>>);

/// What came back for a request.
#[derive(Debug)]
pub struct Answer {
    pub status: u16,
    pub head: String,
    pub body: String,
}

impl Client {
    /// Runs the handshake, trusting only `root`.
    pub fn start(
        mut socket: TcpStream,
        name: &str,
        root: CertificateDer<'static>,
        protocols: &[&[u8]],
    ) -> std::io::Result<Self> {
        let mut roots = RootCertStore::empty();
        roots.add(root).unwrap();
        let provider = Arc::new(rustls::crypto::aws_lc_rs::default_provider());
        let mut config = ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_root_certificates(roots)
            .with_no_client_auth();
        config.alpn_protocols = protocols.iter().map(|name| name.to_vec()).collect();
        let name = ServerName::try_from(name.to_owned()).unwrap();
        let mut connection = ClientConnection::new(Arc::new(config), name).unwrap();
        while connection.is_handshaking() {
            connection.complete_io(&mut socket)?;
        }
        let stream = StreamOwned::new(connection, socket);
        Ok(Self(BufReader::new(stream)))
    }

    pub fn send(&mut self, bytes: &[u8]) {
        self.0.get_mut().write_all(bytes).unwrap();
        self.0.get_mut().flush().unwrap();
    }

    /// Sends a `GET` with the given header lines.
    pub fn get(&mut self, host: &str, path: &str, headers: &str) -> Answer {
        self.send(format!("GET {path} HTTP/1.1\r\nHost: {host}\r\n{headers}\r\n").as_bytes());
        self.answer()
    }

    /// Sends a `POST` with a body of known length.
    pub fn post(&mut self, host: &str, path: &str, headers: &str, body: &str) -> Answer {
        let length = body.len();
        let head = format!(
            "POST {path} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {length}\r\n{headers}\r\n"
        );
        self.send(format!("{head}{body}").as_bytes());
        self.answer()
    }

    pub fn head(&mut self) -> String {
        read_head(&mut self.0).unwrap()
    }

    pub fn answer(&mut self) -> Answer {
        let head = self.head();
        let body = read_body(&mut self.0, &head, true).unwrap();
        Answer {
            status: head
                .split(' ')
                .nth(1)
                .and_then(|status| status.parse().ok())
                .unwrap_or_default(),
            head,
            body: String::from_utf8(body).unwrap(),
        }
    }

    /// Reads the next WebSocket message.
    pub fn message(&mut self) -> String {
        read_message(&mut self.0).unwrap().unwrap()
    }

    /// Reads exactly `count` bytes.
    pub fn read(&mut self, count: usize) -> String {
        let mut bytes = vec![0u8; count];
        self.0.read_exact(&mut bytes).unwrap();
        String::from_utf8(bytes).unwrap()
    }

    /// Whether the other side has ended the connection.
    pub fn is_over(&mut self) -> bool {
        !matches!(self.0.read(&mut [0u8; 1]), Ok(1..))
    }
}
