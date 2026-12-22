//! `envsift mcp`: MCP server (stdio) for the secret broker.
//!
//! Add it to an agent with `envsift agent init`, or by hand: command `envsift`, args `["mcp"]`.

use std::io;

use clap::Args;

use super::{CommandResult, Context};
use crate::broker::mcp::Server;
use crate::broker::{lock, policy};
use crate::error::ExitStatus;

/// Arguments for `envsift mcp`.
#[derive(Debug, Clone, Args)]
pub struct McpArgs {}

/// Runs `envsift mcp` until the client closes stdin.
pub fn run(ctx: &Context, _args: &McpArgs) -> CommandResult {
    if let Some(result) = lock::mcp_outside(ctx) {
        return result;
    }
    // Remembers the rules as they are now, before the agent can change the file.
    if let Err(error) = policy::in_force(ctx) {
        ctx.output.warn(&error.to_string());
    }
    let stdin = io::stdin();
    let stdout = io::stdout();
    Server::new(ctx, stdin.lock(), stdout.lock()).serve()?;
    Ok(ExitStatus::Success)
}
