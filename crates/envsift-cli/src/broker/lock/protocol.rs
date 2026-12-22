//! What goes over the socket between the inside of a lock and the broker outside.
//!
//! One request per connection: a line of JSON, with stdin, stdout and stderr attached when the
//! broker has to start something. The answer is a line of JSON. Neither side ever sends a value.
//! While a command runs, every further byte from the inside is the number of a signal.

use std::io::{self, BufRead, BufReader, ErrorKind, IoSlice, IoSliceMut, Read, Write};
use std::mem::MaybeUninit;
use std::os::fd::{BorrowedFd, OwnedFd};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use serde::{Deserialize, Serialize};

use super::find::Identity;

/// Longest request: a command line and an environment.
const MAX_REQUEST: u64 = 8 * 1024 * 1024;

/// What the inside asks for.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "ask", rename_all = "lowercase")]
pub enum Request {
    /// The first program of a new lock is there. Hide the files from it.
    Enter,
    /// Hide this env file before a value goes into it. Only envsift itself asks this, for a file
    /// that it has open.
    Hide { path: PathBuf, identity: Identity },
    /// Whether a command of this lock may have the values of an env file that envsift has open.
    Use { path: PathBuf, identity: Identity },
    /// Run envsift outside.
    Run(Run),
}

/// An envsift command that has to run outside.
#[derive(Debug, Serialize, Deserialize)]
pub struct Run {
    pub work: Work,
    /// The folder it runs in.
    pub folder: PathBuf,
    /// `--json`, `--quiet` and `--verbose`.
    pub flags: Vec<Flag>,
    /// The environment inside, for the command.
    pub variables: Vec<(String, String)>,
}

/// The commands that work from inside. Everything else has no business outside.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Work {
    Exec {
        env: Option<String>,
        command: Vec<String>,
    },
    Mcp,
}

/// A global flag that is passed on.
#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Flag {
    Json,
    Quiet,
    Verbose,
}

impl Flag {
    pub fn argument(self) -> &'static str {
        match self {
            Self::Json => "--json",
            Self::Quiet => "--quiet",
            Self::Verbose => "--verbose",
        }
    }
}

/// What the broker answers.
#[derive(Debug, Serialize, Deserialize)]
#[serde(tag = "answer", rename_all = "lowercase")]
pub enum Reply {
    /// The files are hidden. These are the real ones, by identity: the inside checks that none
    /// of the paths leads to them.
    Hidden { real: Vec<(PathBuf, Identity)> },
    /// It is done.
    Done,
    /// The command ended.
    Exit { code: u8 },
    /// It cannot be done.
    Refused { reason: String },
}

/// Sends a request, with `files` attached.
pub fn send(
    stream: &mut UnixStream,
    request: &Request,
    files: &[BorrowedFd<'_>],
) -> io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut attached = SendAncillaryBuffer::new(&mut space);
    if !files.is_empty() && !attached.push(SendAncillaryMessage::ScmRights(files)) {
        return Err(io::Error::other("too many files"));
    }
    // Files travel with a byte. The text follows on its own, whatever its length.
    let byte = [IoSlice::new(b"+")];
    sendmsg(&*stream, &byte, &mut attached, SendFlags::NOSIGNAL)?;
    write_line(stream, request)
}

/// Writes one line of JSON.
pub fn write_line<T: Serialize>(stream: &mut UnixStream, message: &T) -> io::Result<()> {
    let mut line = serde_json::to_vec(message)?;
    line.push(b'\n');
    stream.write_all(&line)
}

/// Receives a request, the files attached to it, and what reads the bytes that follow.
pub fn receive(stream: UnixStream) -> io::Result<(Request, Vec<OwnedFd>, BufReader<UnixStream>)> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(3))];
    let mut attached = RecvAncillaryBuffer::new(&mut space);
    let mut byte = [0];
    let received = recvmsg(
        &stream,
        &mut [IoSliceMut::new(&mut byte)],
        &mut attached,
        RecvFlags::CMSG_CLOEXEC,
    )?;
    if received.bytes == 0 {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    let files: Vec<OwnedFd> = attached
        .drain()
        .filter_map(|message| match message {
            RecvAncillaryMessage::ScmRights(files) => Some(files),
            _ => None,
        })
        .flatten()
        .collect();
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    reader
        .by_ref()
        .take(MAX_REQUEST)
        .read_until(b'\n', &mut line)?;
    Ok((serde_json::from_slice(&line)?, files, reader))
}

/// Reads the answer. `idle` runs whenever nothing has come for as long as the timeout of the
/// stream, if it has one.
pub fn read_reply(
    stream: &UnixStream,
    mut idle: impl FnMut() -> io::Result<()>,
) -> io::Result<Reply> {
    let mut reader = BufReader::new(stream);
    let mut line = Vec::new();
    loop {
        match reader.read_until(b'\n', &mut line) {
            Ok(_) if line.is_empty() => return Err(ErrorKind::UnexpectedEof.into()),
            Ok(_) => return Ok(serde_json::from_slice(&line)?),
            Err(error) if is_timeout(&error) => idle()?,
            Err(error) => return Err(error),
        }
    }
}

/// Whether a read only ran out of time.
pub fn is_timeout(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted
    )
}

#[cfg(test)]
mod tests {
    use std::fs::File;
    use std::io::Seek;
    use std::os::fd::AsFd;

    use super::*;

    #[test]
    fn carries_requests_and_files() {
        let (mut inside, outside) = UnixStream::pair().unwrap();
        let mut file = tempfile::tempfile().unwrap();
        let request = Request::Run(Run {
            work: Work::Exec {
                env: Some("staging".into()),
                command: vec!["echo".into(), "a\nb".into()],
            },
            folder: "/repo".into(),
            flags: vec![Flag::Quiet],
            // Larger than what a socket takes at once.
            variables: vec![("BIG".into(), "x".repeat(100_000))],
        });
        let sent = std::thread::scope(|scope| {
            let sending = scope.spawn(|| {
                send(&mut inside, &request, &[file.as_fd(), file.as_fd()])?;
                inside.write_all(&[2])
            });
            let received = receive(outside);
            sending.join().unwrap().unwrap();
            received
        });
        let (received, files, mut rest) = sent.unwrap();
        let Request::Run(run) = received else {
            panic!("{received:?}");
        };
        assert_eq!(run.folder, PathBuf::from("/repo"));
        assert_eq!(run.variables[0].1.len(), 100_000);
        // A signal that comes right behind the request is not lost.
        let mut signal = [0];
        rest.read_exact(&mut signal).unwrap();
        assert_eq!(signal, [2]);

        let mut files = files.into_iter().map(File::from);
        files.next().unwrap().write_all(b"same file").unwrap();
        file.rewind().unwrap();
        let mut text = String::new();
        file.read_to_string(&mut text).unwrap();
        assert_eq!(text, "same file");
        assert_eq!(files.count(), 1);
    }

    #[test]
    fn a_closed_connection_is_an_error() {
        let (inside, outside) = UnixStream::pair().unwrap();
        drop(inside);
        assert!(receive(outside.try_clone().unwrap()).is_err());
        assert!(read_reply(&outside, || Ok(())).is_err());
    }
}
