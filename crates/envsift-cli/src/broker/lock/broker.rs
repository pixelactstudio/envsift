//! The broker: the part of `envsift agent run` that stays outside.
//!
//! It keeps the env files hidden while the lock runs, and starts `envsift exec` and
//! `envsift mcp` outside for the programs inside. Those get a command line from the inside, but
//! everything else from here: the environment, the state directory and who is asking.

use std::collections::{HashMap, HashSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, BufReader, Read};
use std::mem::MaybeUninit;
use std::os::fd::OwnedFd;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::net::{UnixListener, UnixStream};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use std::thread;
use std::time::{Duration, Instant};

use nix::sys::signal::{Signal, kill};
use nix::unistd::Pid;
use rustix::event::{PollFd, PollFlags, Timespec, poll};
use rustix::fs::inotify::{self, CreateFlags, ReadFlags, WatchFlags};
use rustix::io::Errno;
use rustix::net::sockopt::socket_peercred;

use super::find::{EnvFiles, holds_values, identity};
use super::folder::Folder;
use super::hidden::Hidden;
use super::namespace::Entered;
use super::protocol::{Reply, Request, Run, Work, is_timeout, receive, write_line};
use super::{INSIDE_VARIABLE, LOCK_ENV, Spec, own_program};
use crate::share::child::exit_code;

/// How often a running command is looked after.
const POLL: Duration = Duration::from_millis(20);
/// How long a command may take to stop when the program that asked for it is gone.
const PATIENCE: Duration = Duration::from_secs(5);
/// How often the project is searched for env files in folders that had none.
const SEARCH_EVERY: Duration = Duration::from_secs(5);

/// See the [module docs](self).
#[derive(Debug)]
pub struct Broker {
    shared: Arc<Shared>,
}

#[derive(Debug)]
struct Shared {
    folder: Folder,
    spec: Spec,
    hidden: Hidden,
    entered: Mutex<Vec<Arc<Entered>>>,
    /// Files are hidden one after the other, so that whoever is told that a file is hidden can
    /// rely on it.
    hiding: Mutex<()>,
    /// Ids of the envsift processes that run for the inside.
    working: Mutex<HashSet<u32>>,
}

impl Broker {
    /// Starts to listen in `folder`. `watched` are the folders where env files can appear.
    pub fn start(
        folder: Folder,
        spec: Spec,
        hidden: Hidden,
        watched: impl IntoIterator<Item = PathBuf>,
    ) -> io::Result<Self> {
        let listener = UnixListener::bind(folder.socket())?;
        let shared = Arc::new(Shared {
            folder,
            spec,
            hidden,
            entered: Mutex::default(),
            hiding: Mutex::default(),
            working: Mutex::default(),
        });
        let watch = Watch::start(watched)?;
        let weak = Arc::downgrade(&shared);
        thread::spawn(move || watch.run(&weak));
        let weak = Arc::downgrade(&shared);
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let Some(shared) = weak.upgrade() else {
                    break;
                };
                thread::spawn(move || shared.answer(stream));
            }
        });
        Ok(Self { shared })
    }

    pub fn hidden(&self) -> &Hidden {
        &self.shared.hidden
    }
}

impl Drop for Broker {
    /// Ends what the inside left running outside, and lets it write its log entries.
    fn drop(&mut self) {
        let started = Instant::now();
        let mut signal = Signal::SIGTERM;
        while self.shared.signal_working(signal) {
            thread::sleep(POLL);
            if started.elapsed() > PATIENCE {
                signal = Signal::SIGKILL;
            }
        }
        self.shared.folder.remove();
    }
}

impl Shared {
    fn answer(&self, stream: UnixStream) {
        let peer = socket_peercred(&stream).map(|peer| peer.pid.as_raw_pid());
        let Ok((request, files, mut reader)) = receive(stream) else {
            return;
        };
        let reply = match request {
            Request::Enter => peer
                .map_err(io::Error::from)
                .and_then(|peer| self.enter(peer.unsigned_abs())),
            Request::Hide { path } => self.hide_for_writing(&path),
            Request::Run(run) => self.run(&run, files, &mut reader),
        };
        let reply = reply.unwrap_or_else(|error| Reply::Refused {
            reason: error.to_string(),
        });
        // Whoever asked can be gone.
        let _sent = write_line(reader.get_mut(), &reply);
    }

    /// Hides everything from a new lock.
    fn enter(&self, pid: u32) -> io::Result<Reply> {
        let entered = Arc::new(Entered::of(pid)?);
        // First, so that a file that appears right now is covered by one of the two.
        self.all_entered(|all| {
            all.retain(|entered| entered.is_running());
            all.push(Arc::clone(&entered));
        });
        entered.cover(&self.hidden.covers())?;
        let mut real = self.hidden.real();
        for folder in &self.spec.emptied {
            if let Ok(found) = fs::metadata(folder) {
                real.push((folder.clone(), identity(&found)));
            }
        }
        Ok(Reply::Hidden { real })
    }

    fn all_entered<T>(&self, change: impl FnOnce(&mut Vec<Arc<Entered>>) -> T) -> T {
        change(&mut self.entered.lock().unwrap_or_else(PoisonError::into_inner))
    }

    fn hide_for_writing(&self, path: &Path) -> io::Result<Reply> {
        let path = fs::canonicalize(path)?;
        if !path.starts_with(&self.spec.project) || !path.file_name().is_some_and(holds_values) {
            return Err(io::Error::other("not an env file of this project"));
        }
        self.hide(&path)?;
        Ok(Reply::Done)
    }

    /// Hides an env file that is new, or was replaced, from every running lock.
    fn hide(&self, path: &Path) -> io::Result<()> {
        let _turn = self.hiding.lock().unwrap_or_else(PoisonError::into_inner);
        let covers = self.hidden.add(path)?;
        if covers.is_empty() {
            return Ok(());
        }
        let running = self.all_entered(|all| {
            all.retain(|entered| entered.is_running());
            all.clone()
        });
        // The usual view first: it is the one that counts most, and it is quick.
        let usual = running
            .iter()
            .map(|entered| (entered, entered.cover(&covers)));
        let usual: Vec<_> = usual.collect();
        let nested = running
            .iter()
            .map(|entered| (entered, entered.cover_nested(&covers)));
        for (entered, covered) in usual.into_iter().chain(nested) {
            // A lock that ended meanwhile needs no cover.
            if covered.is_err() && entered.is_running() {
                self.hidden.forget(path);
                return covered;
            }
        }
        Ok(())
    }

    /// Like [`Shared::hide`], for a path that is not resolved yet. Nobody waits for the result;
    /// the next search tries again.
    fn hide_noticed(&self, path: &Path) {
        if let Ok(path) = fs::canonicalize(path) {
            let _hidden = self.hide(&path);
        }
    }

    /// Starts envsift outside and answers with its exit code.
    fn run(
        &self,
        run: &Run,
        files: Vec<OwnedFd>,
        signals: &mut BufReader<UnixStream>,
    ) -> io::Result<Reply> {
        let refused = |reason: &str| {
            let reason = reason.to_owned();
            Ok(Reply::Refused { reason })
        };
        let Ok([input, output, errors]) = <[OwnedFd; 3]>::try_from(files) else {
            return refused("stdin, stdout and stderr are missing");
        };
        let folder = fs::canonicalize(&run.folder)?;
        if !folder.starts_with(&self.spec.project) {
            return refused("this lock is for another project");
        }
        let mut command = Command::new(own_program()?);
        command.args(run.flags.iter().map(|flag| flag.argument()));
        match &run.work {
            Work::Exec { env, command: argv } => {
                command.arg("exec");
                command.args(env.iter().map(|env| format!("--env={env}")));
                command.arg("--").args(argv);
            }
            Work::Mcp => {
                command.arg("mcp");
            }
        }
        for (name, value) in &run.variables {
            command.env(format!("{INSIDE_VARIABLE}{name}"), value);
        }
        let child = command
            .env(LOCK_ENV, self.folder.path())
            .current_dir(folder)
            .stdin(Stdio::from(input))
            .stdout(Stdio::from(output))
            .stderr(Stdio::from(errors))
            .spawn()?;
        // It keeps copies of the three files.
        drop(command);
        let id = child.id();
        self.working().insert(id);
        let code = wait(child, signals);
        self.working().remove(&id);
        code.map(|code| Reply::Exit { code })
    }

    fn working(&self) -> MutexGuard<'_, HashSet<u32>> {
        self.working.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Signals everything that runs for the inside. Returns whether there is anything.
    fn signal_working(&self, signal: Signal) -> bool {
        let working = self.working();
        for id in working.iter() {
            send_signal(*id, Some(signal));
        }
        !working.is_empty()
    }
}

/// Waits for a command and passes on the signals that the inside sends. Stops the command when
/// the inside is gone.
fn wait(mut child: Child, signals: &mut BufReader<UnixStream>) -> io::Result<u8> {
    signals.get_ref().set_read_timeout(Some(POLL))?;
    let mut gone_since: Option<Instant> = None;
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(exit_code(status));
        }
        if let Some(gone_since) = gone_since {
            if gone_since.elapsed() > PATIENCE {
                child.kill()?;
            }
            thread::sleep(POLL);
            continue;
        }
        let mut byte = [0];
        match signals.read(&mut byte) {
            Err(error) if is_timeout(&error) => {}
            Ok(1) => send_signal(child.id(), Signal::try_from(i32::from(byte[0])).ok()),
            _ => {
                gone_since = Some(Instant::now());
                send_signal(child.id(), Some(Signal::SIGTERM));
            }
        }
    }
}

fn send_signal(id: u32, signal: Option<Signal>) {
    let pid = i32::try_from(id).map(Pid::from_raw);
    if let (Ok(pid), Some(signal)) = (pid, signal) {
        // It can have ended by now.
        let _sent = kill(pid, signal);
    }
}

/// Notices env files that appear, change or get replaced.
struct Watch {
    events: OwnedFd,
    folders: HashMap<i32, PathBuf>,
}

impl Watch {
    fn start(folders: impl IntoIterator<Item = PathBuf>) -> io::Result<Self> {
        let events = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
        let mut watch = Self {
            events,
            folders: HashMap::new(),
        };
        watch.add(folders);
        Ok(watch)
    }

    /// Folders that cannot be watched are left to the search.
    fn add(&mut self, folders: impl IntoIterator<Item = PathBuf>) {
        let kinds = WatchFlags::CREATE
            | WatchFlags::MOVED_TO
            | WatchFlags::CLOSE_WRITE
            | WatchFlags::MOVE_SELF
            | WatchFlags::ONLYDIR;
        for folder in folders {
            if let Ok(id) = inotify::add_watch(&self.events, &folder, kinds) {
                self.folders.insert(id, folder);
            }
        }
    }

    fn run(mut self, shared: &Weak<Shared>) {
        let mut searched = Instant::now();
        let mut pause = SEARCH_EVERY;
        loop {
            let (files, mut search) = self.wait(pause);
            let Some(shared) = shared.upgrade() else {
                return;
            };
            for file in files {
                shared.hide_noticed(&file);
            }
            search |= searched.elapsed() >= pause;
            if search {
                let started = Instant::now();
                let found = EnvFiles::of_project(&shared.spec.project);
                for file in &found.files {
                    shared.hide_noticed(file);
                }
                self.add(found.folders);
                // A large project must not keep a processor busy.
                pause = SEARCH_EVERY.max(started.elapsed() * 50);
                searched = Instant::now();
            }
        }
    }

    /// Waits for something to happen. Returns the env files it happened to, and whether to
    /// search the project.
    fn wait(&self, pause: Duration) -> (Vec<PathBuf>, bool) {
        let pause = Timespec::try_from(pause).ok();
        let _woken = poll(
            &mut [PollFd::new(&self.events, PollFlags::IN)],
            pause.as_ref(),
        );
        let mut files = Vec::new();
        let mut search = false;
        let mut buffer = [MaybeUninit::uninit(); 4096];
        let mut events = inotify::Reader::new(&self.events, &mut buffer);
        loop {
            let event = match events.next() {
                Ok(event) => event,
                Err(Errno::INTR) => continue,
                Err(_) => return (files, search),
            };
            let kinds = event.events();
            search |= kinds
                .intersects(ReadFlags::ISDIR | ReadFlags::MOVE_SELF | ReadFlags::QUEUE_OVERFLOW);
            let name = event
                .file_name()
                .map(|name| OsStr::from_bytes(name.to_bytes()));
            let folder = self.folders.get(&event.wd());
            if let (Some(folder), Some(name)) = (folder, name) {
                if holds_values(name) {
                    files.push(folder.join(name));
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn notices_new_and_replaced_env_files() {
        let dir = tempfile::tempdir().unwrap();
        let watch = Watch::start([dir.path().to_path_buf()]).unwrap();
        let env = dir.path().join(".env.local");
        fs::write(dir.path().join("notes.txt"), "").unwrap();
        fs::write(&env, "A=1\n").unwrap();
        let (files, search) = watch.wait(Duration::from_secs(5));
        assert!(files.contains(&env), "{files:?}");
        assert!(!search);

        fs::write(dir.path().join("new"), "A=2\n").unwrap();
        fs::rename(dir.path().join("new"), &env).unwrap();
        fs::create_dir(dir.path().join("folder")).unwrap();
        let (files, search) = watch.wait(Duration::from_secs(5));
        assert!(files.contains(&env), "{files:?}");
        assert!(search);
    }
}
