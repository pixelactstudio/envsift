//! One module per command. Each module owns its clap arguments and its `run` function.

use std::path::PathBuf;

use crate::cli::Command;
use crate::config::Paths;
use crate::error::{CliError, ExitStatus};
use crate::output::Output;

pub mod agent;
pub mod chaos;
pub mod check;
pub mod completions;
pub mod drift;
pub mod exec;
pub mod exposed;
pub mod guard;
pub mod init;
pub mod mask;
pub mod mcp;
pub mod open;
pub mod panic;
pub mod report;
pub mod run;
pub mod scan;
pub mod send;
pub mod setup;
pub mod team;
pub mod telemetry;
pub mod trace;
pub mod why;

/// What every command returns.
pub type CommandResult = Result<ExitStatus, CliError>;

/// Everything a command needs besides its own arguments.
#[derive(Debug, Clone)]
pub struct Context {
    /// Output settings.
    pub output: Output,
    /// Config and state directories.
    pub paths: Paths,
    /// Project root (`-C`, or the current directory).
    pub root: PathBuf,
}

/// Runs one command.
pub fn dispatch(command: &Command, ctx: &Context) -> CommandResult {
    match command {
        Command::Scan(args) => scan::run(ctx, args),
        Command::Why(args) => why::run(ctx, args),
        Command::Report(args) => report::run(ctx, args),
        Command::Send(args) => send::run(ctx, args),
        Command::Open(args) => open::run(ctx, args),
        Command::Init(args) => init::run(ctx, args),
        Command::Team(args) => team::run(ctx, args),
        Command::Run(args) => run::run(ctx, args),
        Command::Agent(args) => agent::run(ctx, args),
        Command::Exec(args) => exec::run(ctx, args),
        Command::Mcp(args) => mcp::run(ctx, args),
        Command::Mask(args) => mask::run(ctx, args),
        Command::Trace(args) => trace::run(ctx, args),
        Command::Exposed(args) => exposed::run(ctx, args),
        Command::Guard(args) => guard::run(ctx, args),
        Command::Panic(args) => panic::run(ctx, args),
        Command::Setup(args) => setup::run(ctx, args),
        Command::Drift(args) => drift::run(ctx, args),
        Command::Check(args) => check::run(ctx, args),
        Command::Chaos(args) => chaos::run(ctx, args),
        Command::Telemetry(args) => telemetry::run(ctx, args),
        Command::Completions(args) => completions::run(ctx, args),
    }
}

/// The error every unimplemented command returns (exit code 3).
pub fn not_implemented(command: &'static str) -> CommandResult {
    Err(CliError::NotImplemented { command })
}
