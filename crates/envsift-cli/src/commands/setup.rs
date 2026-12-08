//! `envsift setup`: fill in `.env` from `.env.example`, compose services and team values.

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift setup`.
#[derive(Debug, Clone, Args)]
pub struct SetupArgs {
    /// Accept suggested values without prompting.
    #[arg(short, long)]
    pub yes: bool,
}

/// Runs `envsift setup`.
pub fn run(_ctx: &Context, _args: &SetupArgs) -> CommandResult {
    not_implemented("setup")
}
