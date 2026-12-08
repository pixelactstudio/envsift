//! `envsift check`: pull request check for new variables missing from `.env.example`.

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift check`.
#[derive(Debug, Clone, Args)]
pub struct CheckArgs {
    /// Git ref to compare with (default: merge base with the default branch).
    #[arg(long, value_name = "REF")]
    pub base: Option<String>,

    /// Create or update a sticky pull request comment.
    #[arg(long)]
    pub github_comment: bool,
}

/// Runs `envsift check`.
pub fn run(_ctx: &Context, _args: &CheckArgs) -> CommandResult {
    not_implemented("check")
}
