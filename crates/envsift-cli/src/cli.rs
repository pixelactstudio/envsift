//! Command tree (clap derive). Each command's arguments live in its module under `commands/`.

pub mod help;

use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::commands::{
    agent, check, completions, drift, exec, exposed, fix, guard, key, mask, mcp, open, panic,
    report, scan, send, setup, team, telemetry, trace, why,
};

/// Understand, share and protect your env, without trusting a server.
#[derive(Debug, Parser)]
#[command(name = "envsift", version, about, propagate_version = true)]
pub struct Cli {
    #[command(flatten)]
    pub global: GlobalArgs,

    #[command(subcommand)]
    pub command: Command,
}

/// Flags accepted by every command.
#[derive(Debug, Clone, Default, Args)]
#[command(next_help_heading = "Options for every command")]
pub struct GlobalArgs {
    /// Print JSON instead of text, also for errors.
    #[arg(long, global = true)]
    pub json: bool,

    /// Disable colors. NO_COLOR is respected too.
    #[arg(long, global = true)]
    pub no_color: bool,

    /// Only print errors.
    #[arg(short, long, global = true, conflicts_with = "verbose")]
    pub quiet: bool,

    /// Print extra detail to stderr.
    #[arg(long, global = true)]
    pub verbose: bool,

    /// Run as if envsift was started in DIR.
    #[arg(short = 'C', value_name = "DIR", global = true)]
    pub directory: Option<PathBuf>,
}

/// Every envsift command.
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Open the terminal app. `envsift` alone does the same.
    Ui,
    /// List every env var mention in code and config.
    Scan(scan::ScanArgs),
    /// Explain where a variable's value comes from, or why it is undefined.
    Why(why::WhyArgs),
    /// Build a report (names, shapes and fingerprints only) and open it.
    Report(report::ReportArgs),
    /// Do what the report asks for: names in example files, .gitignore, turbo.json and more.
    Fix(fix::FixArgs),
    /// Encrypt an env file to GitHub users' SSH keys.
    Send(send::SendArgs),
    /// Decrypt a link or file sent with `envsift send`.
    Open(open::OpenArgs),
    /// Create, show or publish your envsift key, which opens what people send you.
    Key(key::KeyArgs),
    /// The old name of `key`.
    #[command(hide = true)]
    Init(key::InitArgs),
    /// Share encrypted env files with your team in the repository.
    Team(team::TeamArgs),
    /// Let AI agents use secrets without reading them.
    Agent(agent::AgentArgs),
    /// Run a command with your env values and hide secrets in its output.
    #[command(visible_alias = "run")]
    Exec(exec::ExecArgs),
    /// Serve the secret broker over MCP (stdio).
    Mcp(mcp::McpArgs),
    /// Run a command and hide secret values in its output.
    Mask(mask::MaskArgs),
    /// Record which env files load and which variables are read at runtime.
    Trace(trace::TraceArgs),
    /// Find secrets exposed on this machine.
    Exposed(exposed::ExposedArgs),
    /// Install git hooks that block secrets in commits and pushes.
    Guard(guard::GuardArgs),
    /// Recover from a committed `.env` file.
    Panic(panic::PanicArgs),
    /// Fill in `.env` from `.env.example`: asks only for what the app needs.
    Setup(setup::SetupArgs),
    /// Compare variable names on hosting platforms with your project.
    Drift(drift::DriftArgs),
    /// Check a pull request for new variables missing from `.env.example`.
    Check(check::CheckArgs),
    /// Show or change anonymous usage telemetry.
    Telemetry(telemetry::TelemetryArgs),
    /// Print shell completions.
    Completions(completions::CompletionsArgs),
}

impl Command {
    /// Full command name used in messages and telemetry, for example `team add`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Ui => "ui",
            Self::Scan(_) => "scan",
            Self::Why(_) => "why",
            Self::Report(_) => "report",
            Self::Fix(_) => "fix",
            Self::Send(_) => "send",
            Self::Open(_) => "open",
            Self::Key(args) => args.name(),
            Self::Init(_) => "key",
            Self::Team(args) => args.command.name(),
            Self::Agent(args) => args.command.name(),
            Self::Exec(_) => "exec",
            Self::Mcp(_) => "mcp",
            Self::Mask(_) => "mask",
            Self::Trace(_) => "trace",
            Self::Exposed(_) => "exposed",
            Self::Guard(args) => args.command.name(),
            Self::Panic(args) => args.name(),
            Self::Setup(_) => "setup",
            Self::Drift(_) => "drift",
            Self::Check(_) => "check",
            Self::Telemetry(args) => args.command.name(),
            Self::Completions(_) => "completions",
        }
    }
}

#[cfg(test)]
mod tests {
    use clap::CommandFactory;

    use super::*;

    #[test]
    fn command_tree_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn names_nested_commands() {
        let args = ["envsift", "team", "add", "octocat"];
        let cli = Cli::try_parse_from(args).unwrap();
        assert_eq!(cli.command.name(), "team add");
        let name = |args: &[&str]| Cli::try_parse_from(args).unwrap().command.name();
        assert_eq!(name(&["envsift", "key", "publish", "--yes"]), "key publish");
        assert_eq!(name(&["envsift", "init", "--force"]), "key");
    }

    #[test]
    fn run_is_another_name_for_exec() {
        let args = ["envsift", "run", "--env", "staging", "--", "npm", "test"];
        let cli = Cli::try_parse_from(args).unwrap();
        assert_eq!(cli.command.name(), "exec");
    }
}
