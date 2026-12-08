//! `envsift panic`: recover from a committed `.env` file.

use std::path::PathBuf;

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift panic`.
#[derive(Debug, Clone, Args)]
pub struct PanicArgs {
    /// Committed file to look for (default: every `.env*` file in history).
    #[arg(long, value_name = "PATH")]
    pub file: Option<PathBuf>,
}

/// Runs `envsift panic`.
pub fn run(_ctx: &Context, _args: &PanicArgs) -> CommandResult {
    not_implemented("panic")
}
