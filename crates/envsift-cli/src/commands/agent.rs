//! `envsift agent`: let AI agents use secrets without reading them.

use std::fs;

use clap::{Args, Subcommand, ValueEnum};
use envsift_core::time::now_unix;
use envsift_crypto::team::is_valid_env_name;
use serde_json::json;

use super::{CommandResult, Context};
use crate::broker::approvals::{Approvals, CHANGED, Decision, Request};
use crate::broker::caller::Person;
use crate::broker::display::{printable, shorten};
use crate::broker::grants::{Grants, MAX_MINUTES};
use crate::broker::policy::{self, Allow, Change, FolderPolicy, Policy};
use crate::broker::{audit, diff, lock, setup, unattended};
use crate::error::{CliError, ExitStatus};
use crate::share::prompt::confirm;
use crate::share::{hint, note};

/// How long "for some minutes" is, unless `--minutes` says otherwise.
const DEFAULT_MINUTES: u32 = 15;
/// Longest command line in `agent log`.
const MAX_LOGGED: usize = 60;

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
    /// Run an agent, or any other command, that cannot open your env files. The operating system
    /// makes sure of it, also for everything the command starts.
    Run {
        /// Command to run, after `--`.
        #[arg(last = true, required = true, value_name = "COMMAND")]
        command: Vec<String>,
    },
    /// Answer commands that wait for your approval. Only works in your own terminal.
    Approve {
        /// Request to answer (default: every waiting request).
        #[arg(value_name = "ID")]
        id: Option<String>,
    },
    /// Allow agents to use an environment for a limited time. Only works in your own terminal.
    Grant {
        /// Environment to grant, for example production.
        #[arg(value_name = "ENV")]
        env: String,
        /// How long the grant lasts.
        #[arg(long, value_name = "MINUTES", default_value_t = DEFAULT_MINUTES)]
        minutes: u32,
    },
    /// Review looser rules in `.envsift/agent.toml` and let them count. Only works in your own
    /// terminal.
    Trust,
    /// Revoke grants.
    Revoke {
        /// Environment to revoke (default: all).
        #[arg(value_name = "ENV")]
        env: Option<String>,
    },
    /// Let commands on this machine that set ENVSIFT_UNATTENDED=1 run without asking. For servers
    /// that envsift does not recognize. Only works in your own terminal.
    Unattended {
        #[arg(value_enum)]
        switch: Switch,
    },
    /// Print the audit log of agent runs.
    Log {
        /// Number of entries to show.
        #[arg(long, value_name = "N")]
        limit: Option<usize>,
    },
}

/// On or off.
#[derive(Debug, Clone, Copy, PartialEq, Eq, ValueEnum)]
pub enum Switch {
    On,
    Off,
}

impl AgentCommand {
    /// Full command name, for example `agent grant`.
    pub fn name(&self) -> &'static str {
        match self {
            Self::Init { .. } => "agent init",
            Self::Run { .. } => "agent run",
            Self::Approve { .. } => "agent approve",
            Self::Grant { .. } => "agent grant",
            Self::Trust => "agent trust",
            Self::Revoke { .. } => "agent revoke",
            Self::Unattended { .. } => "agent unattended",
            Self::Log { .. } => "agent log",
        }
    }
}

/// Runs `envsift agent`.
pub fn run(ctx: &Context, args: &AgentArgs) -> CommandResult {
    match &args.command {
        AgentCommand::Init { yes } => init(ctx, *yes),
        AgentCommand::Run { command } => lock::run(ctx, command),
        AgentCommand::Approve { id } => approve(ctx, id.as_deref()),
        AgentCommand::Grant { env, minutes } => grant(ctx, env, *minutes),
        AgentCommand::Trust => trust(ctx),
        AgentCommand::Revoke { env } => revoke(ctx, env.as_deref()),
        AgentCommand::Unattended { switch } => set_unattended(ctx, *switch),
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

fn approve(ctx: &Context, id: Option<&str>) -> CommandResult {
    let queue = Approvals::new(&ctx.paths.state);
    let mut waiting = queue.list_pending();
    if let Some(id) = id {
        waiting.retain(|request| request.id == id);
        if waiting.is_empty() {
            return Err(CliError::Usage(format!("no request `{id}` is waiting")));
        }
    } else if ctx.output.is_json() {
        ctx.output.json(&waiting)?;
        return Ok(ExitStatus::Success);
    }
    if waiting.is_empty() {
        ctx.output.line("Nothing is waiting for approval.");
        return Ok(ExitStatus::Success);
    }
    let person = Person::at_terminal()?;
    for mut request in waiting {
        while let Err(error) = answer(ctx, &queue, &person, &request) {
            let mut waiting = queue.list_pending().into_iter();
            let changed = waiting.find(|other| other.id == request.id);
            match changed.filter(|_| error.kind() == CHANGED) {
                Some(changed) => request = changed,
                None => return Err(error),
            }
            ctx.output.warn(&format!("{error}. This is the new one:"));
        }
    }
    Ok(ExitStatus::Success)
}

fn answer(
    ctx: &Context,
    queue: &Approvals,
    person: &Person,
    request: &Request,
) -> Result<(), CliError> {
    let answer = person.ask(&format!(
        "{}\n\nAllow it? [y] once  [t] yes, for {DEFAULT_MINUTES} minutes  [N] no:",
        request.question.text()
    ))?;
    let decision = match answer.as_str() {
        "y" | "yes" => Decision::Once,
        "t" => Decision::For {
            minutes: DEFAULT_MINUTES,
        },
        _ => Decision::Deny,
    };
    let answered = queue.answer(person, request, decision)?;
    if ctx.output.is_json() {
        return ctx.output.json(&answered);
    }
    match decision {
        Decision::Once => ctx.output.success("Allowed once."),
        Decision::For { minutes } => ctx.output.success(&format!(
            "Allowed. Agents can use {} for {minutes} minutes; end it early with \
             `envsift agent revoke`.",
            request.question.grants.join(" and ")
        )),
        Decision::Deny => ctx.output.line("Not allowed."),
    }
    Ok(())
}

fn grant(ctx: &Context, env: &str, minutes: u32) -> CommandResult {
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
    let policy = policy::in_force(ctx)?;
    if policy.allow(env) == Allow::Deny {
        return Err(CliError::Usage(format!(
            "the policy denies {env} to agents; a grant would not change that"
        )));
    }
    let person = Person::at_terminal()?;
    let live_keys = if policy.live_keys() == Allow::Deny {
        ""
    } else {
        ", live keys included,"
    };
    let answer = person.ask(&format!(
        "Let agents use the {env} values{live_keys} for {minutes} minutes? [y/N]"
    ))?;
    if !is_yes(&answer) {
        note(ctx.output, "Not granted.");
        return Ok(ExitStatus::Success);
    }
    let grants = Grants::for_project(&ctx.paths.state, &ctx.root);
    let grant = grants.grant(&person, env, minutes, now_unix())?;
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

fn is_yes(answer: &str) -> bool {
    matches!(answer, "y" | "yes")
}

fn trust(ctx: &Context) -> CommandResult {
    let folders = policy::folders(&ctx.paths.state, &ctx.root)?;
    let waiting: Vec<(&FolderPolicy, Vec<Change>)> = folders
        .iter()
        .map(|folder| (folder, folder.untrusted()))
        .filter(|(_, changes)| !changes.is_empty())
        .collect();
    let mut trusted = Vec::new();
    if !waiting.is_empty() {
        let person = Person::at_terminal()?;
        for (folder, changes) in &waiting {
            let path = Policy::path(&folder.folder).display().to_string();
            let changes: Vec<String> = changes.iter().map(Change::text).collect();
            let answer = person.ask(&format!(
                "{path} gives agents more access:\n\n  {}\n\nTrust it? [y/N]",
                changes.join("\n  ")
            ))?;
            if is_yes(&answer) {
                folder.trust(&person, &ctx.paths.state)?;
                trusted.push(path);
            }
        }
    }
    if ctx.output.is_json() {
        ctx.output.json(&json!({ "trusted": trusted }))?;
    } else if waiting.is_empty() {
        ctx.output
            .success("Every rule in the policy counts already.");
    } else if trusted.is_empty() {
        ctx.output.line("Nothing changed.");
    } else {
        ctx.output
            .success(&format!("Trusted {}.", trusted.join(", ")));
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

fn set_unattended(ctx: &Context, switch: Switch) -> CommandResult {
    let state = &ctx.paths.state;
    let on = switch == Switch::On;
    if on {
        let person = Person::at_terminal()?;
        let answer = person.ask(
            "Every program on this machine that sets ENVSIFT_UNATTENDED=1 can then use production \
             values and live keys, and nobody is asked. Do this on servers, not where agents \
             work.\n\nSwitch it on? [y/N]",
        )?;
        if !is_yes(&answer) {
            note(ctx.output, "Nothing changed.");
            return Ok(ExitStatus::Success);
        }
        unattended::switch_on(&person, state)?;
    } else {
        unattended::switch_off(state)?;
    }
    if ctx.output.is_json() {
        ctx.output.json(&json!({ "unattended": on }))?;
    } else if on {
        ctx.output
            .success("Commands that set ENVSIFT_UNATTENDED=1 run without asking now.");
    } else {
        ctx.output
            .success("ENVSIFT_UNATTENDED=1 only counts in CI jobs, containers and services now.");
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
        let time = entry.time.get(..16).unwrap_or(&entry.time);
        let command = if entry.command_line.is_empty() {
            &entry.command
        } else {
            &entry.command_line
        };
        let mut notes = Vec::new();
        if entry.hidden > 0 {
            notes.push(format!("{} hidden", entry.hidden));
        }
        notes.extend(entry.caller.clone());
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!("  ({})", notes.join(", "))
        };
        ctx.output.line(&format!(
            "{}  {result:<11}  {:<12}  {}{notes}",
            time.replace('T', " "),
            entry.env,
            printable(&shorten(command, MAX_LOGGED)),
        ));
        ctx.output.detail(&format!(
            "    {} in {}: {}",
            entry.via,
            entry.project,
            entry.variables.join(" ")
        ));
    }
    Ok(ExitStatus::Success)
}
