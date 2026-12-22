//! Terminal output: human text or `--json`.
//!
//! Data goes to stdout, messages to stderr. Commands describe what they show with
//! [`ui`](crate::ui) and print it with [`Output::page`]; the colors follow `--no-color`,
//! `NO_COLOR`, `CLICOLOR_FORCE` and `TERM`.
//!
//! Printing never panics. When the reader closes the pipe (`envsift scan | head`) the rest is
//! dropped and the command finishes normally. Any other failure to write to stdout, such as a
//! full disk, makes the run fail, see [`take_write_error`].

use std::io::{self, Write};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};

use serde::Serialize;

use crate::cli::GlobalArgs;
use crate::error::{Advice, CliError};
use crate::ui::{self, Page, Pairs, Text, Theme, Tone};

/// The first failure to write to stdout, except a closed pipe.
static WRITE_ERROR: Mutex<Option<io::Error>> = Mutex::new(None);

/// Whether a JSON document was printed. There must only be one.
static JSON_PRINTED: AtomicBool = AtomicBool::new(false);

/// Output settings for one run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Output {
    json: bool,
    quiet: bool,
    verbose: bool,
}

impl Output {
    /// Builds the output settings from the global flags and applies `--no-color`.
    pub fn from_args(args: &GlobalArgs) -> Self {
        if args.no_color {
            anstream::ColorChoice::Never.write_global();
        }
        Self {
            json: args.json,
            quiet: args.quiet,
            verbose: args.verbose,
        }
    }

    /// Settings for tests and library callers that need plain text.
    pub fn plain() -> Self {
        Self {
            json: false,
            quiet: false,
            verbose: false,
        }
    }

    /// The same settings for work behind the screen of the terminal app: only errors.
    #[must_use]
    pub fn silent(self) -> Self {
        Self {
            quiet: true,
            ..self
        }
    }

    /// Whether the user asked for JSON.
    pub fn is_json(self) -> bool {
        self.json
    }

    /// Whether the user asked for errors only.
    pub fn is_quiet(self) -> bool {
        self.quiet
    }

    /// Whether the user asked for details.
    pub fn is_verbose(self) -> bool {
        self.verbose
    }

    /// Prints the result of a command to stdout.
    pub fn page(self, page: &Page) {
        if !self.quiet {
            let text = page.render(Theme::stdout(), ui::stdout_width());
            write_stdout(text.as_bytes());
        }
    }

    /// Prints a line to stdout without layout. Prefer [`Output::page`].
    pub fn line(self, text: &str) {
        if !self.quiet {
            write_stdout(format!("{}\n", ui::escape(text)).as_bytes());
        }
    }

    /// Prints a success message to stdout.
    pub fn success(self, text: &str) {
        if !self.quiet {
            let line = message(Tone::Good, text, Theme::stdout(), ui::stdout_width());
            write_stdout(line.as_bytes());
        }
    }

    /// Prints a page to stderr: what people read before they answer a question.
    pub fn aside(self, page: &Page) {
        if !self.quiet {
            write_stderr(&page.render(Theme::stderr(), ui::stderr_width()));
        }
    }

    /// Prints a command to run next, and what it does, to stderr.
    pub fn next_step(self, command: &str, what: &str) {
        let mut page = Page::new();
        page.line(ui::next_step(command, what));
        self.aside(&page);
    }

    /// Prints a line of progress or context to stderr without layout.
    pub fn note(self, text: &str) {
        if !self.quiet {
            write_stderr(&format!("{}\n", ui::escape(text)));
        }
    }

    /// Prints a dimmed hint to stderr.
    pub fn hint(self, text: &str) {
        if !self.quiet {
            let painted = Theme::stderr().paint(&ui::dim(text));
            write_stderr(&format!("{painted}\n"));
        }
    }

    /// Prints a warning to stderr.
    pub fn warn(self, text: &str) {
        if !self.quiet {
            write_stderr(&stderr_message(Tone::Warn, text));
        }
    }

    /// Prints an error to stderr. Errors are shown even with `--quiet`. An error that stops
    /// the command is returned as a [`CliError`] instead.
    pub fn error(self, text: &str) {
        write_stderr(&stderr_message(Tone::Bad, text));
    }

    /// Prints the error that stopped the command: what happened, why, and what to do. With
    /// `--json` it is also the JSON document on stdout, unless there is one already.
    pub fn failure(self, error: &CliError) {
        self.error(&error.message());
        let Advice { why, next, usage } = error.advice();
        let mut rows = Pairs::new();
        for (label, text) in [("why", why), ("next", next), ("usage", usage)] {
            if let Some(text) = text {
                rows.row(label, ui::marked(&text));
            }
        }
        if !rows.is_empty() {
            let mut page = Page::new();
            page.add(rows);
            let width = ui::inset(ui::stderr_width(), 2);
            for line in page.render(Theme::stderr(), width).lines() {
                write_stderr(&format!("  {line}\n"));
            }
        }
        if self.json && !JSON_PRINTED.load(Ordering::Relaxed) {
            // A JSON value of strings and numbers always serializes.
            let _printed = self.json(&error.to_json());
        }
    }

    /// Prints detail to stderr when `--verbose` is set.
    pub fn detail(self, text: &str) {
        if self.verbose {
            self.hint(text);
        }
    }

    /// Prints a value as pretty JSON to stdout.
    pub fn json<T: Serialize>(self, value: &T) -> Result<(), CliError> {
        let text = serde_json::to_string_pretty(value)?;
        JSON_PRINTED.store(true, Ordering::Relaxed);
        write_stdout(format!("{text}\n").as_bytes());
        Ok(())
    }
}

/// Writes to stdout. See the [module docs](self) for what happens when that fails.
pub(crate) fn write_stdout(bytes: &[u8]) {
    let _spinner = ui::clear_line();
    let mut stream = anstream::stdout().lock();
    let written = stream.write_all(bytes).and_then(|()| stream.flush());
    if let Err(error) = written {
        if error.kind() != io::ErrorKind::BrokenPipe {
            let mut first = WRITE_ERROR.lock().unwrap_or_else(PoisonError::into_inner);
            first.get_or_insert(error);
        }
    }
}

/// Writes to stderr. There is nowhere to report a failure.
fn write_stderr(text: &str) {
    let _spinner = ui::clear_line();
    let _written = anstream::stderr().write_all(text.as_bytes());
}

/// The failure that kept output from reaching stdout, if there was one.
pub(crate) fn take_write_error() -> Option<CliError> {
    let mut first = WRITE_ERROR.lock().unwrap_or_else(PoisonError::into_inner);
    let error = first.take()?;
    Some(CliError::io("could not write the output", error))
}

fn stderr_message(tone: Tone, text: &str) -> String {
    message(tone, text, Theme::stderr(), ui::stderr_width())
}

/// A message with its sign, wrapped next to it.
fn message(tone: Tone, text: &str, theme: Theme, width: usize) -> String {
    let lines = ui::marked(text).wrap(ui::inset(width, 2));
    let mut message = String::new();
    for line in ui::hang(&(ui::mark(tone) + " "), &Text::from("  "), lines) {
        message.push_str(&theme.paint(&line));
        message.push('\n');
    }
    message
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wraps_messages_next_to_their_sign() {
        let shown = |width| message(Tone::Bad, "could not read `.env`", Theme::plain(), width);
        assert_eq!(shown(ui::UNLIMITED), "✗ could not read `.env`\n");
        assert_eq!(shown(18), "✗ could not read\n  `.env`\n");
    }
}
