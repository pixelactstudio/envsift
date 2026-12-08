//! `envsift exec`: run a command with values from the secret broker.

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift exec`.
#[derive(Debug, Clone, Args)]
pub struct ExecArgs {
    /// Environment to load (default: development).
    #[arg(long, value_name = "NAME")]
    pub env: Option<String>,

    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Runs `envsift exec`.
pub fn run(_ctx: &Context, _args: &ExecArgs) -> CommandResult {
    not_implemented("exec")
}
