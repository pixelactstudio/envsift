//! `envsift run`: run a command with decrypted team values in its environment.

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift run`.
#[derive(Debug, Clone, Args)]
pub struct RunArgs {
    /// Team environment to load.
    #[arg(long, value_name = "NAME")]
    pub env: Option<String>,

    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Runs `envsift run`.
pub fn run(_ctx: &Context, _args: &RunArgs) -> CommandResult {
    not_implemented("run")
}
