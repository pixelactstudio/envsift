//! Progress for slow work, on stderr.

use std::io::{self, IsTerminal, Write};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use super::text::{Text, accent, dim};
use super::{Theme, stderr_width};
use crate::config::process_env;
use crate::output::Output;

static FRAMES: [&str; 10] = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"];

/// Work that is done sooner than this shows no spinner.
const DELAY: Duration = Duration::from_millis(200);
const TICK: Duration = Duration::from_millis(80);

/// Goes to the start of the line and clears it.
const CLEAR: &[u8] = b"\r\x1b[2K";

/// Whether a spinner is on the terminal right now. Locked by whoever writes.
static SHOWN: Mutex<bool> = Mutex::new(false);

enum Update {
    Label(String),
    Progress(usize, usize),
}

/// Shows that something slow is running, until it is dropped:
///
/// ```no_run
/// use envsift_cli::output::Output;
/// use envsift_cli::ui::Spinner;
///
/// let spinner = Spinner::start(Output::plain(), "Asking Vercel");
/// spinner.progress(3, 12);
/// drop(spinner);
/// ```
///
/// It appears after 200 ms, only when stderr is a terminal, and never with `--quiet`. Drop it
/// before asking a question with [`prompt`](super::prompt).
#[must_use = "the spinner stops when it is dropped"]
pub struct Spinner {
    running: Option<(Sender<Update>, JoinHandle<()>)>,
}

impl Spinner {
    /// Starts the spinner.
    pub fn start(output: Output, label: &str) -> Self {
        if output.is_quiet() || !can_animate() {
            return Self { running: None };
        }
        let (sender, receiver) = mpsc::channel();
        let label = label.to_owned();
        let thread = thread::Builder::new().spawn(move || animate(&receiver, label));
        Self {
            running: thread.ok().map(|thread| (sender, thread)),
        }
    }

    /// Changes the text.
    pub fn label(&self, text: &str) {
        self.send(Update::Label(text.to_owned()));
    }

    /// Shows how much is done, for example `3/12`.
    pub fn progress(&self, done: usize, total: usize) {
        self.send(Update::Progress(done, total));
    }

    fn send(&self, update: Update) {
        if let Some((sender, _)) = &self.running {
            // The thread only stops early when it cannot draw; the work goes on.
            let _sent = sender.send(update);
        }
    }
}

impl Drop for Spinner {
    fn drop(&mut self) {
        if let Some((sender, thread)) = self.running.take() {
            drop(sender);
            let _joined = thread.join();
        }
    }
}

/// Removes a visible spinner. Nothing else is drawn while the guard lives.
pub(crate) fn clear_line() -> MutexGuard<'static, bool> {
    let mut shown = SHOWN.lock().unwrap_or_else(PoisonError::into_inner);
    if *shown {
        let _cleared = io::stderr().write_all(CLEAR);
        *shown = false;
    }
    shown
}

fn can_animate() -> bool {
    if !io::stderr().is_terminal() {
        return false;
    }
    if cfg!(windows) {
        // Creating the stream turns escape codes on, where the console has them.
        anstream::stderr().current_choice() == anstream::ColorChoice::AlwaysAnsi
    } else {
        process_env("TERM").is_some_and(|term| term != "dumb")
    }
}

fn animate(updates: &Receiver<Update>, mut label: String) {
    let theme = Theme::stderr();
    let mut progress = None;
    let mut frames = FRAMES.iter().cycle();
    let mut next = Instant::now() + DELAY;
    loop {
        let now = Instant::now();
        if now >= next {
            let sign = frames.next().copied().unwrap_or_default();
            draw(theme, sign, &label, progress);
            next = now + TICK;
        }
        match updates.recv_timeout(next.saturating_duration_since(now)) {
            Ok(Update::Label(text)) => label = text,
            Ok(Update::Progress(done, total)) => progress = Some((done, total)),
            Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    drop(clear_line());
}

fn draw(theme: Theme, sign: &str, label: &str, progress: Option<(usize, usize)>) {
    let line = frame(sign, label, progress).shorten(stderr_width().saturating_sub(1));
    let mut shown = clear_line();
    let _drawn = io::stderr().write_all(theme.paint(&line).as_bytes());
    *shown = true;
}

fn frame(sign: &str, label: &str, progress: Option<(usize, usize)>) -> Text {
    let line = accent(sign) + " " + label;
    match progress {
        Some((done, total)) => line + dim(format!("  {done}/{total}")),
        None => line,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cli::GlobalArgs;

    #[test]
    fn draws_the_label_and_progress() {
        let shown = |progress| Theme::plain().paint(&frame("⠋", "Asking Vercel", progress));
        assert_eq!(shown(None), "⠋ Asking Vercel");
        assert_eq!(shown(Some((3, 12))), "⠋ Asking Vercel  3/12");
    }

    #[test]
    fn stops_when_dropped() {
        let (sender, receiver) = mpsc::channel();
        let thread = thread::spawn(move || animate(&receiver, "x".to_owned()));
        let spinner = Spinner {
            running: Some((sender, thread)),
        };
        spinner.label("y");
        spinner.progress(1, 2);
        drop(spinner);
        assert!(!*clear_line());
    }

    #[test]
    fn is_silent_when_quiet() {
        let quiet = GlobalArgs {
            quiet: true,
            ..GlobalArgs::default()
        };
        let spinner = Spinner::start(Output::from_args(&quiet), "x");
        assert!(spinner.running.is_none());
    }
}
