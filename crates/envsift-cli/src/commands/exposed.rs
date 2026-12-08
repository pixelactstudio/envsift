//! `envsift exposed`: find secrets exposed on this machine.

use std::path::PathBuf;

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift exposed`.
#[derive(Debug, Clone, Args)]
pub struct ExposedArgs {
    /// Directories to search for `.env` files (default: common code directories).
    #[arg(long, value_name = "DIR", num_args = 1..)]
    pub roots: Vec<PathBuf>,

    /// Skip shell history files.
    #[arg(long)]
    pub no_history: bool,
}

/// Runs `envsift exposed`.
pub fn run(_ctx: &Context, _args: &ExposedArgs) -> CommandResult {
    not_implemented("exposed")
}
