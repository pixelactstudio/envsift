//! A traced command that is followed while it runs: for `--live`, for `--for`, and as [`Live`]
//! for the terminal app.

use std::fs::File;
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use envsift_core::scrub::Scrubber;
use envsift_core::trace;
pub use envsift_core::trace::TraceEvent;

use super::{Run, TraceArgs, TraceData, deno, hooked_command};
use crate::broker::lock::Launch;
use crate::broker::process::{self, Finished};
use crate::broker::values;
use crate::commands::Context;
use crate::error::CliError;

/// How often the trace file is read while the command runs.
const POLL: Duration = Duration::from_millis(100);
/// How long a command has after each signal before a harder one follows.
#[cfg(unix)]
const GRACE: Duration = Duration::from_secs(5);
/// The same when nobody waits for the command any more.
#[cfg(unix)]
const HURRY: Duration = Duration::from_millis(500);
/// How long dropping a [`Live`] waits for its command.
const LEAVE: Duration = Duration::from_secs(2);
/// How long `--live` waits for a line of the command to end before it writes its own.
const LINE_END: Duration = Duration::from_millis(200);

/// What a trace file got since the last look.
struct Tail {
    file: PathBuf,
    offset: u64,
}

impl Tail {
    fn new(file: PathBuf) -> Self {
        Self { file, offset: 0 }
    }

    /// Whole lines only: a hook may be half way through the last one.
    fn read(&mut self) -> Vec<TraceEvent> {
        let mut bytes = Vec::new();
        let read = File::open(&self.file).and_then(|mut file| {
            file.seek(SeekFrom::Start(self.offset))?;
            file.read_to_end(&mut bytes)
        });
        if read.is_err() {
            return Vec::new();
        }
        let newline = bytes.iter().rposition(|&byte| byte == b'\n');
        let end = newline.map_or(0, |at| at + 1);
        self.offset += end as u64;
        trace::parse_jsonl(&String::from_utf8_lossy(&bytes[..end])).events
    }
}

/// The command's output on its way out, noting whether it stands in the middle of a line.
pub(super) struct Lines<W> {
    pub(super) to: W,
    pub(super) open: Arc<AtomicBool>,
}

impl<W: Write> Write for Lines<W> {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let written = self.to.write(bytes)?;
        if let Some(&last) = bytes[..written].last() {
            self.open.store(last != b'\n', Ordering::SeqCst);
        }
        Ok(written)
    }

    fn flush(&mut self) -> io::Result<()> {
        self.to.flush()
    }
}

/// Waits a moment for an open line to end: the scrubber holds back what may start a secret.
pub(super) fn line_end(open: &AtomicBool) {
    let until = Instant::now() + LINE_END;
    while open.load(Ordering::SeqCst) && Instant::now() < until {
        thread::sleep(Duration::from_millis(10));
    }
}

/// Says that a run is over, also when it panicked: the thread that watches it has to end.
struct Over<'a>(&'a AtomicBool);

impl Drop for Over<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

/// Runs `run` while `each` gets what is written to the trace file, up to the end.
pub(super) fn follow<T>(
    file: PathBuf,
    mut each: impl FnMut(Vec<TraceEvent>) + Send,
    run: impl FnOnce() -> T,
) -> T {
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let done = &done;
        scope.spawn(move || {
            let mut tail = Tail::new(file);
            loop {
                // Read once more after the command ended.
                let last = done.load(Ordering::SeqCst);
                let events = tail.read();
                if !events.is_empty() {
                    each(events);
                }
                if last {
                    break;
                }
                thread::sleep(POLL);
            }
        });
        let _over = Over(done);
        run()
    })
}

/// When a command has to end: when asked, or after a time limit.
#[derive(Debug, Clone, Default)]
pub(super) struct Stop {
    asked: Arc<AtomicBool>,
    hurry: Arc<AtomicBool>,
    limit: Option<Duration>,
}

impl Stop {
    pub(super) fn after(limit: Option<Duration>) -> Self {
        Self {
            asked: Arc::default(),
            hurry: Arc::default(),
            limit,
        }
    }

    /// Ctrl-C and `kill` ask for the stop too. A command in its own process group does not get
    /// them from the terminal.
    pub(super) fn on_signals(&self) -> Result<(), CliError> {
        #[cfg(unix)]
        {
            use signal_hook::consts::{SIGHUP, SIGINT, SIGQUIT, SIGTERM};

            for signal in [SIGINT, SIGQUIT, SIGTERM, SIGHUP] {
                signal_hook::flag::register(signal, Arc::clone(&self.asked))
                    .map_err(|error| CliError::io("could not watch for signals", error))?;
            }
        }
        // On Windows, Ctrl-C reaches every process of the console by itself.
        #[cfg(not(unix))]
        let _by_itself = &self.asked;
        Ok(())
    }
}

/// Runs `command` like `exec` does, without input and in a process group of its own, so that
/// all of it can be stopped. Returns how it ended and whether the time limit ended it.
pub(super) fn run_stoppable<O: Write + Send, E: Write + Send>(
    launch: &mut Launch,
    program: &str,
    scrubber: &Scrubber,
    output: O,
    errors: E,
    stop: &Stop,
) -> Result<(Finished, bool), CliError> {
    launch.command.stdin(Stdio::null());
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        launch.command.process_group(0);
    }
    let (tell, child) = mpsc::channel();
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let done = &done;
        let watcher = scope.spawn(move || watch(&child, stop, done));
        let started = move |pid| {
            let _sent = tell.send(pid);
        };
        let over = Over(done);
        let finished =
            process::run_streaming_into(launch, program, scrubber, output, errors, started);
        drop(over);
        let timed_out = watcher.join().unwrap_or(false);
        Ok((finished?, timed_out))
    })
}

/// Waits for a reason to stop the command, then stops it. Returns whether the time limit was
/// the reason.
fn watch(child: &Receiver<u32>, stop: &Stop, done: &AtomicBool) -> bool {
    // No process id: the command did not start.
    let Ok(pid) = child.recv() else {
        return false;
    };
    let deadline = stop.limit.map(|limit| Instant::now() + limit);
    while !done.load(Ordering::SeqCst) {
        let late = deadline.is_some_and(|deadline| Instant::now() >= deadline);
        if late || stop.asked.load(Ordering::SeqCst) {
            end(pid, stop, done);
            return late;
        }
        thread::sleep(POLL);
    }
    false
}

/// Ctrl-C to everything the command started, then harder signals to what stays.
#[cfg(unix)]
fn end(pid: u32, stop: &Stop, done: &AtomicBool) {
    use nix::sys::signal::{Signal, killpg};
    use nix::unistd::Pid;

    let Ok(pid) = i32::try_from(pid) else {
        return;
    };
    for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGKILL] {
        // The group may be gone already; nothing to do then.
        let _sent = killpg(Pid::from_raw(pid), signal);
        let mut until = Instant::now() + GRACE;
        while Instant::now() < until {
            if done.load(Ordering::SeqCst) {
                return;
            }
            if stop.hurry.load(Ordering::SeqCst) {
                until = until.min(Instant::now() + HURRY);
            }
            thread::sleep(POLL);
        }
    }
}

#[cfg(not(unix))]
fn end(pid: u32, _stop: &Stop, _done: &AtomicBool) {
    // `/T` ends the whole tree.
    let pid = pid.to_string();
    let mut taskkill = std::process::Command::new("taskkill");
    taskkill.args(["/T", "/F", "/PID", &pid]);
    let _ended = taskkill.stdout(Stdio::null()).status();
}

/// News from a running trace.
#[derive(Debug)]
pub enum Update {
    /// The command's output, scrubbed; stdout and stderr as they arrive.
    Output(Vec<u8>),
    /// What the hooks wrote since the last one.
    Events(Vec<TraceEvent>),
    /// The command ended: the last update, with what `trace --json` prints.
    Done(Box<Result<TraceData, CliError>>),
}

/// A traced command that runs in the background. Dropping it stops the command, with SIGKILL
/// after about a second if it stays.
pub struct Live {
    updates: Receiver<Update>,
    run: Arc<Run>,
    events: Arc<Mutex<Vec<TraceEvent>>>,
    stop: Stop,
    thread: Option<JoinHandle<()>>,
}

impl Live {
    /// Writes the hooks and starts `args.command` in `ctx.root`. It gets no input.
    pub fn start(ctx: &Context, args: &TraceArgs) -> Result<Self, CliError> {
        // A question would be lost on the app's screen, so a link out of the project is refused.
        let run = Arc::new(Run::prepare(ctx, args, false)?);
        // Its notes about hooks would write over the app's screen, so they are left out.
        let (command, _, _, audit) = hooked_command(ctx, args, &run.trace_file)?;
        let mut launch = Launch::from(command);
        let (scrubber, _) = values::scrub_set(ctx, None, None, None)?;
        let (sender, updates) = mpsc::channel();
        let events = Arc::default();
        let stop = Stop::after(args.time_limit);
        let background = Background {
            run: Arc::clone(&run),
            events: Arc::clone(&events),
            stop: stop.clone(),
            updates: sender,
        };
        let thread = thread::spawn(move || background.run(&mut launch, &scrubber, audit));
        Ok(Self {
            updates,
            run,
            events,
            stop,
            thread: Some(thread),
        })
    }

    /// The next update, if there is one. Never blocks.
    pub fn try_next(&mut self) -> Option<Update> {
        self.updates.try_recv().ok()
    }

    /// What the run did so far, with the allow file applied.
    pub fn data(&self) -> TraceData {
        let events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        self.run.data(&events, 0, &self.run.names)
    }

    /// Ctrl-C for the command and everything it started; SIGKILL follows if it stays. `Done`
    /// still comes.
    pub fn stop(&mut self) {
        self.stop.asked.store(true, Ordering::SeqCst);
    }
}

impl Drop for Live {
    fn drop(&mut self) {
        self.stop.hurry.store(true, Ordering::SeqCst);
        self.stop();
        let Some(running) = self.thread.take() else {
            return;
        };
        // Not a join: a program that left the process group can hold the output open for good.
        let deadline = Instant::now() + LEAVE;
        while !running.is_finished() && Instant::now() < deadline {
            thread::sleep(POLL);
        }
    }
}

/// The half of [`Live`] that runs the command.
struct Background {
    run: Arc<Run>,
    events: Arc<Mutex<Vec<TraceEvent>>>,
    stop: Stop,
    updates: Sender<Update>,
}

impl Background {
    fn run(self, launch: &mut Launch, scrubber: &Scrubber, audit: Option<deno::Audit>) {
        let done = self.finish(launch, scrubber, audit);
        // Nobody listens any more when the `Live` is being dropped.
        let _sent = self.updates.send(Update::Done(Box::new(done)));
    }

    fn finish(
        &self,
        launch: &mut Launch,
        scrubber: &Scrubber,
        audit: Option<deno::Audit>,
    ) -> Result<TraceData, CliError> {
        let program = self.run.args.command.first().cloned().unwrap_or_default();
        let each = |new: Vec<TraceEvent>| {
            let mut events = self.events.lock().unwrap_or_else(PoisonError::into_inner);
            events.extend_from_slice(&new);
            drop(events);
            let _sent = self.updates.send(Update::Events(new));
        };
        let (output, errors) = (Sink(self.updates.clone()), Sink(self.updates.clone()));
        let (finished, timed_out) = follow(self.run.trace_file.clone(), each, || {
            // Dropped with the closure, so Deno's last reads are in before the last look.
            let _audit = audit;
            run_stoppable(launch, &program, scrubber, output, errors, &self.stop)
        })?;
        self.run.finished(finished.exit_code, timed_out)
    }
}

/// The command's output, sent on as updates.
struct Sink(Sender<Update>);

impl Write for Sink {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let update = Update::Output(bytes.to_vec());
        match self.0.send(update) {
            Ok(()) => Ok(bytes.len()),
            Err(_) => Err(io::ErrorKind::BrokenPipe.into()),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::process::Command;

    use super::*;

    #[test]
    fn tail_gives_whole_lines_once() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("trace.jsonl");
        let line = r#"{"t":"read","var":"PORT","by":"app","runtime":"node"}"#;
        let mut tail = Tail::new(file.clone());
        assert_eq!(tail.read().len(), 0);
        std::fs::write(&file, format!("{line}\n{}", &line[..10])).unwrap();
        assert_eq!(tail.read().len(), 1);
        assert_eq!(tail.read().len(), 0);
        std::fs::write(&file, format!("{line}\n{line}\n")).unwrap();
        assert_eq!(tail.read().len(), 1);
    }

    #[test]
    fn knows_when_a_line_is_open() {
        let open = Arc::new(AtomicBool::new(false));
        let mut lines = Lines {
            to: Vec::new(),
            open: Arc::clone(&open),
        };
        lines.write_all(b"Read").unwrap();
        assert!(open.load(Ordering::SeqCst));
        lines.write_all(b"y\n").unwrap();
        assert!(!open.load(Ordering::SeqCst));
    }

    #[test]
    #[should_panic(expected = "boom")]
    fn following_ends_when_the_run_panics() {
        let dir = tempfile::tempdir().unwrap();
        follow(
            dir.path().join("trace.jsonl"),
            |_| {},
            || -> u8 { panic!("boom") },
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_ignores_signals_dies_fast_when_nobody_waits() {
        let mut command = Command::new("sh");
        command.args(["-c", "trap '' INT TERM; sleep 30"]);
        let mut launch = Launch::from(command);
        let stop = Stop::after(Some(Duration::from_millis(500)));
        stop.hurry.store(true, Ordering::SeqCst);
        let empty = Scrubber::empty();
        let started = Instant::now();
        run_stoppable(&mut launch, "sh", &empty, io::sink(), io::sink(), &stop).unwrap();
        assert!(started.elapsed() < Duration::from_secs(5));
    }

    #[cfg(unix)]
    #[test]
    fn a_time_limit_stops_the_whole_command() {
        let mut command = Command::new("sh");
        // The child of the shell holds the output open: it has to go too.
        command.args(["-c", "echo ready; sleep 30; echo late"]);
        let mut output = Vec::new();
        let stop = Stop::after(Some(Duration::from_millis(300)));
        let started = Instant::now();
        let (_, timed_out) = run_stoppable(
            &mut command.into(),
            "sh",
            &Scrubber::empty(),
            &mut output,
            io::sink(),
            &stop,
        )
        .unwrap();
        assert!(timed_out);
        assert_eq!(output, b"ready\n");
        assert!(started.elapsed() < Duration::from_secs(20));
    }

    #[cfg(unix)]
    #[test]
    fn a_command_that_ends_in_time_is_not_stopped() {
        let mut command = Command::new("sh");
        command.args(["-c", "exit 7"]);
        let mut launch = Launch::from(command);
        let stop = Stop::after(Some(Duration::from_secs(60)));
        let empty = Scrubber::empty();
        let (finished, timed_out) =
            run_stoppable(&mut launch, "sh", &empty, io::sink(), io::sink(), &stop).unwrap();
        assert_eq!((finished.exit_code, timed_out), (7, false));
    }
}
