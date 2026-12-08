//! `envsift agent`: let AI agents use secrets without reading them.

use clap::{Args, Subcommand};

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift agent`.
#[derive(Debug, Clone, Args)]
pub struct AgentArgs {
    #[command(subcommand)]
    pub command: AgentCommand,
}

/// `envsift agent` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum AgentCommand {
    /// Configure MCP, deny rules and AGENTS.md for this project.
    Init {
        /// Apply the changes without showing a diff first.
        #[arg(short, long)]
        yes: bool,
    },
    /// Allow agents to use an environment for a limited time.
    Grant {
        /// Environment to grant, for example production.
        #[arg(value_name = "ENV")]
        env: String,
        /// How long the grant lasts.
        #[arg(long, value_name = "MINUTES", default_value_t = 15)]
        minutes: u32,
    },
    /// Revoke grants.
    Revoke {
        /// Environment to revoke (default: all).
        #[arg(value_name = "ENV")]
        env: Option<String>,
    },
    /// Print the audit log of agent runs.
    Log {
        /// Number of entries to show.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
}

impl AgentCommand {
    /// Full command name, for example `agent grant`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Init { .. } => "agent init",
            Self::Grant { .. } => "agent grant",
            Self::Revoke { .. } => "agent revoke",
            Self::Log { .. } => "agent log",
        }
    }
}

/// Runs `envsift agent`.
pub fn run(_ctx: &Context, args: &AgentArgs) -> CommandResult {
    not_implemented(args.command.name())
}
