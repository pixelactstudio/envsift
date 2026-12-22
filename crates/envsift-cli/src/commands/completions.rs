//! `envsift completions`: print shell completions.

use clap::{Args, CommandFactory};
use clap_complete::Shell;

use crate::cli::Cli;
use crate::error::ExitStatus;
use crate::output;

use super::{CommandResult, Context};

/// Arguments for `envsift completions`.
#[derive(Debug, Clone, Args)]
pub struct CompletionsArgs {
    /// Shell to generate completions for.
    #[arg(value_enum)]
    pub shell: Shell,
}

/// Runs `envsift completions`.
pub fn run(_ctx: &Context, args: &CompletionsArgs) -> CommandResult {
    let mut command = Cli::command();
    // Generating into a buffer first: the generator panics when a pipe is closed.
    let mut script = Vec::new();
    clap_complete::generate(args.shell, &mut command, "envsift", &mut script);
    output::write_stdout(&script);
    Ok(ExitStatus::Success)
}
