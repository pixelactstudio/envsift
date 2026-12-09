//! `envsift agent`: let AI agents use secrets without reading them.

use std::fs;

use clap::{Args, Subcommand};
use envsift_core::time::now_unix;
use envsift_crypto::team::is_valid_env_name;
use serde_json::json;

use super::{CommandResult, Context};
use crate::broker::grants::{Grants, MAX_MINUTES};
use crate::broker::policy::{Allow, Policy};
use crate::broker::{audit, diff, setup};
use crate::error::{CliError, ExitStatus};
use crate::share::prompt::confirm;
use crate::share::{hint, note};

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
        /// Apply the changes without asking.
        #[arg(short, long)]
        yes: bool,
    },
    /// Allow agents to use an environment for a limited time. Run it in your own terminal.
    Grant {
        /// Environment to grant, for example production.
        #[arg(value_name = "ENV")]
        env: String,
        /// How long the grant lasts.
        #[arg(long, value_name = "MINUTES", default_value_t = 15)]
        minutes: u32,
        /// Grant without asking.
        #[arg(short, long)]
        yes: bool,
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
pub fn run(ctx: &Context, args: &AgentArgs) -> CommandResult {
    match &args.command {
        AgentCommand::Init { yes } => init(ctx, *yes),
        AgentCommand::Grant { env, minutes, yes } => grant(ctx, env, *minutes, *yes),
        AgentCommand::Revoke { env } => revoke(ctx, env.as_deref()),
        AgentCommand::Log { limit } => log(ctx, *limit),
    }
}

fn init(ctx: &Context, yes: bool) -> CommandResult {
    let changes = setup::plan(&ctx.root)?;
    if changes.is_empty() {
        if ctx.output.is_json() {
            ctx.output.json(&json!({ "changed": [] }))?;
        } else {
            ctx.output.success("Agent setup is up to date.");
        }
        return Ok(ExitStatus::Success);
    }
    if !ctx.output.is_json() {
        for change in &changes {
            let preview = diff::unified(change.path, change.before.as_deref(), &change.after);
            ctx.output.line(preview.trim_end());
        }
    }
    if !confirm("Apply these changes?", yes)? {
        note(ctx.output, "Nothing changed.");
        return Ok(ExitStatus::Success);
    }
    for change in &changes {
        let path = ctx.root.join(change.path);
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)
                .map_err(|error| CliError::io(format!("creating {}", parent.display()), error))?;
        }
        fs::write(path, &change.after)
            .map_err(|error| CliError::io(format!("writing {}", change.path), error))?;
    }
    let written: Vec<&str> = changes.iter().map(|change| change.path).collect();
    if ctx.output.is_json() {
        ctx.output.json(&json!({ "changed": written }))?;
    } else {
        ctx.output
            .success(&format!("Updated {}.", written.join(", ")));
        hint(
            ctx.output,
            "Restart your agent so it loads the envsift MCP server.",
        );
    }
    Ok(ExitStatus::Success)
}

fn grant(ctx: &Context, env: &str, minutes: u32, yes: bool) -> CommandResult {
    if !is_valid_env_name(env) {
        return Err(CliError::Usage(format!(
            "`{env}` is not a valid environment name"
        )));
    }
    if minutes == 0 || minutes > MAX_MINUTES {
        return Err(CliError::Usage(format!(
            "--minutes must be between 1 and {MAX_MINUTES}"
        )));
    }
    let allow = Policy::load(&ctx.root)?.allow(env);
    if allow == Allow::Deny {
        return Err(CliError::Usage(format!(
            ".envsift/agent.toml denies {env} to agents; a grant would not change that"
        )));
    }
    if allow == Allow::Auto {
        let message = format!("agents can already use {env} without a grant");
        ctx.output.warn(&message);
    }
    let question = format!("Let agents use the {env} values for {minutes} minutes?");
    if !confirm(&question, yes)? {
        note(ctx.output, "Not granted.");
        return Ok(ExitStatus::Success);
    }
    let grants = Grants::for_project(&ctx.paths.state, &ctx.root);
    let grant = grants.grant(env, minutes, now_unix())?;
    if ctx.output.is_json() {
        ctx.output.json(&grant)?;
    } else {
        ctx.output.success(&format!(
            "Agents can use {env} until {} ({minutes} minutes).",
            grant.expires_at
        ));
        hint(
            ctx.output,
            &format!("Revoke it early with `envsift agent revoke {env}`."),
        );
    }
    Ok(ExitStatus::Success)
}

fn revoke(ctx: &Context, env: Option<&str>) -> CommandResult {
    if let Some(env) = env.filter(|env| !is_valid_env_name(env)) {
        return Err(CliError::Usage(format!(
            "`{env}` is not a valid environment name"
        )));
    }
    let grants = Grants::for_project(&ctx.paths.state, &ctx.root);
    let revoked = grants.revoke(env)?;
    if ctx.output.is_json() {
        ctx.output.json(&json!({ "revoked": revoked }))?;
    } else if revoked.is_empty() {
        ctx.output.line("No grants to revoke.");
    } else {
        ctx.output
            .success(&format!("Revoked: {}.", revoked.join(", ")));
    }
    Ok(ExitStatus::Success)
}

fn log(ctx: &Context, limit: Option<usize>) -> CommandResult {
    let mut entries = audit::read(&ctx.paths.state)?;
    if let Some(limit) = limit {
        let skip = entries.len().saturating_sub(limit);
        entries.drain(..skip);
    }
    if ctx.output.is_json() {
        ctx.output.json(&entries)?;
        return Ok(ExitStatus::Success);
    }
    if entries.is_empty() {
        ctx.output.line("No agent runs yet.");
        return Ok(ExitStatus::Success);
    }
    for entry in &entries {
        let result = entry.exit_code.map_or_else(
            || entry.outcome.as_str().to_owned(),
            |code| format!("exit {code}"),
        );
        ctx.output.line(&format!(
            "{}  {:<4}  {:<12}  {:<10}  {result:<12}  {}",
            entry.time,
            entry.via,
            entry.env,
            entry.command,
            entry.variables.join(" ")
        ));
    }
    Ok(ExitStatus::Success)
}
