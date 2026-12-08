//! `envsift mcp`: MCP server (stdio) for the secret broker.

use clap::Args;

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift mcp`.
#[derive(Debug, Clone, Args)]
pub struct McpArgs {}

/// Runs `envsift mcp`.
pub fn run(_ctx: &Context, _args: &McpArgs) -> CommandResult {
    not_implemented("mcp")
}
