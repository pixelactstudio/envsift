//! Terminal output: human text or `--json`, with color that respects `NO_COLOR`.
//!
//! Text goes through `anstream`, which strips ANSI codes when the stream is not a terminal,
//! when `NO_COLOR` is set, or after `--no-color`. Data goes to stdout, messages to stderr.

use anstream::{eprintln, println};
use owo_colors::OwoColorize;
use serde::Serialize;

use crate::cli::GlobalArgs;
use crate::error::CliError;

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

    /// Whether the user asked for JSON.
    pub fn is_json(self) -> bool {
        self.json
    }

    /// Whether the user asked for errors only.
    pub fn is_quiet(self) -> bool {
        self.quiet
    }

    /// Prints a line of human output to stdout.
    pub fn line(self, text: &str) {
        if !self.quiet {
            println!("{text}");
        }
    }

    /// Prints a success message to stdout.
    pub fn success(self, text: &str) {
        if !self.quiet {
            println!("{} {text}", "✓".green());
        }
    }

    /// Prints a warning to stderr.
    pub fn warn(self, text: &str) {
        if !self.quiet {
            eprintln!("{} {text}", "!".yellow());
        }
    }

    /// Prints an error to stderr. Errors are shown even with `--quiet`.
    pub fn error(self, text: &str) {
        eprintln!("{} {text}", "✗".red());
    }

    /// Prints detail to stderr when `--verbose` is set.
    pub fn detail(self, text: &str) {
        if self.verbose {
            eprintln!("{}", text.dimmed());
        }
    }

    /// Prints a value as pretty JSON to stdout.
    pub fn json<T: Serialize>(self, value: &T) -> Result<(), CliError> {
        let text = serde_json::to_string_pretty(value)?;
        println!("{text}");
        Ok(())
    }
}
