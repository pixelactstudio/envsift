//! `envsift trace`: record env file loads and variable reads at runtime.

use std::path::PathBuf;

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift trace`.
#[derive(Debug, Clone, Args)]
pub struct TraceArgs {
    /// Where to write the trace (JSON lines).
    #[arg(long, value_name = "FILE", default_value = "envsift-trace.jsonl")]
    pub out: PathBuf,

    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Runs `envsift trace`.
pub fn run(_ctx: &Context, _args: &TraceArgs) -> CommandResult {
    not_implemented("trace")
}
