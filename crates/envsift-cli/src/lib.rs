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
pub mod tui;
pub mod ui;

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Instant;

use clap::FromArgMatches;
use clap::error::ErrorKind;

use crate::cli::{Cli, GlobalArgs, help};
use crate::commands::{CommandResult, Context};
use crate::config::{Paths, process_env};
use crate::error::{CliError, EXIT_OK};
use crate::output::Output;
use crate::telemetry::{CommandEvent, EXIT_WAIT, Endpoint, HttpTransport};

/// Parses the arguments, runs the command, records telemetry and returns the exit code.
pub fn run() -> ExitCode {
    let mut args: Vec<OsString> = std::env::args_os().collect();
    if let Some(code) = broker::lock::helper(&args) {
        return code;
    }
    // Read before parsing, so that help and usage errors follow them too.
    if has_flag(&args, "--no-color") {
        anstream::ColorChoice::Never.write_global();
    }
    let mut parsed = parse(&args);
    if parsed.as_ref().is_err_and(|error| opens_app(error, &args)) {
        args.push("ui".into());
        parsed = parse(&args);
    }
    let cli = match parsed {
        Ok(cli) => cli,
        Err(error) => return ExitCode::from(explain_and_stop(&error, &args)),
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
    let result = check_folder(cli.global.directory.as_deref())
        .and_then(|()| broker::lock::start_work())
        .and_then(|()| commands::dispatch(&cli.command, &ctx));
    if broker::lock::is_inside() {
        // The settings outside, also "no telemetry", cannot be trusted to be visible in here.
        return finish(output, result);
    }
    let event = CommandEvent {
        command: cli.command.name(),
        error_kind: result.as_ref().err().map(CliError::kind),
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

    let code = finish(output, result);
    if let Some(pending) = pending {
        pending.wait(EXIT_WAIT);
    }
    code
}

/// Prints the error of a command, if there is one, and returns the exit code.
fn finish(output: Output, result: CommandResult) -> ExitCode {
    let result = result.and_then(|status| match output::take_write_error() {
        Some(error) => Err(error),
        None => Ok(status),
    });
    ExitCode::from(match result {
        Ok(status) => status.code(),
        Err(error) => {
            output.failure(&error);
            error.exit_code()
        }
    })
}

fn parse(args: &[OsString]) -> Result<Cli, clap::Error> {
    let matches = help::command().try_get_matches_from(args)?;
    Cli::from_arg_matches(&matches).map_err(|error| error.format(&mut help::command()))
}

/// Whether envsift was started without a command, by a person who can use the terminal app.
/// Scripts and pipes get the help, as always.
fn opens_app(error: &clap::Error, args: &[OsString]) -> bool {
    let is_missing = matches!(
        error.kind(),
        ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand | ErrorKind::MissingSubcommand
    );
    is_missing && !help::names_a_command(args) && !has_flag(args, "--json") && tui::is_usable()
}

/// Prints the help or version that was asked for, or a usage error. Returns the exit code.
fn explain_and_stop(error: &clap::Error, args: &[OsString]) -> u8 {
    let json = has_flag(args, "--json");
    let output = Output::from_args(&GlobalArgs {
        json,
        ..GlobalArgs::default()
    });
    if !error.use_stderr() {
        output::write_stdout(error.render().ansi().to_string().as_bytes());
        return match output::take_write_error() {
            Some(error) => {
                output.failure(&error);
                error.exit_code()
            }
            None => EXIT_OK,
        };
    }
    let usage = help::usage_error(error, args);
    if error.kind() == ErrorKind::DisplayHelpOnMissingArgumentOrSubcommand && !json {
        // The help says more than the error.
        let _printed = error.print();
    } else {
        output.failure(&usage);
    }
    usage.exit_code()
}

/// `-C` must name a folder. Checked here, so that every command says the same.
fn check_folder(folder: Option<&Path>) -> Result<(), CliError> {
    let Some(folder) = folder.filter(|folder| !folder.is_dir()) else {
        return Ok(());
    };
    let what = if folder.exists() {
        "something that is not a folder"
    } else {
        "a folder that does not exist"
    };
    Err(
        CliError::Usage(format!("cannot run in {}", folder.display()))
            .why(format!("`-C` points to {what}"))
            .next_step("check the path after `-C`"),
    )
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
