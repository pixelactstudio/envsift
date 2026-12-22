//! Just enough HTTP/1.1 to pass messages on without two readings of the same bytes.
//!
//! Heads are parsed by `httparse`, checked, and written out again from the parsed form. A message
//! whose length is unclear is refused, so nothing can hide a second request inside a first one.

use std::io;

use crate::stream::Reader;

/// Largest request or response head, and largest trailer section.
const MAX_HEAD: usize = 128 * 1024;
const MAX_HEADERS: usize = 256;
/// Longest line that announces a chunk.
const MAX_CHUNK_LINE: usize = 4096;

/// A message could not be read.
#[derive(Debug)]
pub enum HeadError {
    /// The connection failed.
    Io(io::Error),
    /// The message breaks the rules of HTTP.
    Invalid(&'static str),
}

impl From<io::Error> for HeadError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

impl From<HeadError> for io::Error {
    fn from(error: HeadError) -> Self {
        match error {
            HeadError::Io(error) => error,
            HeadError::Invalid(why) => Self::new(io::ErrorKind::InvalidData, why),
        }
    }
}

/// Header fields in order. Names compare case-insensitively.
#[derive(Debug, Default)]
pub struct Headers(Vec<(String, Vec<u8>)>);

impl Headers {
    fn parsed(headers: &[httparse::Header<'_>]) -> Self {
        Self(
            headers
                .iter()
                .map(|header| (header.name.to_owned(), header.value.to_vec()))
                .collect(),
        )
    }

    /// Every value of `name`.
    pub fn all<'a>(&'a self, name: &str) -> impl Iterator<Item = &'a [u8]> {
        self.0
            .iter()
            .filter(move |(known, _)| known.eq_ignore_ascii_case(name))
            .map(|(_, value)| value.as_slice())
    }

    /// The value of `name` when there is exactly one.
    pub fn single(&self, name: &str) -> Option<&[u8]> {
        let mut values = self.all(name);
        let value = values.next()?;
        values.next().is_none().then_some(value)
    }

    /// Whether `name` is present.
    pub fn has(&self, name: &str) -> bool {
        self.all(name).next().is_some()
    }

    /// The comma-separated, lowercase words of `name`.
    pub fn words(&self, name: &str) -> Vec<String> {
        self.all(name)
            .flat_map(|value| value.split(|byte| *byte == b','))
            .map(|word| String::from_utf8_lossy(word.trim_ascii()).to_ascii_lowercase())
            .filter(|word| !word.is_empty())
            .collect()
    }

    /// Removes every `name`.
    pub fn remove(&mut self, name: &str) {
        self.0
            .retain(|(known, _)| !known.eq_ignore_ascii_case(name));
    }

    /// Replaces every `name` with one value.
    pub fn set(&mut self, name: &str, value: &str) {
        self.remove(name);
        self.0.push((name.to_owned(), value.as_bytes().to_vec()));
    }

    /// Names and values, for changing values in place.
    pub fn iter_mut(&mut self) -> impl Iterator<Item = (&str, &mut Vec<u8>)> {
        self.0
            .iter_mut()
            .map(|(name, value)| (name.as_str(), value))
    }

    /// Removes the fields that only concern one connection: those listed in `Connection` and the
    /// ones every proxy drops.
    pub fn remove_hop_by_hop(&mut self) {
        for name in self.words("connection") {
            // A client cannot use this to have the length or the credentials dropped.
            let needed = [
                "authorization",
                "content-length",
                "host",
                "transfer-encoding",
            ];
            if !needed.contains(&name.as_str()) {
                self.remove(&name);
            }
        }
        for name in [
            "connection",
            "keep-alive",
            "proxy-authenticate",
            "proxy-authorization",
            "proxy-connection",
            "te",
            "trailer",
            "upgrade",
        ] {
            self.remove(name);
        }
    }

    fn write(&self, out: &mut Vec<u8>) {
        for (name, value) in &self.0 {
            out.extend_from_slice(name.as_bytes());
            out.extend_from_slice(b": ");
            out.extend_from_slice(value);
            out.extend_from_slice(b"\r\n");
        }
        out.extend_from_slice(b"\r\n");
    }
}

/// The head of a request.
#[derive(Debug)]
pub struct Request {
    /// For example `POST`.
    pub method: String,
    /// The target as sent: a path, a URL or `host:port`.
    pub target: String,
    /// The minor version: 0 or 1.
    pub version: u8,
    /// Header fields.
    pub headers: Headers,
}

impl Request {
    /// The head as sent to the server, with `target` instead of the received one.
    pub fn to_bytes(&self, target: &[u8]) -> Vec<u8> {
        let mut out = self.method.clone().into_bytes();
        out.push(b' ');
        out.extend_from_slice(target);
        out.extend_from_slice(format!(" HTTP/1.{}\r\n", self.version).as_bytes());
        self.headers.write(&mut out);
        out
    }

    /// Whether sending the request twice does no harm (RFC 9110, 9.2.2).
    pub fn is_idempotent(&self) -> bool {
        matches!(
            self.method.as_str(),
            "GET" | "HEAD" | "OPTIONS" | "PUT" | "DELETE" | "TRACE"
        )
    }
}

/// The head of a response.
#[derive(Debug)]
pub struct Response {
    /// For example 200.
    pub status: u16,
    /// For example `OK`.
    pub reason: Vec<u8>,
    /// The minor version: 0 or 1.
    pub version: u8,
    /// Header fields.
    pub headers: Headers,
}

impl Response {
    /// The head as sent to the client.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = format!("HTTP/1.1 {} ", self.status).into_bytes();
        out.extend_from_slice(&self.reason);
        out.extend_from_slice(b"\r\n");
        self.headers.write(&mut out);
        out
    }
}

/// How a message says where its body ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Framing {
    /// There is no body.
    None,
    /// `Content-Length`.
    Length(u64),
    /// `Transfer-Encoding: chunked`.
    Chunked,
    /// The body ends with the connection.
    Close,
}

/// Reads the next request. `None` when the client is done.
pub fn read_request(reader: &mut Reader) -> Result<Option<Request>, HeadError> {
    match read_head(reader, parse_request) {
        Err(HeadError::Io(error))
            if error.kind() == io::ErrorKind::UnexpectedEof && reader.available().is_empty() =>
        {
            Ok(None)
        }
        result => result.map(Some),
    }
}

/// Reads the next response.
pub fn read_response(reader: &mut Reader) -> Result<Response, HeadError> {
    read_head(reader, parse_response)
}

/// A head and how many bytes it took, `None` while it is incomplete, or what is wrong with it.
type Parsed<T> = Result<Option<(T, usize)>, &'static str>;

fn read_head<T>(reader: &mut Reader, parse: fn(&[u8]) -> Parsed<T>) -> Result<T, HeadError> {
    loop {
        if !reader.available().is_empty() {
            if let Some((head, used)) = parse(reader.available()).map_err(HeadError::Invalid)? {
                reader.consume(used);
                return Ok(head);
            }
            if reader.available().len() > MAX_HEAD {
                return Err(HeadError::Invalid("the headers are too large"));
            }
        }
        if reader.fill()? == 0 {
            return Err(HeadError::Io(io::ErrorKind::UnexpectedEof.into()));
        }
    }
}

fn parse_request(bytes: &[u8]) -> Parsed<Request> {
    let mut slots = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut parsed = httparse::Request::new(&mut slots);
    let status = parsed
        .parse(bytes)
        .map_err(|_| "this is not a valid HTTP/1.1 request")?;
    let httparse::Status::Complete(used) = status else {
        return Ok(None);
    };
    let request = Request {
        method: parsed.method.unwrap_or_default().to_owned(),
        target: parsed.path.unwrap_or_default().to_owned(),
        version: parsed.version.unwrap_or_default(),
        headers: Headers::parsed(parsed.headers),
    };
    Ok(Some((request, used)))
}

fn parse_response(bytes: &[u8]) -> Parsed<Response> {
    let mut slots = [httparse::EMPTY_HEADER; MAX_HEADERS];
    let mut parsed = httparse::Response::new(&mut slots);
    let status = parsed
        .parse(bytes)
        .map_err(|_| "the server did not answer with valid HTTP/1.1")?;
    let httparse::Status::Complete(used) = status else {
        return Ok(None);
    };
    let response = Response {
        status: parsed.code.unwrap_or_default(),
        reason: parsed.reason.unwrap_or_default().as_bytes().to_vec(),
        version: parsed.version.unwrap_or_default(),
        headers: Headers::parsed(parsed.headers),
    };
    Ok(Some((response, used)))
}

/// Where the body of a request ends. Normalizes `Content-Length` to a single field.
pub fn request_framing(headers: &mut Headers) -> Result<Framing, &'static str> {
    let chunked = is_chunked(headers)?;
    let length = content_length(headers)?;
    match (chunked, length) {
        (true, Some(_)) => Err("the request has two different body lengths"),
        (true, None) => Ok(Framing::Chunked),
        (false, Some(0) | None) => Ok(Framing::None),
        (false, Some(length)) => Ok(Framing::Length(length)),
    }
}

/// Where the body of the response to a `method` request ends.
pub fn response_framing(method: &str, response: &mut Response) -> Result<Framing, &'static str> {
    let headers = &mut response.headers;
    if method == "HEAD" || matches!(response.status, 100..=199 | 204 | 304) {
        return Ok(Framing::None);
    }
    if is_chunked(headers)? {
        headers.remove("content-length");
        return Ok(Framing::Chunked);
    }
    Ok(match content_length(headers)? {
        Some(0) => Framing::None,
        Some(length) => Framing::Length(length),
        None => Framing::Close,
    })
}

fn is_chunked(headers: &Headers) -> Result<bool, &'static str> {
    match headers.words("transfer-encoding").as_slice() {
        [] if !headers.has("transfer-encoding") => Ok(false),
        [only] if only == "chunked" => Ok(true),
        _ => Err("the message uses an unsupported transfer encoding"),
    }
}

fn content_length(headers: &mut Headers) -> Result<Option<u64>, &'static str> {
    let mut length = None;
    for value in headers.all("content-length") {
        let parsed = std::str::from_utf8(value.trim_ascii())
            .ok()
            .filter(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()))
            .and_then(|text| text.parse::<u64>().ok())
            .ok_or("the body length is not a number")?;
        if length.is_some_and(|known| known != parsed) {
            return Err("the message has two different body lengths");
        }
        length = Some(parsed);
    }
    if let Some(length) = length {
        headers.set("Content-Length", &length.to_string());
    }
    Ok(length)
}

/// Reads a body piece by piece. A read that times out can be repeated.
#[derive(Debug)]
pub struct Body(State);

#[derive(Debug, Clone, Copy)]
enum State {
    Done,
    Length(u64),
    /// At the line that announces a chunk.
    ChunkLine,
    ChunkData(u64),
    /// At the line break after a chunk.
    ChunkEnd,
    /// After the last chunk; holds how many bytes of trailers were skipped.
    Trailers(usize),
    Close,
}

impl Body {
    /// A body that ends as `framing` says.
    pub fn new(framing: Framing) -> Self {
        Self(match framing {
            Framing::None => State::Done,
            Framing::Length(length) => State::Length(length),
            Framing::Chunked => State::ChunkLine,
            Framing::Close => State::Close,
        })
    }

    /// Appends the next piece to `out`. `false` at the end of the body.
    pub fn next(&mut self, reader: &mut Reader, out: &mut Vec<u8>) -> io::Result<bool> {
        loop {
            match self.0 {
                State::Done => return Ok(false),
                State::Length(0) => self.0 = State::Done,
                State::Length(left) => {
                    let taken = take(reader, left, out)?;
                    self.0 = State::Length(left - taken);
                    return Ok(true);
                }
                State::ChunkLine => {
                    let line = read_line(reader, MAX_CHUNK_LINE)?;
                    self.0 = match chunk_size(&line)? {
                        0 => State::Trailers(0),
                        size => State::ChunkData(size),
                    };
                }
                State::ChunkData(0) => self.0 = State::ChunkEnd,
                State::ChunkData(left) => {
                    let taken = take(reader, left, out)?;
                    self.0 = State::ChunkData(left - taken);
                    return Ok(true);
                }
                State::ChunkEnd => {
                    if !read_line(reader, 0)?.is_empty() {
                        return Err(invalid("a chunk is longer than announced"));
                    }
                    self.0 = State::ChunkLine;
                }
                State::Trailers(skipped) => {
                    let line = read_line(reader, MAX_HEAD)?;
                    let skipped = skipped + line.len();
                    if skipped > MAX_HEAD {
                        return Err(invalid("the trailers are too large"));
                    }
                    self.0 = if line.is_empty() {
                        State::Done
                    } else {
                        State::Trailers(skipped)
                    };
                }
                State::Close => return read_until_close(reader, out),
            }
        }
    }
}

/// Moves up to `most` bytes from the reader to `out`, waiting for at least one.
fn take(reader: &mut Reader, most: u64, out: &mut Vec<u8>) -> io::Result<u64> {
    if reader.available().is_empty() && reader.fill()? == 0 {
        return Err(io::ErrorKind::UnexpectedEof.into());
    }
    let available = reader.available();
    let count = usize::try_from(most).map_or(available.len(), |most| most.min(available.len()));
    out.extend_from_slice(&available[..count]);
    reader.consume(count);
    Ok(count as u64)
}

fn read_until_close(reader: &mut Reader, out: &mut Vec<u8>) -> io::Result<bool> {
    if reader.available().is_empty() {
        match reader.fill() {
            Ok(0) => return Ok(false),
            Ok(_) => {}
            // Many servers skip the TLS goodbye.
            Err(error) if error.kind() == io::ErrorKind::UnexpectedEof => return Ok(false),
            Err(error) => return Err(error),
        }
    }
    let count = reader.available().len();
    out.extend_from_slice(reader.available());
    reader.consume(count);
    Ok(true)
}

/// Reads a line of at most `most` bytes that ends in CRLF, without the line break.
fn read_line(reader: &mut Reader, most: usize) -> io::Result<Vec<u8>> {
    loop {
        let available = reader.available();
        let end = available.windows(2).position(|pair| pair == b"\r\n");
        if end.unwrap_or(available.len().saturating_sub(1)) > most {
            return Err(invalid("a line in the body is too long"));
        }
        if let Some(end) = end {
            let line = available[..end].to_vec();
            reader.consume(end + 2);
            return Ok(line);
        }
        if reader.fill()? == 0 {
            return Err(io::ErrorKind::UnexpectedEof.into());
        }
    }
}

fn chunk_size(line: &[u8]) -> io::Result<u64> {
    let digits = line.split(|byte| *byte == b';').next().unwrap_or_default();
    std::str::from_utf8(digits.trim_ascii_end())
        .ok()
        .filter(|text| !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_hexdigit()))
        .and_then(|text| u64::from_str_radix(text, 16).ok())
        .ok_or_else(|| invalid("a chunk has no valid size"))
}

fn invalid(what: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, what)
}

/// Appends a piece of a body in `framing` to `out`.
pub fn write_piece(framing: Framing, piece: &[u8], out: &mut Vec<u8>) {
    if piece.is_empty() {
        return;
    }
    if framing == Framing::Chunked {
        out.extend_from_slice(format!("{:x}\r\n", piece.len()).as_bytes());
        out.extend_from_slice(piece);
        out.extend_from_slice(b"\r\n");
    } else {
        out.extend_from_slice(piece);
    }
}

/// Appends the end of a body in `framing` to `out`.
pub fn write_end(framing: Framing, out: &mut Vec<u8>) {
    if framing == Framing::Chunked {
        out.extend_from_slice(b"0\r\n\r\n");
    }
}

#[cfg(test)]
mod tests {
    use std::io::Write as _;
    use std::net::{Ipv4Addr, Shutdown, TcpListener, TcpStream};

    use super::*;
    use crate::stream::Stream;

    /// A reader that receives `bytes` and then the end of the stream.
    fn reader(bytes: &[u8]) -> Reader {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let mut sender = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (receiver, _) = listener.accept().unwrap();
        sender.write_all(bytes).unwrap();
        sender.shutdown(Shutdown::Write).unwrap();
        Reader::new(Stream::plain(receiver))
    }

    fn body(framing: Framing, bytes: &[u8]) -> io::Result<Vec<u8>> {
        let mut reader = reader(bytes);
        let mut body = Body::new(framing);
        let mut out = Vec::new();
        while body.next(&mut reader, &mut out)? {}
        Ok(out)
    }

    fn framing(head: &str) -> Result<Framing, &'static str> {
        let head = format!("POST / HTTP/1.1\r\n{head}\r\n");
        let (mut request, _) = parse_request(head.as_bytes()).unwrap().unwrap();
        request_framing(&mut request.headers)
    }

    #[test]
    fn reads_requests_one_after_the_other() {
        let mut reader = reader(b"GET /a HTTP/1.1\r\nHost: x\r\n\r\nGET /b HTTP/1.0\r\n\r\n");
        let first = read_request(&mut reader).unwrap().unwrap();
        assert_eq!((first.target.as_str(), first.version), ("/a", 1));
        assert_eq!(first.headers.single("HOST"), Some(&b"x"[..]));
        assert_eq!(first.to_bytes(b"/c"), b"GET /c HTTP/1.1\r\nHost: x\r\n\r\n");
        let second = read_request(&mut reader).unwrap().unwrap();
        assert_eq!((second.target.as_str(), second.version), ("/b", 0));
        assert!(read_request(&mut reader).unwrap().is_none());
    }

    #[test]
    fn a_cut_off_request_is_an_error() {
        let mut reader = reader(b"GET /a HTTP/1.1\r\nHost:");
        assert!(matches!(read_request(&mut reader), Err(HeadError::Io(_))));
        let mut reader = self::reader(b"not http at all\r\n\r\n");
        let result = read_request(&mut reader);
        assert!(matches!(result, Err(HeadError::Invalid(_))));
    }

    #[test]
    fn unclear_lengths_are_refused() {
        assert_eq!(framing(""), Ok(Framing::None));
        assert_eq!(framing("Content-Length: 5\r\n"), Ok(Framing::Length(5)));
        assert_eq!(
            framing("Content-Length: 5\r\nContent-Length: 5\r\n"),
            Ok(Framing::Length(5))
        );
        assert_eq!(
            framing("Transfer-Encoding: Chunked\r\n"),
            Ok(Framing::Chunked)
        );
        for head in [
            "Content-Length: 5\r\nContent-Length: 6\r\n",
            "Content-Length: +5\r\n",
            "Content-Length: 5, 5\r\n",
            "Content-Length:\r\n",
            "Content-Length: 5\r\nTransfer-Encoding: chunked\r\n",
            "Transfer-Encoding: gzip, chunked\r\n",
            "Transfer-Encoding: chunked\r\nTransfer-Encoding: identity\r\n",
            "Transfer-Encoding:\r\n",
        ] {
            assert!(framing(head).is_err(), "{head}");
        }
    }

    #[test]
    fn knows_which_responses_have_a_body() {
        let check = |method: &str, head: &str| {
            let head = format!("HTTP/1.1 {head}\r\n\r\n");
            let (mut response, _) = parse_response(head.as_bytes()).unwrap().unwrap();
            response_framing(method, &mut response).unwrap()
        };
        assert_eq!(check("GET", "200 OK"), Framing::Close);
        assert_eq!(
            check("GET", "200 OK\r\nContent-Length: 3"),
            Framing::Length(3)
        );
        assert_eq!(check("HEAD", "200 OK\r\nContent-Length: 3"), Framing::None);
        assert_eq!(check("GET", "204 No Content"), Framing::None);
        assert_eq!(check("GET", "304 Not Modified"), Framing::None);
        assert_eq!(
            check("GET", "200 OK\r\nTransfer-Encoding: chunked"),
            Framing::Chunked
        );
    }

    #[test]
    fn reads_bodies() {
        assert_eq!(body(Framing::None, b"next").unwrap(), b"");
        assert_eq!(body(Framing::Length(4), b"bodynext").unwrap(), b"body");
        assert_eq!(body(Framing::Close, b"all of it").unwrap(), b"all of it");
        let chunked = b"4\r\nbody\r\n3;x=y\r\n<b>\r\n0\r\nTrailer: x\r\n\r\nnext";
        assert_eq!(body(Framing::Chunked, chunked).unwrap(), b"body<b>");
    }

    #[test]
    fn broken_bodies_are_errors() {
        assert!(body(Framing::Length(9), b"short").is_err());
        for bytes in [
            &b"4\r\nbod"[..],
            b"4\r\nbodyx\r\n0\r\n\r\n",
            b"\r\nbody\r\n0\r\n\r\n",
            b"-4\r\nbody\r\n0\r\n\r\n",
            b"0x4\r\nbody\r\n0\r\n\r\n",
            b"fffffffffffffffff\r\nbody",
            b"4\nbody\n0\n\n",
        ] {
            let shown = String::from_utf8_lossy(bytes);
            assert!(body(Framing::Chunked, bytes).is_err(), "{shown}");
        }
    }

    #[test]
    fn removes_what_concerns_one_connection_only() {
        let head = b"GET / HTTP/1.1\r\nConnection: X-Drop, Authorization\r\nX-Drop: 1\r\n\
            Authorization: a\r\nProxy-Authorization: b\r\nTE: trailers\r\nAccept: c\r\n\r\n";
        let (mut request, _) = parse_request(head).unwrap().unwrap();
        request.headers.remove_hop_by_hop();
        assert_eq!(
            request.to_bytes(b"/"),
            b"GET / HTTP/1.1\r\nAuthorization: a\r\nAccept: c\r\n\r\n"
        );
    }

    #[test]
    fn writes_chunks() {
        let mut out = Vec::new();
        write_piece(Framing::Chunked, b"0123456789abcdef", &mut out);
        write_piece(Framing::Chunked, b"", &mut out);
        write_end(Framing::Chunked, &mut out);
        assert_eq!(out, b"10\r\n0123456789abcdef\r\n0\r\n\r\n");
    }
}
