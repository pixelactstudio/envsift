//! `envsift chaos`: remove one variable at a time to learn which ones the app needs.

use clap::{Args, ValueEnum};

use super::{CommandResult, Context, not_implemented};

/// Schema format written by `--schema`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum SchemaFormat {
    /// A zod object.
    Zod,
    /// A JSON Schema document.
    Json,
}

/// Arguments for `envsift chaos`.
#[derive(Debug, Clone, Args)]
pub struct ChaosArgs {
    /// Health check: an HTTP URL that must return 2xx, or a command that must exit 0.
    #[arg(long, value_name = "URL|CMD")]
    pub check: String,

    /// Seconds to wait for the health check.
    #[arg(long, value_name = "SECONDS", default_value_t = 30)]
    pub timeout: u64,

    /// Runs in parallel.
    #[arg(long, value_name = "N", default_value_t = 1)]
    pub jobs: usize,

    /// Also try an invalid value for each variable.
    #[arg(long = "break")]
    pub break_values: bool,

    /// Variable that holds the port, offset for parallel runs.
    #[arg(long, value_name = "VAR")]
    pub port_env: Option<String>,

    /// Write a schema of the required variables.
    #[arg(long, value_enum)]
    pub schema: Option<SchemaFormat>,

    /// Command that starts the app, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Runs `envsift chaos`.
pub fn run(_ctx: &Context, _args: &ChaosArgs) -> CommandResult {
    not_implemented("chaos")
}
