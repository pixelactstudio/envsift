//! Taking over the terminal and giving it back in every case: at the end, when the program
//! panics, when it is told to stop, and while another program runs in it.

use std::io::{self, BufWriter, IsTerminal, Stdout, Write};
use std::panic;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
#[cfg(unix)]
use std::time::{Duration, Instant};

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use ratatui_core::terminal::{Frame, Terminal};
use ratatui_crossterm::CrosstermBackend;
use ratatui_crossterm::crossterm::cursor::Show;
use ratatui_crossterm::crossterm::event::{
    DisableBracketedPaste, DisableFocusChange, DisableMouseCapture, EnableBracketedPaste,
    EnableFocusChange, EnableMouseCapture,
};
use ratatui_crossterm::crossterm::terminal::{
    BeginSynchronizedUpdate, EndSynchronizedUpdate, EnterAlternateScreen, LeaveAlternateScreen,
    SetTitle, disable_raw_mode, enable_raw_mode,
};
use ratatui_crossterm::crossterm::{execute, queue};

use crate::config::process_env;
use crate::error::CliError;
use crate::ui;

/// Whether the screen is ours right now. The panic hook and [`Screen`] both look at it.
static TAKEN: AtomicBool = AtomicBool::new(false);

/// What a thread in the background said when it panicked. Printing it at once would land in the
/// middle of the screen.
static LAST_WORDS: Mutex<Option<String>> = Mutex::new(None);

/// How often to look whether the terminal is still there.
#[cfg(unix)]
const WATCH: Duration = Duration::from_millis(500);

/// How long the app gets to end in order after a signal, or when its terminal is gone. Also
/// enough to end a traced command, whatever it does about signals.
#[cfg(unix)]
const GRACE: Duration = Duration::from_millis(1500);

/// How long stopping may take. Nothing stops an app that no shell looks after.
#[cfg(unix)]
const STOPPING: Duration = Duration::from_millis(500);

/// Room for a full redraw of a large window.
const FRAME_BYTES: usize = 64 * 1024;

/// Whether this terminal can show the app: a person types into it and it understands escape
/// codes.
pub fn is_usable() -> bool {
    let term = process_env("TERM").unwrap_or_default();
    io::stdin().is_terminal() && io::stdout().is_terminal() && term != "dumb"
}

/// The terminal while the app has it. Dropping it gives it back.
pub struct Screen {
    terminal: Terminal<CrosstermBackend<BufWriter<Stdout>>>,
}

impl Screen {
    /// Takes over the terminal.
    pub fn open() -> Result<Self, CliError> {
        restore_after_panic();
        // One write per frame, which matters over SSH.
        let out = BufWriter::with_capacity(FRAME_BYTES, io::stdout());
        let terminal = Terminal::new(CrosstermBackend::new(out)).map_err(failed)?;
        let mut screen = Self { terminal };
        screen.take()?;
        Ok(screen)
    }

    fn take(&mut self) -> Result<(), CliError> {
        // Set first: when something below fails, everything is undone.
        TAKEN.store(true, Ordering::SeqCst);
        enable_raw_mode().map_err(failed)?;
        let mut out = io::stdout();
        // 22;2t remembers the title of the window, 23;2t brings it back.
        out.write_all(b"\x1b[22;2t").map_err(failed)?;
        execute!(
            out,
            EnterAlternateScreen,
            EnableMouseCapture,
            EnableBracketedPaste,
            EnableFocusChange,
        )
        .map_err(failed)?;
        self.terminal.clear().map_err(failed)
    }

    /// Draws one frame. The terminal shows it at once, not line by line.
    pub fn draw(&mut self, render: impl FnOnce(&mut Frame<'_>)) -> Result<(), CliError> {
        queue!(io::stdout(), BeginSynchronizedUpdate).map_err(failed)?;
        let drawn = self.terminal.draw(render).map(|_| ());
        execute!(io::stdout(), EndSynchronizedUpdate).map_err(failed)?;
        drawn.map_err(failed)
    }

    /// Sets the title of the window and rings the bell, which also marks the tab in tmux and in
    /// most terminals.
    pub fn call(&mut self, title: &str, bell: bool) {
        let out = self.terminal.backend_mut();
        // Decoration: the app goes on without it.
        let _titled = execute!(out, SetTitle(ui::escape(title)));
        if bell {
            let _rang = out.write_all(b"\x07").and_then(|()| out.flush());
        }
    }

    /// Asks the terminal to put `text` on the clipboard. Works over SSH and in tmux when the
    /// terminal allows it.
    pub fn copy(&mut self, text: &str) -> Result<(), CliError> {
        let out = self.terminal.backend_mut();
        write!(out, "\x1b]52;c;{}\x07", STANDARD.encode(text))
            .and_then(|()| out.flush())
            .map_err(failed)
    }

    /// Gives the terminal back while `work` runs, and takes it again.
    pub fn lend<T>(&mut self, work: impl FnOnce() -> T) -> Result<T, CliError> {
        give_back();
        let result = work();
        self.take()?;
        Ok(result)
    }
}

impl Drop for Screen {
    fn drop(&mut self) {
        give_back();
        let mut words = LAST_WORDS.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(words) = words.take() {
            let _written = writeln!(io::stderr(), "{words}");
        }
    }
}

fn failed(error: io::Error) -> CliError {
    CliError::io("could not use the terminal", error)
}

/// Undoes [`Screen::take`], once. Errors do not matter: there is nothing else to try.
fn give_back() {
    if !TAKEN.swap(false, Ordering::SeqCst) {
        return;
    }
    let mut out = io::stdout();
    let _left = execute!(
        out,
        EndSynchronizedUpdate,
        DisableFocusChange,
        DisableBracketedPaste,
        DisableMouseCapture,
        LeaveAlternateScreen,
        Show,
    );
    let _title = out.write_all(b"\x1b[23;2t").and_then(|()| out.flush());
    let _cooked = disable_raw_mode();
}

/// Makes a panic of the app give the terminal back before it prints anything. One in the
/// background leaves the screen alone; its message is printed at the end.
fn restore_after_panic() {
    let screen_thread = thread::current().id();
    let print = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if thread::current().id() == screen_thread {
            give_back();
            print(info);
        } else if TAKEN.load(Ordering::SeqCst) {
            let mut words = LAST_WORDS.lock().unwrap_or_else(PoisonError::into_inner);
            words.get_or_insert(info.to_string());
        } else {
            print(info);
        }
    }));
}

/// Notes requests to stop, so that the app can end in order.
pub struct Stop {
    ended: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
}

impl Stop {
    /// Listens to the signals that end a program.
    pub fn listen() -> Self {
        let stop = Self {
            ended: Arc::default(),
            interrupted: Arc::default(),
        };
        // Without these a signal ends the program right away, as always.
        #[cfg(unix)]
        {
            use signal_hook::consts::{SIGHUP, SIGINT, SIGTERM};

            let signals = [
                (SIGINT, &stop.interrupted),
                (SIGHUP, &stop.ended),
                (SIGTERM, &stop.ended),
            ];
            for (signal, flag) in signals {
                let _listening = signal_hook::flag::register(signal, Arc::clone(flag));
            }
            let ended = Arc::clone(&stop.ended);
            thread::spawn(move || {
                // When the shell lives on without its terminal, no signal comes.
                while !ended.load(Ordering::SeqCst) && io::stdin().is_terminal() {
                    thread::sleep(WATCH);
                }
                ended.store(true, Ordering::SeqCst);
                // Without a terminal, reading a key never returns and keeps a processor busy.
                thread::sleep(GRACE);
                give_back();
                std::process::exit(1);
            });
        }
        // Ctrl-C is a key while the app has the terminal. While another program has it, only
        // that one stops.
        #[cfg(windows)]
        let _listening = ctrlc::set_handler(|| {});
        stop
    }

    /// Is set when the app has to end, also while reading a key does not return.
    pub fn ended(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.ended)
    }

    /// Whether the program was told to stop.
    pub fn is_requested(&self) -> bool {
        self.ended.load(Ordering::SeqCst) || self.interrupted.load(Ordering::SeqCst)
    }

    /// Forgets a Ctrl-C that was meant for another program.
    pub fn forget(&self) {
        self.interrupted.store(false, Ordering::SeqCst);
    }
}

/// Puts the app into the background like Ctrl-Z does for other programs. Returns after `fg`.
#[cfg(unix)]
pub fn suspend() {
    use nix::sys::signal::{Signal, kill};
    use nix::unistd::Pid;
    use signal_hook::consts::SIGCONT;

    let is_back = Arc::new(AtomicBool::new(false));
    let listening = signal_hook::flag::register(SIGCONT, Arc::clone(&is_back));
    let start = Instant::now();
    // The whole group, like the terminal does it: npm may have started envsift, and the shell
    // waits for npm.
    let _stopped = kill(Pid::from_raw(0), Signal::SIGTSTP);
    // Another thread may get the signal, and then this one runs on for a moment. It must not take
    // the terminal while the shell gets it.
    while !is_back.load(Ordering::SeqCst) && start.elapsed() < STOPPING {
        thread::sleep(Duration::from_millis(10));
    }
    if let Ok(listening) = listening {
        signal_hook::low_level::unregister(listening);
    }
}
