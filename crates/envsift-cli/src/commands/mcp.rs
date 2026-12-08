//! `envsift mcp`: MCP server (stdio) for the secret broker.
//!
//! Add it to an agent with `envsift agent init`, or by hand: command `envsift`, args `["mcp"]`.

use std::io;

use clap::Args;

use super::{CommandResult, Context};
use crate::broker::mcp::Server;
use crate::error::ExitStatus;

/// Arguments for `envsift mcp`.
#[derive(Debug, Clone, Args)]
pub struct McpArgs {}

/// Runs `envsift mcp` until the client closes stdin.
pub fn run(ctx: &Context, _args: &McpArgs) -> CommandResult {
    let stdin = io::stdin();
    let stdout = io::stdout();
    Server::new(ctx, stdin.lock(), stdout.lock()).serve()?;
    Ok(ExitStatus::Success)
}
