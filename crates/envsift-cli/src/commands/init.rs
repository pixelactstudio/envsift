//! `envsift init`: create an envsift age identity.

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift init`.
#[derive(Debug, Clone, Args)]
pub struct InitArgs {
    /// Replace an existing identity.
    #[arg(long)]
    pub force: bool,
}

/// Runs `envsift init`.
pub fn run(_ctx: &Context, _args: &InitArgs) -> CommandResult {
    not_implemented("init")
}
