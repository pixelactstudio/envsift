//! `envsift why`: explain where a value comes from, or why it is undefined.

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift why`.
#[derive(Debug, Clone, Args)]
pub struct WhyArgs {
    /// Variable to explain.
    #[arg(value_name = "VAR")]
    pub variable: String,
}

/// Runs `envsift why`.
pub fn run(_ctx: &Context, _args: &WhyArgs) -> CommandResult {
    not_implemented("why")
}
