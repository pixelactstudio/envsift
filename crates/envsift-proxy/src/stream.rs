//! Connections that one thread can read while another one writes.
//!
//! An upload and its answer can overlap, and so can both directions of a WebSocket. rustls keeps
//! both directions in one object, so [`Stream`] never holds its lock while it waits for the
//! network.

use std::io::{self, Read as _, Write as _};
use std::net::{Shutdown, TcpStream};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use rustls::Connection;

/// How much is read from the network at once. A TLS record holds up to 16 KiB.
const READ_SIZE: usize = 32 * 1024;

/// A TCP connection, with or without TLS.
pub struct Stream {
    socket: TcpStream,
    tls: Option<Tls>,
}

struct Tls {
    connection: Mutex<Connection>,
    /// Encrypted bytes that were read but not handed to `connection` yet.
    received: Mutex<Vec<u8>>,
    /// Taken before `connection`, so that records leave in the order they were encrypted.
    sending: Mutex<Vec<u8>>,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Stream {
    /// A connection without TLS.
    pub fn plain(socket: TcpStream) -> Self {
        Self { socket, tls: None }
    }

    /// Runs the TLS handshake over `socket`. `received` holds bytes that were already read.
    pub fn tls(
        socket: TcpStream,
        connection: impl Into<Connection>,
        received: Vec<u8>,
    ) -> io::Result<Self> {
        let stream = Self {
            socket,
            tls: Some(Tls {
                connection: Mutex::new(connection.into()),
                received: Mutex::new(received),
                sending: Mutex::default(),
            }),
        };
        if let Some(tls) = &stream.tls {
            loop {
                stream.send_pending(tls)?;
                if !lock(&tls.connection).is_handshaking() {
                    break;
                }
                if stream.receive(tls)? == 0 {
                    return Err(io::ErrorKind::UnexpectedEof.into());
                }
            }
        }
        Ok(stream)
    }

    /// The underlying socket.
    pub fn socket(&self) -> &TcpStream {
        &self.socket
    }

    /// Reads decrypted bytes. `Ok(0)` is the end of the stream.
    pub fn read(&self, buffer: &mut [u8]) -> io::Result<usize> {
        let Some(tls) = &self.tls else {
            return retry(|| (&self.socket).read(buffer));
        };
        loop {
            match lock(&tls.connection).reader().read(buffer) {
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {}
                result => return result,
            }
            self.receive(tls)?;
        }
    }

    /// Encrypts and sends all of `bytes`.
    pub fn write_all(&self, bytes: &[u8]) -> io::Result<()> {
        let Some(tls) = &self.tls else {
            return (&self.socket).write_all(bytes);
        };
        let mut sending = lock(&tls.sending);
        let mut rest = bytes;
        while !rest.is_empty() {
            {
                let mut connection = lock(&tls.connection);
                let taken = connection.writer().write(rest)?;
                if taken == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                rest = &rest[taken..];
                encrypt(&mut connection, &mut sending)?;
            }
            self.send(&mut sending)?;
        }
        Ok(())
    }

    /// Ends the sending direction. The other side can still finish what it is sending.
    pub fn close(&self) {
        if let Some(tls) = &self.tls {
            lock(&tls.connection).send_close_notify();
            let _sent = self.send_pending(tls);
        }
        let _closed = self.socket.shutdown(Shutdown::Write);
    }

    /// Drops the connection at once, so that both sides notice that something went wrong.
    pub fn abort(&self) {
        let _closed = self.socket.shutdown(Shutdown::Both);
    }

    /// Whether an idle connection can still take a request: open, with nothing unasked for in it.
    pub fn is_idle(&self) -> bool {
        if self.socket.set_nonblocking(true).is_err() {
            return false;
        }
        let waiting = matches!(
            self.read(&mut [0u8; 1]),
            Err(error) if error.kind() == io::ErrorKind::WouldBlock
        );
        self.socket.set_nonblocking(false).is_ok() && waiting
    }

    /// Hands one portion of received bytes to rustls, reading more when there are none left.
    /// Returns how many bytes that were.
    fn receive(&self, tls: &Tls) -> io::Result<usize> {
        let mut received = lock(&tls.received);
        if received.is_empty() {
            let mut buffer = vec![0u8; READ_SIZE];
            let read = retry(|| (&self.socket).read(&mut buffer))?;
            buffer.truncate(read);
            *received = buffer;
        }
        let mut connection = lock(&tls.connection);
        // An empty slice reads as the end of the stream, which is what it means here.
        let taken = connection.read_tls(&mut received.as_slice())?;
        received.drain(..taken);
        let processed = connection.process_new_packets();
        let answer = connection.wants_write();
        drop(connection);
        if answer {
            // Handshake messages, key updates, or the alert that explains the error below.
            let sent = self.send_pending(tls);
            if processed.is_ok() {
                sent?;
            }
        }
        processed.map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok(taken)
    }

    fn send_pending(&self, tls: &Tls) -> io::Result<()> {
        let mut sending = lock(&tls.sending);
        encrypt(&mut lock(&tls.connection), &mut sending)?;
        self.send(&mut sending)
    }

    fn send(&self, sending: &mut Vec<u8>) -> io::Result<()> {
        let result = (&self.socket).write_all(sending);
        sending.clear();
        result
    }
}

fn encrypt(connection: &mut Connection, sending: &mut Vec<u8>) -> io::Result<()> {
    while connection.wants_write() {
        connection.write_tls(sending)?;
    }
    Ok(())
}

fn retry(mut read: impl FnMut() -> io::Result<usize>) -> io::Result<usize> {
    loop {
        match read() {
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            result => return result,
        }
    }
}

/// Whether a read gave up because of a read timeout.
pub fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
    )
}

/// The reading side of a [`Stream`], with a buffer for bytes that belong to what comes next.
pub struct Reader {
    stream: Arc<Stream>,
    buffer: Vec<u8>,
    start: usize,
}

impl Reader {
    /// Reads from `stream`.
    pub fn new(stream: Stream) -> Self {
        Self {
            stream: Arc::new(stream),
            buffer: Vec::new(),
            start: 0,
        }
    }

    /// The stream, for writing.
    pub fn stream(&self) -> &Arc<Stream> {
        &self.stream
    }

    /// Bytes that were read and not consumed yet.
    pub fn available(&self) -> &[u8] {
        &self.buffer[self.start..]
    }

    /// Marks the first `count` available bytes as used.
    pub fn consume(&mut self, count: usize) {
        self.start = (self.start + count).min(self.buffer.len());
        if self.start == self.buffer.len() {
            self.buffer.clear();
            self.start = 0;
        }
    }

    /// Waits for more bytes. Returns how many came; 0 is the end of the stream.
    pub fn fill(&mut self) -> io::Result<usize> {
        self.buffer.drain(..self.start);
        self.start = 0;
        let length = self.buffer.len();
        self.buffer.resize(length + READ_SIZE, 0);
        let result = self.stream.read(&mut self.buffer[length..]);
        self.buffer
            .truncate(length + result.as_ref().copied().unwrap_or_default());
        result
    }

    /// Limits how long a read may wait.
    pub fn set_timeout(&self, timeout: Option<Duration>) -> io::Result<()> {
        self.stream.socket().set_read_timeout(timeout)
    }
}
