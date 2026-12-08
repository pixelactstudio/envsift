//! `envsift scan`: static scan of every env var mention in code and config.

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift scan`.
#[derive(Debug, Clone, Args)]
pub struct ScanArgs {}

/// Runs `envsift scan`.
pub fn run(_ctx: &Context, _args: &ScanArgs) -> CommandResult {
    not_implemented("scan")
}
