//! A terminal of its own for the locked agent.
//!
//! The agent gets a new terminal, and envsift copies between that and the real one. The agent
//! never holds the real terminal, so it cannot type into it or change what a question in it says.

use std::ffi::OsStr;
use std::fs::{File, OpenOptions};
use std::io::{self, IsTerminal, Write};
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::OpenOptionsExt;
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use nix::sys::signal::Signal;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::{OFlags, fcntl_getfl, fcntl_setfl};
use rustix::io::Errno;
use rustix::pty::{OpenptFlags, grantpt, openpt, ptsname, unlockpt};
use rustix::termios::{
    OptionalActions, Termios, Winsize, tcgetattr, tcgetwinsize, tcsetattr, tcsetwinsize,
};
use signal_hook::consts::{SIGHUP, SIGTERM};

use crate::error::CliError;
use crate::share::child;

/// Longest wait before looking at the size of the terminal and at the command again.
const TICK: Timespec = Timespec {
    tv_sec: 0,
    tv_nsec: 50_000_000,
};
const BUFFER: usize = 16 * 1024;
/// How much output is shown before looking at the input again, in buffers.
const READS: usize = 16;

/// Whether a person sees the output and can type.
pub fn is_there() -> bool {
    io::stdin().is_terminal() && io::stdout().is_terminal()
}

/// Runs `command` in a new terminal that shows up in this one. Returns its exit code.
pub fn run(command: &mut Command, program: &str) -> Result<u8, CliError> {
    let failed = |error: io::Error| CliError::io("making a terminal", error);
    let outer = tcgetattr(io::stdin()).map_err(|error| failed(error.into()))?;
    let (inner, user) = open(&outer).map_err(failed)?;
    let copy = || user.try_clone().map_err(failed);
    command.stdin(copy()?).stdout(copy()?).stderr(copy()?);
    let mut child = child::spawn(command, program)?;

    let mut stop = Vec::new();
    for (number, signal) in [(SIGTERM, Signal::SIGTERM), (SIGHUP, Signal::SIGHUP)] {
        let flag = Arc::new(AtomicBool::new(false));
        signal_hook::flag::register(number, Arc::clone(&flag))
            .map_err(|error| CliError::io("watching for signals", error))?;
        stop.push((flag, signal));
    }
    let raw = Raw::start(outer).map_err(failed)?;
    let mut relay = Relay::new(inner);
    let relayed = loop {
        for (flag, signal) in &stop {
            if flag.swap(false, Ordering::SeqCst) {
                child::signal_locked(&child, *signal);
            }
        }
        match child.try_wait() {
            Ok(None) => {}
            Ok(Some(status)) => {
                // What it wrote last is still on its way.
                let _shown = relay.show();
                break Ok(child::exit_code(status));
            }
            Err(error) => break Err(error),
        }
        if let Err(error) = relay.turn() {
            let _killed = child.kill();
            let _status = child.wait();
            break Err(error);
        }
    };
    drop(raw);
    relayed.map_err(|error| CliError::io(format!("showing {program}"), error))
}

/// A new terminal with the settings and the size of the real one: the end for envsift, and the
/// end for the command.
fn open(settings: &Termios) -> io::Result<(OwnedFd, File)> {
    let inner = openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
    grantpt(&inner)?;
    unlockpt(&inner)?;
    let path = ptsname(&inner, Vec::new())?;
    let user = OpenOptions::new()
        .read(true)
        .write(true)
        .custom_flags(i32::try_from(OFlags::NOCTTY.bits()).unwrap_or_default())
        .open(OsStr::from_bytes(path.to_bytes()))?;
    tcsetattr(&user, OptionalActions::Now, settings)?;
    // Only output that is there is read, and only as much input is written as fits.
    fcntl_setfl(&inner, fcntl_getfl(&inner)? | OFlags::NONBLOCK)?;
    Ok((inner, user))
}

/// Passes every key on as it is. Dropping this gives the terminal its settings back.
struct Raw(Termios);

impl Raw {
    fn start(before: Termios) -> io::Result<Self> {
        let mut raw = before.clone();
        raw.make_raw();
        tcsetattr(io::stdin(), OptionalActions::Now, &raw)?;
        Ok(Self(before))
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _restored = tcsetattr(io::stdin(), OptionalActions::Now, &self.0);
    }
}

/// Copies between the two terminals.
struct Relay {
    inner: OwnedFd,
    size: Option<Winsize>,
    /// Input that the command has no room for yet.
    typed: Vec<u8>,
    input_ended: bool,
}

impl Relay {
    fn new(inner: OwnedFd) -> Self {
        Self {
            inner,
            size: None,
            typed: Vec::new(),
            input_ended: false,
        }
    }

    /// Waits for something to copy, at most for a [`TICK`], and copies it.
    fn turn(&mut self) -> io::Result<()> {
        let size = tcgetwinsize(io::stdin()).ok();
        if size != self.size {
            self.size = size;
            if let Some(size) = size {
                tcsetwinsize(&self.inner, size)?;
            }
        }
        let input = io::stdin();
        let mut wanted = PollFlags::IN;
        if !self.typed.is_empty() {
            wanted |= PollFlags::OUT;
        }
        let mut ends = vec![PollFd::new(&self.inner, wanted)];
        if self.typed.is_empty() && !self.input_ended {
            ends.push(PollFd::new(&input, PollFlags::IN));
        }
        match poll(&mut ends, Some(&TICK)) {
            Err(Errno::INTR) => return Ok(()),
            result => result?,
        };
        let ready: Vec<PollFlags> = ends.iter().map(PollFd::revents).collect();
        drop(ends);
        if ready[0].contains(PollFlags::IN) {
            self.show()?;
        }
        if ready[0].contains(PollFlags::OUT) {
            self.pass_input()?;
        }
        if ready.get(1).is_some_and(|ready| !ready.is_empty()) {
            let mut buffer = [0; BUFFER];
            let read = rustix::io::read(&input, &mut buffer)?;
            self.input_ended = read == 0;
            self.typed.extend_from_slice(&buffer[..read]);
            self.pass_input()?;
        }
        Ok(())
    }

    /// Shows what the command has written so far. Stops after some of it, so that a command that
    /// never pauses can still be interrupted.
    fn show(&self) -> io::Result<()> {
        let mut buffer = [0; BUFFER];
        let mut screen = io::stdout().lock();
        for _ in 0..READS {
            match rustix::io::read(&self.inner, &mut buffer) {
                // The other end is closed, or there is nothing more for now.
                Ok(0) | Err(Errno::IO | Errno::AGAIN) => return screen.flush(),
                Ok(read) => screen.write_all(&buffer[..read])?,
                Err(Errno::INTR) => {}
                Err(error) => return Err(error.into()),
            }
        }
        screen.flush()
    }

    fn pass_input(&mut self) -> io::Result<()> {
        match rustix::io::write(&self.inner, &self.typed) {
            Ok(written) => {
                self.typed.drain(..written);
                Ok(())
            }
            Err(Errno::AGAIN | Errno::INTR) => Ok(()),
            // The command closed its terminal.
            Err(Errno::IO) => {
                self.typed.clear();
                Ok(())
            }
            Err(error) => Err(error.into()),
        }
    }
}
