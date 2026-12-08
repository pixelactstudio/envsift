//! `envsift report`: build the report and serve it locally, or export it.

use std::path::PathBuf;

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift report`.
#[derive(Debug, Clone, Args)]
pub struct ReportArgs {
    /// Write a self-contained HTML report to FILE instead of serving it.
    #[arg(long, value_name = "FILE")]
    pub html: Option<PathBuf>,

    /// Write the report JSON to FILE instead of serving it.
    #[arg(long = "json-file", value_name = "FILE")]
    pub json_file: Option<PathBuf>,

    /// Serve the report without opening a browser.
    #[arg(long)]
    pub no_open: bool,

    /// Port for the local report server (default: random).
    #[arg(long, value_name = "N")]
    pub port: Option<u16>,

    /// Include secrets exposed on this machine.
    #[arg(long)]
    pub machine: bool,

    /// Merge a runtime trace recorded with `envsift trace`.
    #[arg(long, value_name = "FILE")]
    pub trace: Option<PathBuf>,
}

/// Runs `envsift report`.
pub fn run(_ctx: &Context, _args: &ReportArgs) -> CommandResult {
    not_implemented("report")
}
