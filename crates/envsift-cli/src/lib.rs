//! The `envsift` command line interface.
//!
//! `main.rs` only calls [`run`]. Commands live in [`commands`], one module each, so feature work
//! touches its own module plus additive dependency lines.

pub mod broker;
pub mod cli;
pub mod commands;
pub mod config;
pub mod error;
pub mod ops;
pub mod output;
pub mod report_page;
pub mod share;
pub mod telemetry;
pub mod ui;

use std::ffi::OsString;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use clap::FromArgMatches;

use crate::cli::{Cli, help};
use crate::commands::Context;
use crate::config::{Paths, process_env};
use crate::error::EXIT_USAGE;
use crate::output::Output;
use crate::telemetry::{CommandEvent, EXIT_WAIT, Endpoint, HttpTransport};

/// Parses the arguments, runs the command, records telemetry and returns the exit code.
pub fn run() -> ExitCode {
    let args: Vec<OsString> = std::env::args_os().collect();
    // Read before parsing, so that help and usage errors follow them too.
    if has_flag(&args, "--no-color") {
        anstream::ColorChoice::Never.write_global();
    }
    let cli = match parse(&args) {
        Ok(cli) => cli,
        Err(error) => {
            let _printed = error.print();
            if error.use_stderr() && has_flag(&args, "--json") {
                let _printed = Output::plain().json(&help::usage_error(&error).to_json());
            }
            let code = u8::try_from(error.exit_code()).unwrap_or(EXIT_USAGE);
            return ExitCode::from(code);
        }
    };
    let output = Output::from_args(&cli.global);
    ui::prompt::apply_theme();
    let paths = match Paths::resolve(&process_env) {
        Ok(paths) => paths,
        Err(error) => {
            output.failure(&error);
            return ExitCode::from(error.exit_code());
        }
    };
    let root = cli.global.directory.clone();
    let root = root.unwrap_or_else(|| PathBuf::from("."));
    let ctx = Context {
        output,
        paths,
        root,
    };

    let started = Instant::now();
    let result = commands::dispatch(&cli.command, &ctx);
    let event = CommandEvent {
        command: cli.command.name(),
        error_kind: result.as_ref().err().map(error::CliError::kind),
        duration: started.elapsed(),
    };
    let pending = telemetry::record(
        &ctx.paths.config,
        Endpoint::built_in(),
        &process_env,
        &event,
        HttpTransport,
        |notice| output.warn(notice),
    );

    let result = result.and_then(|status| match output::take_write_error() {
        Some(error) => Err(error),
        None => Ok(status),
    });
    let code = match result {
        Ok(status) => status.code(),
        Err(error) => {
            output.failure(&error);
            error.exit_code()
        }
    };
    if let Some(pending) = pending {
        pending.wait(EXIT_WAIT);
    }
    ExitCode::from(code)
}

fn parse(args: &[OsString]) -> Result<Cli, clap::Error> {
    let matches = help::command().try_get_matches_from(args)?;
    Cli::from_arg_matches(&matches).map_err(|error| error.format(&mut help::command()))
}

/// Whether a global flag is among envsift's own arguments, the ones before `--`.
fn has_flag(args: &[OsString], flag: &str) -> bool {
    let mut own = args.iter().skip(1).take_while(|arg| *arg != "--");
    own.any(|arg| arg == flag)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_flags_only_before_the_command_to_run() {
        let args = |line: &str| -> Vec<OsString> { line.split(' ').map(OsString::from).collect() };
        assert!(has_flag(&args("envsift scan --json"), "--json"));
        assert!(!has_flag(&args("envsift exec -- app --json"), "--json"));
        assert!(!has_flag(&args("envsift scan"), "--json"));
    }
}
