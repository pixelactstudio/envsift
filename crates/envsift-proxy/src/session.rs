//! One connection from the program: where its requests may go, and passing them on.

use std::io::{self, Write as _};
use std::net::TcpStream;
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::Duration;

use rustls::server::{Accepted, Acceptor};

use crate::EventSink;
use crate::ca::Authority;
use crate::company::CompanyProxy;
use crate::event::{Action, Event, Reason};
use crate::hosts::{HostPattern, Target};
use crate::http::{self, Body, Framing, HeadError, Headers, Request, Response};
use crate::keys::{Findings, Keyring, Pair, Rewriter, Route, always};
use crate::live::{Live, Tracked};
use crate::stream::{Reader, Stream, is_timeout};
use crate::upstream::{Refusal, Upstream};
use crate::websocket::{Messages, Unreadable};

/// How long the first request may take. Later ones come when the program needs them.
const FIRST_REQUEST: Duration = Duration::from_secs(30);
/// A pause this long means that the other side may be waiting for bytes that are held back.
const PAUSE: Duration = Duration::from_millis(20);
/// How long to wait for the end of an upload after the server has answered.
const LATE_UPLOAD: Duration = Duration::from_secs(1);
/// Bodies up to this size are read first and sent together with the head.
const SMALL_BODY: u64 = 64 * 1024;
/// How much of a refused request is still read, so that the program gets to see the answer.
const LINGER_BYTES: usize = 1024 * 1024;
/// First byte of a TLS handshake.
const TLS_HANDSHAKE: u8 = 0x16;

/// What every connection of a run needs.
pub struct Shared {
    pub keys: Keyring,
    pub authority: Authority,
    pub upstream: Upstream,
    pub allow: Option<Vec<HostPattern>>,
    /// The `Proxy-Authorization` value of the started program.
    pub credentials: String,
    pub on_event: Option<EventSink>,
    pub live: Live,
}

impl Shared {
    fn report(&self, event: Event) {
        if let Some(on_event) = &self.on_event {
            on_event(event);
        }
    }

    /// Reports what became of the keys in a request, or in its answer.
    fn report_keys(&self, asked: &Asked, findings: &Findings, in_answer: bool) {
        for (reason, keys) in self.keys.summary(findings) {
            let action = match reason {
                _ if in_answer => Action::Hidden,
                None => Action::Swapped,
                Some(_) => Action::KeptFake,
            };
            let mut event = asked.event(action, reason);
            event.keys = keys;
            self.report(event);
        }
    }

    fn may_reach(&self, target: &Target) -> bool {
        self.allow
            .as_ref()
            .is_none_or(|hosts| hosts.iter().any(|host| host.covers(target)))
    }

    /// Addresses of this machine are only for hosts that someone named.
    fn may_be_local(&self, target: &Target) -> bool {
        let host = target.host.as_str();
        let allowed = self.allow.iter().flatten().any(|known| known.names(host));
        allowed || self.keys.names(host)
    }

    /// The company proxy, when unencrypted requests to `target` go through it. Never for one that
    /// may carry a real key, because the proxy could read it.
    fn plain_proxy(&self, target: &Target) -> Option<&CompanyProxy> {
        let company = self.upstream.company(target);
        company.filter(|_| !self.keys.route(target, false).takes_keys())
    }

    /// Whether the request comes from the started program.
    fn knows(&self, headers: &Headers) -> bool {
        let given = headers.single("proxy-authorization").unwrap_or_default();
        let expected = self.credentials.as_bytes();
        let differences = given
            .iter()
            .zip(expected)
            .fold(0, |differences, (given, expected)| {
                differences | (given ^ expected)
            });
        given.len() == expected.len() && differences == 0
    }
}

/// What a request asked for, for events.
struct Asked {
    host: String,
    method: String,
    path: String,
}

impl Asked {
    fn new(shared: &Shared, host: String, request: &Request) -> Self {
        // A path can hold a real key when the program got one from somewhere else.
        let path = request.target.split('?').next().unwrap_or_default();
        let mut path = path.as_bytes().to_vec();
        shared.keys.hide(&mut path, &mut Findings::default());
        Self {
            host,
            method: request.method.clone(),
            path: String::from_utf8_lossy(&path).into_owned(),
        }
    }

    fn event(&self, action: Action, reason: Option<Reason>) -> Event {
        let mut event = Event::new(self.host.clone(), action, reason);
        event.method.clone_from(&self.method);
        event.path.clone_from(&self.path);
        event
    }
}

/// Handles a connection until either side is done.
pub fn serve(shared: &Shared, socket: TcpStream) -> io::Result<()> {
    let _tracked = shared.live.track(&socket)?;
    socket.set_nodelay(true)?;
    let mut client = Reader::new(Stream::plain(socket));
    client.set_timeout(Some(FIRST_REQUEST))?;
    let request = match http::read_request(&mut client) {
        Ok(Some(request)) => request,
        Ok(None) => return Ok(()),
        Err(HeadError::Io(error)) => return Err(error),
        Err(HeadError::Invalid(why)) => return answer(client.stream(), 400, why),
    };
    if !shared.knows(&request.headers) {
        let why = "Only the program that EnvSift started may use this proxy.";
        return answer(client.stream(), 407, why);
    }
    client.set_timeout(None)?;
    if request.method == "CONNECT" {
        return tunnel(shared, client, &request);
    }
    let session = Session {
        shared,
        client,
        fixed: None,
        server: None,
    };
    session.run(Some(request))
}

/// Answers `CONNECT`: the program wants an encrypted connection to a host.
fn tunnel(shared: &Shared, mut client: Reader, request: &Request) -> io::Result<()> {
    let Some(target) = Target::parse(&request.target, 443) else {
        return answer(client.stream(), 400, "CONNECT needs a host and a port.");
    };
    let refused = |reason| {
        let mut event = Event::new(target.to_string(), Action::Refused, Some(reason));
        event.method.clone_from(&request.method);
        shared.report(event);
    };
    if !shared.may_reach(&target) {
        refused(Reason::HostNotAllowed);
        return answer(client.stream(), 403, &not_allowed(&target));
    }
    client
        .stream()
        .write_all(b"HTTP/1.1 200 Connection established\r\n\r\n")?;
    if client.available().is_empty() && client.fill()? == 0 {
        return Ok(());
    }
    if client.available().first() != Some(&TLS_HANDSHAKE) {
        let session = Session {
            shared,
            client,
            fixed: Some(Destination { target, tls: false }),
            server: None,
        };
        return session.run(None);
    }

    let (accepted, used) = read_hello(&mut client)?;
    let hello = accepted.client_hello();
    let other_name = hello
        .server_name()
        .is_some_and(|name| !name.eq_ignore_ascii_case(&target.host));
    let speaks_http1 = hello.alpn().is_none_or(|mut offered| {
        offered.any(|protocol| protocol == b"http/1.1" || protocol == b"http/1.0")
    });
    if other_name {
        refused(Reason::HostMismatch);
        client.stream().abort();
        return Ok(());
    }
    if !speaks_http1 {
        // Without a key at stake the connection can pass unread, for example gRPC.
        if shared.keys.route(&target, true).takes_keys() {
            refused(Reason::NeedsHttp2);
            client.stream().abort();
            return Ok(());
        }
        return pass_through(shared, client, &target).map_err(|error| {
            refused(error.reason);
            io::Error::other(error.detail)
        });
    }

    let config = shared
        .authority
        .server_config(&target.host)
        .map_err(io::Error::other)?;
    let mut socket = client.stream().socket().try_clone()?;
    let received = client.available()[used..].to_vec();
    let connection = match accepted.into_connection(config) {
        Ok(connection) => connection,
        Err((error, mut alert)) => {
            alert.write_all(&mut socket)?;
            return Err(io::Error::other(error));
        }
    };
    let stream = Stream::tls(socket, connection, received).inspect_err(|error| {
        let tls = error
            .get_ref()
            .and_then(|inner| inner.downcast_ref::<rustls::Error>());
        if matches!(tls, Some(rustls::Error::AlertReceived(_))) {
            refused(Reason::ProxyNotTrusted);
        }
    })?;
    let session = Session {
        shared,
        client: Reader::new(stream),
        fixed: Some(Destination { target, tls: true }),
        server: None,
    };
    session.run(None)
}

/// Reads the start of a TLS connection without answering it. Returns how many of the available
/// bytes it took.
fn read_hello(client: &mut Reader) -> io::Result<(Accepted, usize)> {
    let mut acceptor = Acceptor::default();
    let mut used = 0;
    loop {
        let mut rest = &client.available()[used..];
        if rest.is_empty() {
            if client.fill()? == 0 {
                return Err(io::ErrorKind::UnexpectedEof.into());
            }
            continue;
        }
        used += acceptor.read_tls(&mut rest)?;
        match acceptor.accept() {
            Ok(Some(accepted)) => return Ok((accepted, used)),
            Ok(None) => {}
            Err((error, mut alert)) => {
                alert.write_all(&mut client.stream().socket())?;
                return Err(io::Error::other(error));
            }
        }
    }
}

/// Connects the two sides without reading what they say.
fn pass_through(shared: &Shared, mut client: Reader, target: &Target) -> Result<(), Refusal> {
    let socket = shared
        .upstream
        .connect(target, shared.may_be_local(target))?;
    // Once both sides are connected, errors are theirs to deal with.
    if let Ok(_tracked) = shared.live.track(&socket) {
        let mut server = Reader::new(Stream::plain(socket));
        let _ended = both_ways(
            &mut client,
            &mut server,
            |client, to_server| copy_all(client, shared.keys.untouched(), to_server),
            |server, to_client| copy_all(server, shared.keys.untouched(), to_client),
        );
    }
    Ok(())
}

/// Runs `up` and `down` at the same time until both have ended. Each reads from one side and
/// writes to the other.
fn both_ways(
    client: &mut Reader,
    server: &mut Reader,
    up: impl FnOnce(&mut Reader, &Stream) -> Result<(), CopyError> + Send,
    down: impl FnOnce(&mut Reader, &Stream) -> Result<(), CopyError>,
) -> io::Result<()> {
    let to_client = Arc::clone(client.stream());
    let to_server = Arc::clone(server.stream());
    let abort = || {
        to_client.abort();
        to_server.abort();
    };
    thread::scope(|scope| {
        thread::Builder::new().spawn_scoped(scope, || match up(client, &to_server) {
            Err(CopyError::Unreadable) => abort(),
            _ => to_server.close(),
        })?;
        match down(server, &to_client) {
            Ok(()) => to_client.close(),
            Err(_) => abort(),
        }
        Ok(())
    })
}

/// Why a copy ended early.
enum CopyError {
    Read(io::Error),
    Write(io::Error),
    /// A WebSocket message cannot be checked for keys.
    Unreadable,
}

impl From<CopyError> for io::Error {
    fn from(error: CopyError) -> Self {
        match error {
            CopyError::Read(error) | CopyError::Write(error) => error,
            CopyError::Unreadable => Self::other(Reason::UnreadableMessage.explain()),
        }
    }
}

/// Reads the next piece of a body and tells whether there is more. With `hurry` it only waits for
/// a moment: `None` means that nothing came.
fn next_piece(
    from: &mut Reader,
    body: &mut Body,
    out: &mut Vec<u8>,
    hurry: bool,
) -> Result<Option<bool>, CopyError> {
    if hurry {
        from.set_timeout(Some(PAUSE)).map_err(CopyError::Read)?;
    }
    let result = body.next(from, out);
    if hurry {
        from.set_timeout(None).map_err(CopyError::Read)?;
    }
    match result {
        Err(error) if hurry && is_timeout(&error) => Ok(None),
        result => result.map(Some).map_err(CopyError::Read),
    }
}

/// Copies everything until the end of the connection. Every key that `rewriter` finds is
/// replaced.
fn copy_all(from: &mut Reader, rewriter: Rewriter<'_>, to: &Stream) -> Result<(), CopyError> {
    let mut body = Body::new(Framing::Close);
    copy(from, &mut body, rewriter, &mut |_| true, to, Framing::Close)
}

/// Copies WebSocket messages and reports the keys in them. With a `route` they go to a server and
/// get the real keys, without one they come back and lose them.
fn copy_messages(
    shared: &Shared,
    asked: &Asked,
    route: Option<&Route<'_>>,
    from: &mut Reader,
    to: &Stream,
) -> Result<(), CopyError> {
    let rewriter = route.map_or_else(|| shared.keys.hiding(), Route::body);
    let mut messages = Messages::new(rewriter);
    let mut body = Body::new(Framing::Close);
    let mut read = Vec::new();
    let mut wire = Vec::new();
    loop {
        read.clear();
        wire.clear();
        match next_piece(from, &mut body, &mut read, messages.holds_back())? {
            Some(true) => {}
            Some(false) => return Ok(()),
            None => messages.flush_idle(&mut wire),
        }
        let mut findings = Findings::default();
        let pushed = match route {
            Some(route) => messages.push(&read, &mut wire, &mut route.in_message(&mut findings)),
            None => messages.push(&read, &mut wire, &mut always(&mut findings)),
        };
        shared.report_keys(asked, &findings, route.is_none());
        if pushed == Err(Unreadable) {
            shared.report(asked.event(Action::Refused, Some(Reason::UnreadableMessage)));
            return Err(CopyError::Unreadable);
        }
        if !wire.is_empty() {
            to.write_all(&wire).map_err(CopyError::Write)?;
        }
    }
}

/// Copies a body to `to`, replacing keys on the way. `out` is its framing on the other side.
fn copy(
    from: &mut Reader,
    body: &mut Body,
    mut rewriter: Rewriter<'_>,
    decide: &mut dyn FnMut(&Pair) -> bool,
    to: &Stream,
    out: Framing,
) -> Result<(), CopyError> {
    let mut read = Vec::new();
    let mut piece = Vec::new();
    let mut wire = Vec::new();
    loop {
        read.clear();
        piece.clear();
        wire.clear();
        let more = next_piece(from, body, &mut read, rewriter.holds_back())?.unwrap_or_else(|| {
            rewriter.flush_idle(&mut piece);
            true
        });
        if more {
            if !read.is_empty() {
                rewriter.push(&read, &mut piece, decide);
            }
        } else {
            rewriter.finish(&mut piece, decide);
        }
        http::write_piece(out, &piece, &mut wire);
        if !more {
            http::write_end(out, &mut wire);
        }
        if !wire.is_empty() {
            to.write_all(&wire).map_err(CopyError::Write)?;
        }
        if !more {
            return Ok(());
        }
    }
}

/// Where a request goes, and whether the connection there is encrypted.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Destination {
    target: Target,
    tls: bool,
}

/// An open connection to a server.
struct Server<'a> {
    destination: Destination,
    reader: Reader,
    _tracked: Tracked<'a>,
}

/// Whether the program can send another request on the same connection.
enum Next {
    Request,
    Close,
}

/// How the answer to a request ended.
#[derive(Clone, Copy)]
enum Relayed {
    /// It was passed on. Tells which side can be used for another request.
    Done {
        client_open: bool,
        server_open: bool,
    },
    /// The connection now speaks another protocol.
    Upgraded,
    Refused(Reason),
}

/// The requests of one connection, one after the other.
struct Session<'a> {
    shared: &'a Shared,
    client: Reader,
    /// The destination of a tunnel. Without one, every request names its own.
    fixed: Option<Destination>,
    server: Option<Server<'a>>,
}

impl Session<'_> {
    fn run(mut self, mut first: Option<Request>) -> io::Result<()> {
        loop {
            let request = match first.take() {
                Some(request) => Ok(Some(request)),
                None => http::read_request(&mut self.client),
            };
            let result = match request {
                Ok(Some(request)) => self.exchange(request),
                Ok(None) => return Ok(()),
                Err(HeadError::Io(error)) => return Err(error),
                Err(HeadError::Invalid(why)) => {
                    answer(self.client.stream(), 400, why).map(|()| Next::Close)
                }
            };
            match result {
                Ok(Next::Request) => {}
                Ok(Next::Close) => break,
                Err(error) => {
                    // Not a proper goodbye: the answer may be incomplete.
                    self.client.stream().abort();
                    return Err(error);
                }
            }
        }
        self.client.stream().close();
        linger(&mut self.client);
        Ok(())
    }

    /// Passes one request on and its answer back.
    fn exchange(&mut self, mut request: Request) -> io::Result<Next> {
        let shared = self.shared;
        let destination = match self.destination(&mut request) {
            Ok(destination) => destination,
            Err((host, refusal)) => return self.refuse(&request, host, &refusal),
        };
        let host = destination.target.to_string();
        let framing = match http::request_framing(&mut request.headers) {
            Ok(framing) => framing,
            Err(why) => {
                let refusal = Refusal {
                    reason: Reason::BadRequest,
                    detail: sentence(why),
                };
                return self.refuse(&request, host, &refusal);
            }
        };

        let asked = Asked::new(shared, host.clone(), &request);
        let route = shared.keys.route(&destination.target, destination.tls);
        let mut memo = Memo::new(&request, route.takes_keys());
        memo.prepare(&mut request.headers);
        let mut findings = Findings::default();
        for (name, value) in request.headers.iter_mut() {
            route.header(name, value, &mut findings);
        }
        let mut line = route.target(&request.target, &mut findings);
        if !destination.tls {
            if let Some(proxy) = shared.plain_proxy(&destination.target) {
                // A proxy needs the whole address, as this one does.
                let address = format!("http://{}", destination.target.authority());
                line = [address.as_bytes(), line.as_slice()].concat();
                proxy.authorize(&mut request.headers);
                memo.through_company = true;
            }
        }
        let mut wire = request.to_bytes(&line);

        let small = match framing {
            Framing::None => true,
            Framing::Length(length) => length <= SMALL_BODY && !memo.expects_continue,
            Framing::Chunked | Framing::Close => false,
        };
        if small {
            let mut body = Body::new(framing);
            let mut read = Vec::new();
            while body.next(&mut self.client, &mut read)? {}
            let mut decide = route.in_body(&mut findings);
            let mut rewriter = route.body();
            rewriter.push(&read, &mut wire, &mut decide);
            rewriter.finish(&mut wire, &mut decide);
        }

        let reused = match self.connect(&destination) {
            Ok(reused) => reused,
            Err(refusal) => return self.refuse(&request, host, &refusal),
        };
        let relayed = if small {
            shared.report_keys(&asked, &findings, false);
            match self.send_small(&wire, &destination, reused, &memo, &asked) {
                Ok(relayed) => relayed,
                Err(SendError::Refused(refusal)) => {
                    return self.refuse(&request, host, &refusal);
                }
                Err(SendError::Broken(error)) => return Err(error),
            }
        } else {
            self.send_large(&wire, framing, &route, &memo, &asked, findings)?
        };
        self.finish(&request, &route, &memo, &asked, relayed)
    }

    /// Passes everything on after both sides have agreed on another protocol.
    fn switch(&mut self, route: &Route<'_>, memo: &Memo, asked: &Asked) -> io::Result<Next> {
        let shared = self.shared;
        let client = &mut self.client;
        let Some(server) = &mut self.server else {
            return Ok(Next::Close);
        };
        let server = &mut server.reader;
        if memo.takes_keys && memo.upgrade.as_deref() == Some("websocket") {
            both_ways(
                client,
                server,
                |client, to_server| copy_messages(shared, asked, Some(route), client, to_server),
                |server, to_client| copy_messages(shared, asked, None, server, to_client),
            )?;
        } else {
            both_ways(
                client,
                server,
                |client, to_server| copy_all(client, shared.keys.untouched(), to_server),
                |server, to_client| copy_all(server, shared.keys.hiding(), to_client),
            )?;
        }
        Ok(Next::Close)
    }

    /// Decides what happens to the connection after an answer.
    fn finish(
        &mut self,
        request: &Request,
        route: &Route<'_>,
        memo: &Memo,
        asked: &Asked,
        relayed: Relayed,
    ) -> io::Result<Next> {
        match relayed {
            Relayed::Done {
                client_open,
                server_open,
            } => {
                if !server_open {
                    self.server = None;
                }
                Ok(if client_open {
                    Next::Request
                } else {
                    Next::Close
                })
            }
            Relayed::Upgraded => self.switch(route, memo, asked),
            Relayed::Refused(reason) => {
                let refusal = Refusal {
                    reason,
                    detail: sentence(reason.explain()),
                };
                self.refuse(request, asked.host.clone(), &refusal)
            }
        }
    }

    /// Finds out where a request goes and puts its target into the form servers expect. An error
    /// comes with the host it is about.
    fn destination(&self, request: &mut Request) -> Result<Destination, (String, Refusal)> {
        let refuse = |host: String, reason, detail: String| Err((host, Refusal { reason, detail }));
        let absolute = split_url(&request.target);
        let Some(fixed) = &self.fixed else {
            let found = absolute.and_then(|(tls, authority, path)| {
                let target = Target::parse(authority, 80)?;
                (!tls).then(|| (target, authority.to_owned(), path))
            });
            let Some((target, authority, path)) = found else {
                let detail = "A proxy request needs a full http:// address.";
                return refuse(String::new(), Reason::BadRequest, detail.to_owned());
            };
            if !self.shared.may_reach(&target) {
                let detail = not_allowed(&target);
                return refuse(target.to_string(), Reason::HostNotAllowed, detail);
            }
            request.headers.set("Host", &authority);
            request.target = path;
            return Ok(Destination { target, tls: false });
        };

        let default_port = if fixed.tls { 443 } else { 80 };
        let is_fixed = |authority: &str| {
            Target::parse(authority, default_port).is_some_and(|target| target == fixed.target)
        };
        let host = request.headers.single("host");
        let same_host = match host.and_then(|host| std::str::from_utf8(host).ok()) {
            Some(host) => is_fixed(host),
            // Only HTTP/1.0 may leave it out.
            None => request.version == 0 && !request.headers.has("host"),
        };
        let same_url = match &absolute {
            Some((tls, authority, _)) => *tls == fixed.tls && is_fixed(authority),
            None => request.target.starts_with('/') || request.target == "*",
        };
        if !(same_host && same_url) {
            let host = fixed.target.to_string();
            let detail = format!("This connection is for {host}, but the request is not.");
            return refuse(host, Reason::HostMismatch, detail);
        }
        if let Some((_, _, path)) = absolute {
            request.target = path;
        }
        Ok(fixed.clone())
    }

    /// Makes sure that there is a connection to `destination`. Tells whether it was used before.
    fn connect(&mut self, destination: &Destination) -> Result<bool, Refusal> {
        if let Some(server) = &self.server {
            let reader = &server.reader;
            if server.destination == *destination
                && reader.available().is_empty()
                && reader.stream().is_idle()
            {
                return Ok(true);
            }
        }
        self.server = None;
        let shared = self.shared;
        let target = &destination.target;
        let local = shared.may_be_local(target);
        let socket = if destination.tls {
            shared.upstream.connect(target, local)?
        } else if let Some(proxy) = shared.plain_proxy(target) {
            proxy.open()?
        } else {
            shared.upstream.connect_directly(target, local)?
        };
        let tracked = shared.live.track(&socket).map_err(|error| Refusal {
            reason: Reason::Unreachable,
            detail: format!("The run has ended: {error}."),
        })?;
        let stream = if destination.tls {
            shared.upstream.encrypt(socket, target)?
        } else {
            Stream::plain(socket)
        };
        self.server = Some(Server {
            destination: destination.clone(),
            reader: Reader::new(stream),
            _tracked: tracked,
        });
        Ok(false)
    }

    /// Sends a request that is complete in `wire`.
    fn send_small(
        &mut self,
        wire: &[u8],
        destination: &Destination,
        mut reused: bool,
        memo: &Memo,
        asked: &Asked,
    ) -> Result<Relayed, SendError> {
        loop {
            let Some(server) = &mut self.server else {
                return Err(SendError::Broken(io::ErrorKind::NotConnected.into()));
            };
            let server = &mut server.reader;
            let sent = server.stream().write_all(wire).map_err(HeadError::Io);
            let error = match sent.and_then(|()| http::read_response(server)) {
                Ok(first) => {
                    let client = self.client.stream();
                    return relay(self.shared, server, client, first, memo, asked)
                        .map_err(SendError::Broken);
                }
                Err(error) => io::Error::from(error),
            };
            if !reused {
                return Err(SendError::Refused(Refusal {
                    reason: Reason::Unreachable,
                    detail: format!("{} did not answer: {error}.", destination.target),
                }));
            }
            if !memo.repeatable {
                // Only the program knows whether it may ask again.
                return Err(SendError::Broken(error));
            }
            // The server closed the connection just before the request arrived.
            self.server = None;
            reused = self.connect(destination).map_err(SendError::Refused)?;
        }
    }

    /// Sends a request while its body still comes in, and passes the answer back at the same
    /// time: a server may answer before it has read everything.
    fn send_large(
        &mut self,
        head: &[u8],
        framing: Framing,
        route: &Route<'_>,
        memo: &Memo,
        asked: &Asked,
        mut findings: Findings,
    ) -> io::Result<Relayed> {
        let shared = self.shared;
        let client = &mut self.client;
        let server = match &mut self.server {
            Some(server) => &mut server.reader,
            None => return Err(io::ErrorKind::NotConnected.into()),
        };
        let to_client = Arc::clone(client.stream());
        let to_server = Arc::clone(server.stream());
        to_server.write_all(head)?;
        let (done, uploaded) = mpsc::channel();
        thread::scope(|scope| {
            let upload_to = Arc::clone(&to_server);
            thread::Builder::new().spawn_scoped(scope, move || {
                let mut body = Body::new(framing);
                let sent = copy(
                    client,
                    &mut body,
                    route.body(),
                    &mut route.in_body(&mut findings),
                    &upload_to,
                    framing,
                );
                shared.report_keys(asked, &findings, false);
                match sent {
                    Ok(()) => {}
                    Err(CopyError::Read(_) | CopyError::Unreadable) => upload_to.abort(),
                    // The server has read enough. The program may only look at the answer once
                    // it has sent everything.
                    Err(CopyError::Write(_)) => {
                        let mut rest = Vec::new();
                        while matches!(body.next(client, &mut rest), Ok(true)) {
                            rest.clear();
                        }
                    }
                }
                // Nobody listens any more when the answer failed.
                let _told = done.send(());
            })?;
            let relayed = http::read_response(server)
                .map_err(io::Error::from)
                .and_then(|first| relay(shared, server, &to_client, first, memo, asked));
            match relayed {
                Ok(Relayed::Done { .. }) if uploaded.recv_timeout(LATE_UPLOAD).is_err() => {
                    to_client.close();
                    to_server.abort();
                    Ok(Relayed::Done {
                        client_open: false,
                        server_open: false,
                    })
                }
                Ok(relayed) => Ok(relayed),
                Err(error) => {
                    to_client.abort();
                    to_server.abort();
                    Err(error)
                }
            }
        })
    }

    /// Tells the program and the log that a request does not go out.
    fn refuse(&mut self, request: &Request, host: String, refusal: &Refusal) -> io::Result<Next> {
        self.server = None;
        let asked = Asked::new(self.shared, host, request);
        self.shared
            .report(asked.event(Action::Refused, Some(refusal.reason)));
        let status = match refusal.reason {
            Reason::BadRequest => 400,
            Reason::HostNotAllowed | Reason::LocalAddress => 403,
            Reason::HostMismatch => 421,
            _ => 502,
        };
        answer(self.client.stream(), status, &refusal.detail)?;
        Ok(Next::Close)
    }
}

/// Why a complete request got no answer.
enum SendError {
    /// The program can be told why.
    Refused(Refusal),
    /// The answer stopped halfway, or the program should decide what to do.
    Broken(io::Error),
}

/// What to remember of a request while its answer comes back.
struct Memo {
    method: String,
    version: u8,
    takes_keys: bool,
    /// Sending it twice does no harm.
    repeatable: bool,
    closes: bool,
    expects_continue: bool,
    /// The protocol the program wants to switch to.
    upgrade: Option<String>,
    /// The company proxy gets the request itself and not only a tunnel.
    through_company: bool,
}

impl Memo {
    fn new(request: &Request, takes_keys: bool) -> Self {
        let connection = request.headers.words("connection");
        let has = |word: &str| connection.iter().any(|known| known == word);
        let upgrade = request.headers.words("upgrade").join(", ");
        Self {
            method: request.method.clone(),
            version: request.version,
            takes_keys,
            repeatable: request.is_idempotent(),
            closes: request.version == 0 || has("close"),
            expects_continue: request.headers.has("expect"),
            // HTTP/2 would hide the requests that follow.
            upgrade: (has("upgrade") && !upgrade.is_empty() && !upgrade.contains("h2c"))
                .then_some(upgrade),
            through_company: false,
        }
    }

    /// Changes what must not be passed on, or would keep an answer from being checked.
    fn prepare(&self, headers: &mut Headers) {
        headers.remove_hop_by_hop();
        if let Some(protocol) = &self.upgrade {
            headers.set("Connection", "Upgrade");
            headers.set("Upgrade", protocol);
        }
        if self.takes_keys {
            headers.set("Accept-Encoding", "identity");
            // A key could come back in slices too small to recognize.
            headers.remove("range");
            headers.remove("if-range");
            headers.remove("sec-websocket-extensions");
        }
    }
}

/// Passes an answer back, starting with the head `first`. Real keys in it become fake again.
fn relay(
    shared: &Shared,
    server: &mut Reader,
    client: &Stream,
    first: Response,
    memo: &Memo,
    asked: &Asked,
) -> io::Result<Relayed> {
    let mut findings = Findings::default();
    let mut response = first;
    loop {
        if response.status == 407 && memo.through_company {
            // The program would take it for an answer of this proxy.
            return Ok(Relayed::Refused(Reason::CompanyProxy));
        }
        let framing =
            http::response_framing(&memo.method, &mut response).map_err(io::Error::other)?;
        let server_open = response.version == 1
            && framing != Framing::Close
            && !response
                .headers
                .words("connection")
                .iter()
                .any(|word| word == "close");
        let compressed = response
            .headers
            .words("content-encoding")
            .iter()
            .any(|word| word != "identity");
        if memo.takes_keys && compressed && framing != Framing::None {
            return Ok(Relayed::Refused(Reason::CompressedAnswer));
        }

        response.headers.remove_hop_by_hop();
        // An invitation to HTTP/3 leads past the proxy.
        response.headers.remove("alt-svc");
        shared.keys.hide(&mut response.reason, &mut findings);
        for (_, value) in response.headers.iter_mut() {
            shared.keys.hide(value, &mut findings);
        }

        if response.status == 101 {
            let Some(protocol) = &memo.upgrade else {
                return Err(io::Error::other("the server switched protocols unasked"));
            };
            response.headers.set("Connection", "Upgrade");
            response.headers.set("Upgrade", protocol);
            client.write_all(&response.to_bytes())?;
            shared.report_keys(asked, &findings, true);
            return Ok(Relayed::Upgraded);
        }
        if response.status < 200 {
            if memo.version == 1 {
                client.write_all(&response.to_bytes())?;
            }
            response = http::read_response(server).map_err(io::Error::from)?;
            continue;
        }

        let mut out = framing;
        if framing == Framing::Chunked {
            if memo.version == 0 {
                out = Framing::Close;
            } else {
                response.headers.set("Transfer-Encoding", "chunked");
            }
        }
        if out == Framing::Close {
            response.headers.remove("transfer-encoding");
        }
        let client_open = !memo.closes && out != Framing::Close;
        if !client_open {
            response.headers.set("Connection", "close");
        }
        client.write_all(&response.to_bytes())?;
        let copied = copy(
            server,
            &mut Body::new(framing),
            shared.keys.hiding(),
            &mut always(&mut findings),
            client,
            out,
        );
        shared.report_keys(asked, &findings, true);
        copied?;
        return Ok(Relayed::Done {
            client_open,
            server_open,
        });
    }
}

/// Splits `scheme://authority/path` into whether it is encrypted, the authority and the path
/// with the query.
fn split_url(url: &str) -> Option<(bool, &str, String)> {
    let (tls, rest) = match url.strip_prefix("https://") {
        Some(rest) => (true, rest),
        None => (false, url.strip_prefix("http://")?),
    };
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, path) = rest.split_at(end);
    let path = if path.starts_with('/') {
        path.to_owned()
    } else {
        format!("/{path}")
    };
    Some((tls, authority, path))
}

fn not_allowed(target: &Target) -> String {
    format!("{target} is not on the list of hosts this run may reach.")
}

/// Turns a sentence part into a sentence.
fn sentence(part: &str) -> String {
    let mut characters = part.chars();
    let first = characters.next().map(|first| first.to_ascii_uppercase());
    first.into_iter().chain(characters).chain(['.']).collect()
}

/// Answers in place of a server and announces the end of the connection.
fn answer(client: &Stream, status: u16, text: &str) -> io::Result<()> {
    let (name, extra) = match status {
        400 => ("Bad Request", ""),
        403 => ("Forbidden", ""),
        407 => (
            "Proxy Authentication Required",
            "Proxy-Authenticate: Basic realm=\"EnvSift\"\r\n",
        ),
        421 => ("Misdirected Request", ""),
        _ => ("Bad Gateway", ""),
    };
    let body = format!("EnvSift proxy: {text}\n");
    let mut out = Vec::new();
    write!(
        out,
        "HTTP/1.1 {status} {name}\r\nContent-Type: text/plain; charset=utf-8\r\n\
         Content-Length: {}\r\n{extra}Connection: close\r\n\r\n{body}",
        body.len()
    )?;
    client.write_all(&out)
}

/// Reads what the program is still sending for a moment. Closing at once could take the answer
/// away from it.
fn linger(client: &mut Reader) {
    if client.set_timeout(Some(LATE_UPLOAD)).is_err() {
        return;
    }
    let mut read = 0;
    while read < LINGER_BYTES {
        match client.fill() {
            Ok(0) | Err(_) => return,
            Ok(count) => read += count,
        }
        let all = client.available().len();
        client.consume(all);
    }
}
