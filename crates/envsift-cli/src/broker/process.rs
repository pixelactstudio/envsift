//! Running a child process with its stdout and stderr piped through a [`Scrubber`].
//!
//! [`run_streaming`] (exec, mask, trace) copies scrubbed output to envsift's own stdout and
//! stderr as it arrives and forwards signals. When these are a terminal, the command writes to
//! one too ([`Screen`]). [`run_captured`] (MCP) collects scrubbed output up to a limit, gives the
//! child no stdin and stops it after a timeout.
//!
//! The scrubber holds back bytes that may be the start of a secret. A few of them are shown when
//! the command finishes a line, when it writes to its other output, and when it pauses, for
//! example at a prompt. So both outputs stay in order on a terminal.

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use envsift_core::scrub::{ScrubStream, Scrubber};
use regex::bytes::Regex;

use super::lock::Launch;
#[cfg(unix)]
use super::screen::Screen;
use crate::error::CliError;
use crate::share::child;

/// Pipe reads return at most what the kernel buffered, 64 KiB by default on Linux. A buffer
/// that size keeps high-volume output to one read and one write per pipe refill.
const READ_BUFFER: usize = 64 * 1024;
/// How long to wait for output after the child exited (a background process may keep the
/// pipes open).
const DRAIN_GRACE: Duration = Duration::from_secs(2);
const POLL: Duration = Duration::from_millis(20);
/// How long a command has to be silent before it counts as waiting.
const PAUSE: Duration = Duration::from_millis(40);
/// Reads that can wait for the scrubber before the command has to wait.
const READS_IN_FLIGHT: usize = 4;

/// How a command ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Finished {
    /// Exit code (128 + signal when a signal stopped it on Unix).
    pub exit_code: u8,
    /// How many secrets were replaced in its output.
    pub hidden: usize,
    /// Whether its output looks like a service refused a key.
    pub looks_refused: bool,
}

/// What services and their libraries say about a key they do not accept.
static REFUSAL: LazyLock<Option<Regex>> = LazyLock::new(|| {
    let words = r"(?i)\b40[13]\b|unauthori[sz]ed|(?:invalid|incorrect)[ _]api[ _-]?key";
    Regex::new(words).ok()
});

fn looks_refused(output: &[u8]) -> bool {
    let refusal = REFUSAL.as_ref();
    refusal.is_some_and(|refusal| refusal.is_match(output))
}

/// Runs a command with stdin inherited and stdout/stderr scrubbed into envsift's own.
pub fn run_streaming(
    launch: &mut Launch,
    program: &str,
    scrubber: &Scrubber,
) -> Result<Finished, CliError> {
    let is_locked = launch.is_locked;
    let attach = |command: &mut Command| {
        // The terminal of a lock is not the one of this process.
        if is_locked {
            None
        } else {
            Screen::attach(command)
        }
    };
    let (output, errors) = (io::stdout(), io::stderr());
    stream(launch, program, scrubber, attach, output, errors, |_| {})
}

/// [`run_streaming`] into `output` and `errors`, telling `started` the process id, for a caller
/// that shows the output itself or stops the command.
pub fn run_streaming_into<O: Write + Send, E: Write + Send>(
    launch: &mut Launch,
    program: &str,
    scrubber: &Scrubber,
    output: O,
    errors: E,
    started: impl FnOnce(u32),
) -> Result<Finished, CliError> {
    let attach = |_: &mut Command| None;
    stream(launch, program, scrubber, attach, output, errors, started)
}

/// `attach` can give the command a screen in the place of one pipe or of both. What it shows goes
/// to `output`, or to `errors` when the screen is only for these.
fn stream<O: Write + Send, E: Write + Send>(
    launch: &mut Launch,
    program: &str,
    scrubber: &Scrubber,
    attach: impl FnOnce(&mut Command) -> Option<Screen>,
    output: O,
    errors: E,
    started: impl FnOnce(u32),
) -> Result<Finished, CliError> {
    let command = &mut launch.command;
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let screen = attach(command);
    let child = child::spawn(command, program);
    // Its output only ends when nobody else has the screen.
    command.stdout(Stdio::null()).stderr(Stdio::null());
    let mut child = child?;
    started(child.id());
    let shown = screen.as_ref().map(Screen::output);
    let mut shown = shown.map(|shown| Box::new(shown) as Source<'_>);
    let stdout: Option<(Source<'_>, bool)> = match child.stdout.take() {
        Some(pipe) => Some((Box::new(pipe), false)),
        None => shown.take().map(|s| (s, true)),
    };
    let stderr: Option<(Source<'_>, bool)> = match child.stderr.take() {
        Some(pipe) => Some((Box::new(pipe), false)),
        None => shown.map(|s| (s, true)),
    };
    let stdout = stdout.map(|(source, is_screen)| Pipe::new(source, output, is_screen));
    let stderr = stderr.map(|(source, is_screen)| Pipe::new(source, errors, is_screen));
    let pipes: Vec<Pipe<'_>> = stdout.into_iter().chain(stderr).collect();
    thread::scope(|scope| {
        let pump = scope.spawn(move || pump(pipes, scrubber));
        let (running, ended) = mpsc::channel::<()>();
        let pid = child.id();
        if let Some(screen) = &screen {
            scope.spawn(move || screen.follow(pid, &ended));
        }
        let code = child::wait_for(&mut child, program, launch.is_locked);
        let passed = pump.join().unwrap_or_default();
        drop(running);
        Ok(Finished {
            exit_code: code?,
            hidden: passed.hidden,
            looks_refused: passed.looks_refused,
        })
    })
}

/// Where output comes from.
type Source<'a> = Box<dyn Read + Send + 'a>;

/// Windows has none that works like this. The command gets pipes there.
#[cfg(not(unix))]
enum Screen {}

#[cfg(not(unix))]
impl Screen {
    fn attach(_command: &mut Command) -> Option<Self> {
        None
    }

    fn output(&self) -> io::Empty {
        match *self {}
    }

    fn follow(&self, _pid: u32, _ended: &Receiver<()>) {
        match *self {}
    }
}

/// Output of a captured run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Captured {
    /// Exit code (128 + signal when a signal stopped it on Unix).
    pub exit_code: u8,
    /// Scrubbed stdout, shortened to the limit.
    pub stdout: String,
    /// Scrubbed stderr, shortened to the limit.
    pub stderr: String,
    /// Whether stdout or stderr was shortened.
    pub truncated: bool,
    /// Whether the child was stopped because it ran too long.
    pub timed_out: bool,
    /// How many secrets were replaced in the output, and whether it looks like a refused key.
    pub passed: Passed,
}

/// What was noticed about output on its way through the scrubber.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Passed {
    /// How many secrets were replaced.
    pub hidden: usize,
    /// Whether it looks like a service refused a key.
    pub looks_refused: bool,
}

impl Passed {
    /// The same about two outputs together.
    fn and(self, other: Self) -> Self {
        Self {
            hidden: self.hidden + other.hidden,
            looks_refused: self.looks_refused || other.looks_refused,
        }
    }
}

/// Runs a command without stdin, collects scrubbed output (at most `limit` bytes per stream,
/// keeping the start and the end) and stops the child after `timeout`.
pub fn run_captured(
    launch: &mut Launch,
    program: &str,
    scrubber: &Scrubber,
    limit: usize,
    timeout: Duration,
) -> Result<Captured, CliError> {
    let command = &mut launch.command;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    own_process_group(command);
    let mut child = child::spawn(command, program)?;
    let scrubber = Arc::new(scrubber.clone());
    let stdout = Arc::new(Mutex::new(Capped::new(limit)));
    let stderr = Arc::new(Mutex::new(Capped::new(limit)));
    let mut pumps = Vec::new();
    if let Some(pipe) = child.stdout.take() {
        pumps.push(spawn_capture(pipe, &stdout, &scrubber));
    }
    if let Some(pipe) = child.stderr.take() {
        pumps.push(spawn_capture(pipe, &stderr, &scrubber));
    }

    let waited = wait_until(&mut child, Instant::now() + timeout)
        .map_err(|error| CliError::io(format!("waiting for {program}"), error))?;
    let timed_out = waited.is_none();
    let status = if let Some(status) = waited {
        status
    } else {
        stop(&mut child);
        child
            .wait()
            .map_err(|error| CliError::io(format!("stopping {program}"), error))?
    };
    let deadline = Instant::now() + DRAIN_GRACE;
    while pumps.iter().any(|pump| !pump.is_finished()) && Instant::now() < deadline {
        thread::sleep(POLL);
    }
    if pumps.iter().any(|pump| !pump.is_finished()) {
        // Something the command started still holds the pipes: stop it and keep what we have.
        stop(&mut child);
    }

    let passed = pumps
        .into_iter()
        .filter(thread::JoinHandle::is_finished)
        .filter_map(|pump| pump.join().ok())
        .fold(Passed::default(), Passed::and);
    let (stdout, stdout_cut) = take_text(&stdout);
    let (stderr, stderr_cut) = take_text(&stderr);
    Ok(Captured {
        exit_code: child::exit_code(status),
        stdout,
        stderr,
        truncated: stdout_cut || stderr_cut,
        timed_out,
        passed,
    })
}

fn spawn_capture<R>(
    pipe: R,
    sink: &Arc<Mutex<Capped>>,
    scrubber: &Arc<Scrubber>,
) -> thread::JoinHandle<Passed>
where
    R: Read + Send + 'static,
{
    let sink = SharedCapped(Arc::clone(sink));
    let scrubber = Arc::clone(scrubber);
    thread::spawn(move || pump(vec![Pipe::new(pipe, sink, false)], &scrubber))
}

fn take_text(capped: &Arc<Mutex<Capped>>) -> (String, bool) {
    let capped = capped.lock().unwrap_or_else(PoisonError::into_inner);
    capped.text()
}

/// One output of a command, or its screen, and where it goes.
struct Pipe<'a> {
    from: Source<'a>,
    to: Box<dyn Write + Send + 'a>,
    /// True when the source is a pseudoterminal shared by both outputs; do not stop reading it on
    /// write failure because the child needs its terminal to remain readable.
    is_screen: bool,
}

impl<'a> Pipe<'a> {
    fn new(from: impl Read + Send + 'a, to: impl Write + Send + 'a, is_screen: bool) -> Self {
        Self {
            from: Box::new(from),
            to: Box::new(to),
            is_screen,
        }
    }
}

/// What was read, and from which pipe. Empty at its end.
type Chunk = (usize, Vec<u8>);

/// Copies the pipes through the scrubber until their end. When the write end of a real pipe is
/// closed, the reader thread is stopped so the child gets a broken-pipe signal.
fn pump(pipes: Vec<Pipe<'_>>, scrubber: &Scrubber) -> Passed {
    let (sender, chunks) = mpsc::sync_channel(READS_IN_FLIGHT);
    thread::scope(|scope| {
        let mut sinks = Vec::new();
        for (index, pipe) in pipes.into_iter().enumerate() {
            // Screen sources must keep reading even when their write end closes.
            let stop = (!pipe.is_screen).then(|| Arc::new(AtomicBool::new(false)));
            sinks.push(Sink::new(scrubber, pipe.to, stop.clone()));
            // Reading blocks, so each pipe gets a thread: that is how pauses are noticed.
            let sender = sender.clone();
            scope.spawn(move || read_chunks(index, pipe.from, &sender, stop.as_deref()));
        }
        drop(sender);
        write_scrubbed(&chunks, sinks)
    })
}

fn read_chunks(
    index: usize,
    mut from: impl Read,
    sender: &SyncSender<Chunk>,
    stop: Option<&AtomicBool>,
) {
    let mut buffer = vec![0u8; READ_BUFFER];
    loop {
        if stop.is_some_and(|s| s.load(Ordering::Relaxed)) {
            break;
        }
        let read = match from.read(&mut buffer) {
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => 0,
        };
        let is_open = sender.send((index, buffer[..read].to_vec())).is_ok();
        if read == 0 || !is_open {
            break;
        }
    }
}

/// Where one output goes, and what it holds back.
struct Sink<'a> {
    /// `None` after the end of the output.
    stream: Option<ScrubStream<'a>>,
    to: Box<dyn Write + Send + 'a>,
    is_writable: bool,
    /// Scrubbed output that is not written yet.
    output: Vec<u8>,
    passed: Passed,
    /// Set when write fails; signals the reader thread to stop and close its end of the pipe.
    stop: Option<Arc<AtomicBool>>,
}

impl<'a> Sink<'a> {
    fn new(
        scrubber: &'a Scrubber,
        to: Box<dyn Write + Send + 'a>,
        stop: Option<Arc<AtomicBool>>,
    ) -> Self {
        Self {
            stream: Some(scrubber.stream()),
            to,
            is_writable: true,
            output: Vec::with_capacity(READ_BUFFER),
            passed: Passed::default(),
            stop,
        }
    }

    fn holds_back(&self) -> bool {
        let stream = self.stream.as_ref();
        stream.is_some_and(|stream| stream.held_back() > 0)
    }

    fn push(&mut self, chunk: &[u8]) {
        if let Some(stream) = &mut self.stream {
            stream.push(chunk, &mut self.output);
        }
        if chunk.ends_with(b"\n") {
            self.pause();
        }
        self.write();
    }

    /// Shows what is held back, unless it is too much of a secret.
    fn pause(&mut self) {
        if let Some(stream) = &mut self.stream {
            stream.pause(&mut self.output);
        }
        self.write();
    }

    fn finish(&mut self) {
        if let Some(stream) = self.stream.take() {
            self.passed.hidden = stream.finish(&mut self.output);
        }
        self.write();
    }

    fn write(&mut self) {
        // Words that two reads cut in half are not worth keeping output back for.
        self.passed.looks_refused |= looks_refused(&self.output);
        if self.is_writable && !self.output.is_empty() {
            let written = self.to.write_all(&self.output);
            self.is_writable = written.and_then(|()| self.to.flush()).is_ok();
            if !self.is_writable {
                // Signal the reader thread to stop. When it drops its end of the pipe the
                // child gets a broken-pipe signal and can exit.
                if let Some(stop) = &self.stop {
                    stop.store(true, Ordering::Relaxed);
                }
            }
        }
        self.output.clear();
    }
}

fn write_scrubbed(chunks: &Receiver<Chunk>, mut sinks: Vec<Sink<'_>>) -> Passed {
    let mut is_paused = false;
    loop {
        let next = if is_paused || !sinks.iter().any(Sink::holds_back) {
            chunks.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            chunks.recv_timeout(PAUSE)
        };
        is_paused = matches!(next, Err(RecvTimeoutError::Timeout));
        let (index, chunk) = match next {
            Ok(chunk) => chunk,
            Err(RecvTimeoutError::Timeout) => {
                sinks.iter_mut().for_each(Sink::pause);
                continue;
            }
            Err(RecvTimeoutError::Disconnected) => break,
        };
        // What the other output holds back was written before this.
        let others = sinks.iter_mut().enumerate();
        for (_, other) in others.filter(|(other, _)| *other != index) {
            other.pause();
        }
        if chunk.is_empty() {
            sinks[index].finish();
        } else {
            sinks[index].push(&chunk);
        }
    }
    sinks.iter_mut().for_each(Sink::finish);
    let passed = sinks.iter().map(|sink| sink.passed);
    passed.fold(Passed::default(), Passed::and)
}

fn wait_until(
    child: &mut Child,
    deadline: Instant,
) -> io::Result<Option<std::process::ExitStatus>> {
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Some(status));
        }
        if Instant::now() >= deadline {
            return Ok(None);
        }
        thread::sleep(POLL);
    }
}

/// Starts the child in its own process group so [`stop`] reaches everything it started.
#[cfg(unix)]
fn own_process_group(command: &mut Command) {
    use std::os::unix::process::CommandExt;
    command.process_group(0);
}

#[cfg(not(unix))]
fn own_process_group(_command: &mut Command) {}

/// Kills the child and, on Unix, its whole process group.
fn stop(child: &mut Child) {
    #[cfg(unix)]
    {
        use nix::sys::signal::{Signal, killpg};
        use nix::unistd::Pid;
        if let Ok(pid) = i32::try_from(child.id()) {
            // The group may be gone already; nothing to do then.
            let _killed = killpg(Pid::from_raw(pid), Signal::SIGKILL);
        }
    }
    let _killed = child.kill();
}

/// Keeps the first and the last `limit / 2` bytes of a stream.
#[derive(Debug, Default)]
struct Capped {
    head: Vec<u8>,
    tail: VecDeque<u8>,
    half: usize,
    dropped: usize,
}

impl Capped {
    fn new(limit: usize) -> Self {
        Self {
            half: limit / 2,
            ..Self::default()
        }
    }

    fn push(&mut self, bytes: &[u8]) {
        let room = self.half.saturating_sub(self.head.len()).min(bytes.len());
        let (head, rest) = bytes.split_at(room);
        self.head.extend_from_slice(head);
        self.tail.extend(rest.iter().copied());
        let excess = self.tail.len().saturating_sub(self.half);
        self.tail.drain(..excess);
        self.dropped += excess;
    }

    /// The kept text and whether anything was dropped.
    fn text(&self) -> (String, bool) {
        let mut bytes = self.head.clone();
        if self.dropped > 0 {
            let marker = format!("\n[... {} bytes omitted ...]\n", self.dropped);
            bytes.extend_from_slice(marker.as_bytes());
        }
        bytes.extend(self.tail.iter().copied());
        (
            String::from_utf8_lossy(&bytes).into_owned(),
            self.dropped > 0,
        )
    }
}

/// A [`Capped`] buffer shared with the thread that fills it.
struct SharedCapped(Arc<Mutex<Capped>>);

impl Write for SharedCapped {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let mut capped = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        capped.push(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::broker::lock;

    #[test]
    fn keeps_the_start_and_the_end() {
        let mut capped = Capped::new(8);
        capped.push(b"abcdefghij");
        capped.push(b"klmn");
        let (text, cut) = capped.text();
        assert!(cut);
        assert_eq!(text, "abcd\n[... 6 bytes omitted ...]\nklmn");
        let mut small = Capped::new(100);
        small.push(b"short");
        assert_eq!(small.text(), ("short".to_owned(), false));
    }

    #[test]
    fn pumps_through_the_scrubber() {
        let scrubber = Scrubber::new([("TOKEN", "value-that-is-secret")]).unwrap();
        let mut output = Vec::new();
        let pipe = Pipe::new(&b"a value-that-is-secret b"[..], &mut output, false);
        let passed = pump(vec![pipe], &scrubber);
        assert_eq!(output, b"a [TOKEN] b");
        assert_eq!(passed.hidden, 1);
        assert!(!passed.looks_refused);
    }

    #[test]
    fn notices_a_refused_key() {
        for text in [
            "Request failed with status code 401",
            "HTTP/1.1 403 Forbidden",
            "AuthenticationError: Incorrect API key provided",
            "{\"error\":\"invalid_api_key\"}",
            "Unauthorized",
        ] {
            assert!(looks_refused(text.as_bytes()), "{text}");
        }
        for text in ["2 failed, 1401 passed", "line 4030", "expected 3 to be 4"] {
            assert!(!looks_refused(text.as_bytes()), "{text}");
        }
    }

    #[test]
    fn shows_prompts_while_the_command_waits() {
        // Ends with the first letter of the secret, so the scrubber holds it back.
        let scrubber = Scrubber::new([("TOKEN", "value-that-is-secret")]).unwrap();
        let (sender, chunks) = mpsc::sync_channel(1);
        let shown = Arc::new(Mutex::new(Capped::new(1024)));
        let sink = SharedCapped(Arc::clone(&shown));
        thread::scope(|scope| {
            let writer = scope.spawn(move || {
                let sink = Sink::new(&scrubber, Box::new(sink), None);
                write_scrubbed(&chunks, vec![sink])
            });
            sender.send((0, b"Name of v".to_vec())).unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            while take_text(&shown).0 != "Name of v" && Instant::now() < deadline {
                thread::sleep(POLL);
            }
            assert_eq!(take_text(&shown).0, "Name of v");
            // It was the first letter of the secret after all.
            sender.send((0, b"alue-that-is-secret\n".to_vec())).unwrap();
            drop(sender);
            assert_eq!(writer.join().unwrap().hidden, 1);
            assert_eq!(take_text(&shown).0, "Name of v[TOKEN]\n");
        });
    }

    #[test]
    fn two_outputs_that_write_in_turns_stay_in_order() {
        let pairs = [
            ("DATABASE_URL", "postgres://app:hunter2hunter2@db/app"),
            ("TOKEN", "e-value-that-is-secret"),
        ];
        let scrubber = Scrubber::for_variables(pairs).unwrap();
        // Which output, what the command writes, and what is on the terminal then.
        let turns = [
            (0, "--once\n", "--once\n"),
            // The end of a line that is not finished waits.
            (1, "seeding with 1 variable", "seeding with 1 variabl"),
            (1, "\n", "e\n"),
            (0, "Connecting to postgres\n", "Connecting to postgres\n"),
            (1, "password: hunter2h", "password: "),
            (0, "ok\n", "ok\n"),
            (1, "unter2\n", "[DATABASE_URL]\n"),
            // It was a secret after all.
            (0, "The e-val", "The "),
            (1, "note\n", "e-valnote\n"),
            (0, "ue-that-is-secret\n", "[TOKEN]\n"),
            (0, "done", "don"),
            (1, "", "e"),
            (0, "", ""),
        ];
        let shown = Arc::new(Mutex::new(Capped::new(1024)));
        let sink = || Sink::new(&scrubber, Box::new(SharedCapped(Arc::clone(&shown))), None);
        let sinks = vec![sink(), sink()];
        let (sender, chunks) = mpsc::sync_channel(turns.len());
        let mut expected = String::new();
        for (index, written, now_shown) in turns {
            sender.send((index, written.as_bytes().to_vec())).unwrap();
            expected.push_str(now_shown);
        }
        drop(sender);
        assert_eq!(write_scrubbed(&chunks, sinks).hidden, 2);
        assert_eq!(take_text(&shown).0, expected);
    }

    #[cfg(unix)]
    fn shell(script: &str) -> Launch {
        let arguments = ["-c".to_owned(), script.to_owned()];
        lock::launch("sh", &arguments, ".".as_ref()).unwrap()
    }

    /// Runs a script on a screen for both streams, in the place of a terminal with 30 rows and
    /// 100 columns that gets the size `later` when the script runs. Returns what it showed.
    #[cfg(unix)]
    fn on_a_screen(script: &str, later: (u16, u16)) -> (Finished, String) {
        on_a_screen_for(script, later, (true, true))
    }

    /// The same with a pipe in the place of the screen for the output or for the errors.
    #[cfg(unix)]
    fn on_a_screen_for(
        script: &str,
        later: (u16, u16),
        (shows_output, shows_errors): (bool, bool),
    ) -> (Finished, String) {
        use rustix::termios::{Winsize, tcsetwinsize};

        let size = |(ws_row, ws_col)| Winsize {
            ws_row,
            ws_col,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        let (person, real) = crate::broker::screen::open().unwrap();
        tcsetwinsize(&person, size((30, 100))).unwrap();
        let shown = Arc::new(Mutex::new(Capped::new(1024)));
        let finished = stream(
            &mut shell(script),
            "sh",
            &Scrubber::new([("TOKEN", "value-that-is-secret")]).unwrap(),
            |command| Screen::attach_to(command, real.into(), shows_output, shows_errors).ok(),
            SharedCapped(Arc::clone(&shown)),
            SharedCapped(Arc::clone(&shown)),
            |_| tcsetwinsize(&person, size(later)).unwrap(),
        );
        (finished.unwrap(), take_text(&shown).0)
    }

    #[cfg(unix)]
    #[test]
    fn a_command_on_a_screen_sees_a_terminal() {
        let script = "test -t 1 && test -t 2 && stty size <&2; echo value-that-is-secret; \
                      echo oops >&2; exit 3";
        let (finished, shown) = on_a_screen(script, (30, 100));
        assert_eq!(finished.exit_code, 3);
        assert_eq!(finished.hidden, 1);
        assert_eq!(shown, "30 100\n[TOKEN]\noops\n");
    }

    #[cfg(unix)]
    #[test]
    fn two_outputs_on_a_screen_stay_in_order() {
        let script = "echo one; echo two >&2; printf three; echo ' four' >&2; \
                      echo value-that-is-secret; echo six >&2";
        let (finished, shown) = on_a_screen(script, (30, 100));
        assert_eq!(finished.hidden, 1);
        assert_eq!(shown, "one\ntwo\nthree four\n[TOKEN]\nsix\n");

        // Half of a secret stays hidden while the other output, which has a pipe, goes on.
        let script = "printf 'key value-that'; sleep 0.3; echo note >&2; sleep 0.3; \
                      printf '%s\\n' -is-secret";
        for shows in [(true, false), (false, true)] {
            let (finished, shown) = on_a_screen_for(script, (30, 100), shows);
            assert_eq!(finished.hidden, 1, "{shown}");
            assert_eq!(shown, "key note\n[TOKEN]\n");
        }
    }

    /// No key comes from a screen, so a pager must not open it to wait for one.
    #[cfg(unix)]
    #[test]
    fn a_screen_can_only_be_opened_to_write() {
        let script = "screen=$(tty <&2); (: < \"$screen\") 2> /dev/null || echo closed; \
                      echo written > \"$screen\"";
        assert_eq!(on_a_screen(script, (30, 100)).1, "closed\nwritten\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_screen_has_the_size_of_the_terminal() {
        let script = "for _ in $(seq 400); do \
                      [ \"$(stty size <&2)\" = '40 120' ] && echo wide && exit; sleep 0.05; done";
        assert_eq!(on_a_screen(script, (40, 120)).1, "wide\n");
    }

    #[cfg(unix)]
    #[test]
    fn captures_scrubbed_output_and_exit_codes() {
        let scrubber = Scrubber::new([("TOKEN", "value-that-is-secret")]).unwrap();
        let mut shell = shell("echo value-that-is-secret; echo oops >&2; exit 3");
        let captured =
            run_captured(&mut shell, "sh", &scrubber, 1024, Duration::from_secs(30)).unwrap();
        assert_eq!(captured.exit_code, 3);
        assert_eq!(captured.stdout, "[TOKEN]\n");
        assert_eq!(captured.stderr, "oops\n");
        assert!(!captured.truncated && !captured.timed_out);
        assert_eq!(captured.passed.hidden, 1);
    }

    #[cfg(unix)]
    #[test]
    fn stops_commands_that_run_too_long() {
        let mut shell = shell("echo started; sleep 30");
        let scrubber = Scrubber::empty();
        let patience = Duration::from_millis(300);
        let captured = run_captured(&mut shell, "sh", &scrubber, 1024, patience).unwrap();
        assert!(captured.timed_out);
        assert_eq!(captured.stdout, "started\n");
    }

    /// A writer that refuses all writes.
    #[cfg(unix)]
    struct ClosedWriter;

    #[cfg(unix)]
    impl io::Write for ClosedWriter {
        fn write(&mut self, _: &[u8]) -> io::Result<usize> {
            Err(io::Error::other("closed"))
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

    #[cfg(unix)]
    #[test]
    fn closed_reader_stops_endless_command() {
        // The command writes forever; the writer refuses all bytes immediately.
        // With the stop flag the reader thread exits quickly; without it the pump
        // would run until the process is killed.
        let mut child = std::process::Command::new("sh")
            .args(["-c", "while true; do printf x; done"])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let stdout = child.stdout.take().unwrap();
        let scrubber = Scrubber::empty();
        let pipe = Pipe::new(stdout, ClosedWriter, false);
        let start = std::time::Instant::now();
        pump(vec![pipe], &scrubber);
        let _ = child.kill();
        let _ = child.wait();
        assert!(
            start.elapsed() < Duration::from_secs(5),
            "pump did not stop within 5 s after writer closed: {:?}",
            start.elapsed()
        );
    }

    #[cfg(unix)]
    #[test]
    fn stderr_completes_when_stdout_is_closed() {
        // stdout writer closes immediately; stderr should still deliver its output.
        let script = "echo stdout; echo error >&2";
        let mut child = std::process::Command::new("sh")
            .args(["-c", script])
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        let (stdout, stderr) = (child.stdout.take().unwrap(), child.stderr.take().unwrap());
        let captured = Arc::new(Mutex::new(Capped::new(1024)));
        let scrubber = Scrubber::empty();
        let pipes = vec![
            Pipe::new(stdout, ClosedWriter, false),
            Pipe::new(stderr, SharedCapped(Arc::clone(&captured)), false),
        ];
        pump(pipes, &scrubber);
        let _ = child.wait();
        assert_eq!(take_text(&captured).0, "error\n");
    }
}
