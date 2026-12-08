//! `envsift team`: encrypted env files shared through the repository.

use clap::{Args, Subcommand};

use super::{CommandResult, Context, not_implemented};

/// Arguments for `envsift team`.
#[derive(Debug, Clone, Args)]
pub struct TeamArgs {
    #[command(subcommand)]
    pub command: TeamCommand,
}

/// `envsift team` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum TeamCommand {
    /// Start team mode and import the existing `.env`.
    Init {
        /// Environment to create.
        #[arg(long, value_name = "NAME", default_value = "development")]
        env: String,
    },
    /// Add a member by GitHub username and pin their keys.
    Add {
        /// GitHub username.
        user: String,
        /// Environments the member can read. Repeat for more.
        #[arg(long = "env", value_name = "NAME")]
        envs: Vec<String>,
        /// Extra age recipient for the member.
        #[arg(long, value_name = "RECIPIENT")]
        age: Option<String>,
        /// Skip the key fingerprint confirmation.
        #[arg(short, long)]
        yes: bool,
    },
    /// Remove a member, rotate the data keys and print the offboarding list.
    Remove {
        /// GitHub username.
        user: String,
        /// Skip the confirmation.
        #[arg(short, long)]
        yes: bool,
    },
    /// List members and their environments.
    List,
    /// Show pinned keys and warn when they changed on GitHub.
    Status,
    /// Write `.env` (or `.env.<environment>`) from the team files.
    Pull {
        /// Environment to pull.
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
    },
    /// Set a value (hidden prompt or stdin).
    Set {
        /// Variable to set.
        #[arg(value_name = "VAR")]
        variable: String,
        /// Environment to change.
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
    },
    /// Remove a variable.
    Unset {
        /// Variable to remove.
        #[arg(value_name = "VAR")]
        variable: String,
        /// Environment to change.
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
    },
    /// Edit an environment in $EDITOR and re-encrypt it.
    Edit {
        /// Environment to edit.
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
    },
    /// Generate a new data key and re-encrypt every value.
    RotateKey {
        /// Environment to rotate (default: all).
        #[arg(long, value_name = "NAME")]
        env: Option<String>,
    },
}

impl TeamCommand {
    /// Full command name, for example `team add`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Init { .. } => "team init",
            Self::Add { .. } => "team add",
            Self::Remove { .. } => "team remove",
            Self::List => "team list",
            Self::Status => "team status",
            Self::Pull { .. } => "team pull",
            Self::Set { .. } => "team set",
            Self::Unset { .. } => "team unset",
            Self::Edit { .. } => "team edit",
            Self::RotateKey { .. } => "team rotate-key",
        }
    }
}

/// Runs `envsift team`.
pub fn run(_ctx: &Context, args: &TeamArgs) -> CommandResult {
    not_implemented(args.command.name())
}
