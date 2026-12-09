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

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Instant;

use clap::Parser;

use crate::cli::Cli;
use crate::commands::Context;
use crate::config::{Paths, process_env};
use crate::error::EXIT_USAGE;
use crate::output::Output;
use crate::telemetry::{CommandEvent, EXIT_WAIT, Endpoint, HttpTransport};

/// Parses the arguments, runs the command, records telemetry and returns the exit code.
pub fn run() -> ExitCode {
    let cli = match Cli::try_parse() {
        Ok(cli) => cli,
        Err(error) => {
            let _printed = error.print();
            let code = u8::try_from(error.exit_code()).unwrap_or(EXIT_USAGE);
            return ExitCode::from(code);
        }
    };
    let output = Output::from_args(&cli.global);
    let paths = match Paths::resolve(&process_env) {
        Ok(paths) => paths,
        Err(error) => {
            output.error(&error.to_string());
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

    let code = match result {
        Ok(status) => status.code(),
        Err(error) => {
            output.error(&error.to_string());
            error.exit_code()
        }
    };
    if let Some(pending) = pending {
        pending.wait(EXIT_WAIT);
    }
    ExitCode::from(code)
}
