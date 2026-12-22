//! Running a child process with its stdout and stderr piped through a [`Scrubber`].
//!
//! [`run_streaming`] (exec, mask, trace) copies scrubbed output to envsift's own stdout and
//! stderr as it arrives and forwards signals. When these are a terminal, the command writes to
//! one too ([`Screen`]). [`run_captured`] (MCP) collects scrubbed output up to a limit, gives the
//! child no stdin and stops it after a timeout.
//!
//! The scrubber holds back bytes that may be the start of a secret. When a command pauses, for
//! example at a prompt, a few held-back bytes are shown after [`PAUSE`].

use std::collections::VecDeque;
use std::io::{self, Read, Write};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::sync::{Arc, LazyLock, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use envsift_core::scrub::Scrubber;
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
    let stdout: Option<Source<'_>> = match child.stdout.take() {
        Some(pipe) => Some(Box::new(pipe)),
        None => shown.take(),
    };
    let stderr: Option<Source<'_>> = match child.stderr.take() {
        Some(pipe) => Some(Box::new(pipe)),
        None => shown,
    };
    thread::scope(|scope| {
        let out = stdout.map(|source| scope.spawn(move || pump(source, output, scrubber)));
        let err = stderr.map(|source| scope.spawn(move || pump(source, errors, scrubber)));
        let (running, ended) = mpsc::channel::<()>();
        let pid = child.id();
        if let Some(screen) = &screen {
            scope.spawn(move || screen.follow(pid, &ended));
        }
        let code = child::wait_for(&mut child, program, launch.is_locked);
        let pumps = [out, err].into_iter().flatten();
        let passed: Vec<Passed> = pumps.filter_map(|pump| pump.join().ok()).collect();
        drop(running);
        Ok(Finished {
            exit_code: code?,
            hidden: passed.iter().map(|passed| passed.hidden).sum(),
            looks_refused: passed.iter().any(|passed| passed.looks_refused),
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
        .fold(Passed::default(), |all, passed| Passed {
            hidden: all.hidden + passed.hidden,
            looks_refused: all.looks_refused || passed.looks_refused,
        });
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
    thread::spawn(move || pump(pipe, sink, &scrubber))
}

fn take_text(capped: &Arc<Mutex<Capped>>) -> (String, bool) {
    let capped = capped.lock().unwrap_or_else(PoisonError::into_inner);
    capped.text()
}

/// Copies `reader` to `writer` through the scrubber until end of file. Write errors (a closed
/// stdout, for example) stop the copying but not the reading, so the child never blocks on a full
/// pipe.
fn pump<R: Read + Send, W: Write>(reader: R, writer: W, scrubber: &Scrubber) -> Passed {
    let (sender, chunks) = mpsc::sync_channel(READS_IN_FLIGHT);
    thread::scope(|scope| {
        // Reading blocks, so it gets its own thread: that is how pauses are noticed.
        scope.spawn(move || read_chunks(reader, &sender));
        write_scrubbed(&chunks, writer, scrubber)
    })
}

fn read_chunks<R: Read>(mut reader: R, sender: &SyncSender<Vec<u8>>) {
    let mut buffer = vec![0u8; READ_BUFFER];
    loop {
        let read = match reader.read(&mut buffer) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        if sender.send(buffer[..read].to_vec()).is_err() {
            break;
        }
    }
}

fn write_scrubbed<W: Write>(
    chunks: &Receiver<Vec<u8>>,
    mut writer: W,
    scrubber: &Scrubber,
) -> Passed {
    let mut stream = scrubber.stream();
    let mut output = Vec::with_capacity(READ_BUFFER);
    let mut writable = true;
    let mut is_refused = false;
    let mut write = |output: &mut Vec<u8>| {
        // Words that two reads cut in half are not worth keeping output back for.
        is_refused = is_refused || looks_refused(output);
        if writable && !output.is_empty() {
            writable = writer
                .write_all(output)
                .and_then(|()| writer.flush())
                .is_ok();
        }
        output.clear();
    };
    let mut paused = false;
    loop {
        let next = if paused || stream.held_back() == 0 {
            chunks.recv().map_err(|_| RecvTimeoutError::Disconnected)
        } else {
            chunks.recv_timeout(PAUSE)
        };
        match &next {
            Ok(chunk) => stream.push(chunk, &mut output),
            Err(RecvTimeoutError::Timeout) => stream.pause(&mut output),
            Err(RecvTimeoutError::Disconnected) => break,
        }
        paused = matches!(next, Err(RecvTimeoutError::Timeout));
        write(&mut output);
    }
    let hidden = stream.finish(&mut output);
    write(&mut output);
    Passed {
        hidden,
        looks_refused: is_refused,
    }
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
        let passed = pump(&b"a value-that-is-secret b"[..], &mut output, &scrubber);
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
            let writer = scope.spawn(move || write_scrubbed(&chunks, sink, &scrubber));
            sender.send(b"Name of v".to_vec()).unwrap();
            let deadline = Instant::now() + Duration::from_secs(20);
            while take_text(&shown).0 != "Name of v" && Instant::now() < deadline {
                thread::sleep(POLL);
            }
            assert_eq!(take_text(&shown).0, "Name of v");
            drop(sender);
            assert_eq!(writer.join().unwrap(), Passed::default());
        });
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
            |command| Screen::attach_to(command, real.into(), true, true).ok(),
            SharedCapped(Arc::clone(&shown)),
            io::sink(),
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
}
