//! `envsift guard`: git hooks that block committed secrets.

use clap::{Args, Subcommand, ValueEnum};

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift guard`.
#[derive(Debug, Clone, Args)]
pub struct GuardArgs {
    #[command(subcommand)]
    pub command: GuardCommand,
}

/// Git hooks that envsift handles.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Hook {
    /// Block staged `.env` files and live secrets.
    PreCommit,
    /// Report new variables after a pull.
    PostMerge,
    /// Report new variables after switching branches.
    PostCheckout,
}

/// `envsift guard` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum GuardCommand {
    /// Install the hooks, chaining existing ones.
    Install,
    /// Remove the hooks envsift installed.
    Uninstall,
    /// Run one hook (called by the installed hooks).
    Run {
        /// Hook to run.
        #[arg(value_enum)]
        hook: Hook,
    },
}

impl GuardCommand {
    /// Full command name, for example `guard install`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Install => "guard install",
            Self::Uninstall => "guard uninstall",
            Self::Run { .. } => "guard run",
        }
    }
}

/// Runs `envsift guard`.
pub fn run(_ctx: &Context, args: &GuardArgs) -> CommandResult {
    not_implemented(args.command.name())
}
