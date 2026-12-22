//! The open connections of a run, so that they can be closed when it ends.

use std::collections::HashMap;
use std::io;
use std::net::{Shutdown, TcpStream};
use std::sync::{Mutex, PoisonError};

#[derive(Default)]
pub struct Live(Mutex<State>);

#[derive(Default)]
struct State {
    stopped: bool,
    next: u64,
    sockets: HashMap<u64, TcpStream>,
}

/// Forgets the connection when dropped.
pub struct Tracked<'a> {
    live: &'a Live,
    id: u64,
}

impl Live {
    /// Remembers a connection. An error once the run has ended.
    pub fn track(&self, socket: &TcpStream) -> io::Result<Tracked<'_>> {
        let socket = socket.try_clone()?;
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if state.stopped {
            return Err(io::ErrorKind::ConnectionAborted.into());
        }
        let id = state.next;
        state.next += 1;
        state.sockets.insert(id, socket);
        Ok(Tracked { live: self, id })
    }

    /// Closes every connection and refuses new ones.
    pub fn stop(&self) {
        let mut state = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.stopped = true;
        for (_, socket) in state.sockets.drain() {
            let _closed = socket.shutdown(Shutdown::Both);
        }
    }

    /// Whether [`Live::stop`] was called.
    pub fn is_stopped(&self) -> bool {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .stopped
    }
}

impl Drop for Tracked<'_> {
    fn drop(&mut self) {
        let mut state = self.live.0.lock().unwrap_or_else(PoisonError::into_inner);
        state.sockets.remove(&self.id);
    }
}
