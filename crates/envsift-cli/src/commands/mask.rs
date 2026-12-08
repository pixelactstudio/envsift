//! `envsift mask`: run a command and replace secret values in its output.

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift mask`.
#[derive(Debug, Clone, Args)]
pub struct MaskArgs {
    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Runs `envsift mask`.
pub fn run(_ctx: &Context, _args: &MaskArgs) -> CommandResult {
    not_implemented("mask")
}
