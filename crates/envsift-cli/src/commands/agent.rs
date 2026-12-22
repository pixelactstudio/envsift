//! `envsift agent`: let AI agents use secrets without reading them.

pub mod status;

use std::fs;

use clap::{Args, Subcommand, ValueEnum};
use envsift_core::time::now_unix;
use envsift_crypto::team::is_valid_env_name;
use serde_json::json;

use super::{CommandResult, Context};
use crate::broker::agreed::Agreed;
use crate::broker::approvals::{Approvals, CHANGED, Decision, Request};
use crate::broker::caller::Person;
use crate::broker::display::{ago, exact, printable, shorten, wrap};
use crate::broker::grants::{Grants, MAX_MINUTES};
use crate::broker::policy::{self, Allow, Change, FolderPolicy, Policy};
use crate::broker::{audit, diff, lock, pause, project_base, setup, unattended};
use crate::error::{CliError, ExitStatus};
use crate::share::prompt::confirm;
use crate::share::{failed, hint, note};
use crate::ui::{plural, stderr_width, stdout_width};

/// How long "for some minutes" is, unless `--minutes` says otherwise.
const DEFAULT_MINUTES: u32 = 15;
/// Longest command line in `agent log`.
const MAX_LOGGED: usize = 60;
/// Longest line with details in `agent log`, also in a pipe.
const MAX_DETAIL: usize = 100;

/// Arguments for `envsift agent`.
#[derive(Debug, Clone, Args)]
pub struct AgentArgs {
    #[command(subcommand)]
    pub command: AgentCommand,
}

/// `envsift agent` subcommands.
#[derive(Debug, Clone, Subcommand)]
pub enum AgentCommand {
    /// What is protected from agents in this project, what is not, and what to do about it.
    Status,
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
    /// Revoke grants, and forget the hosts you agreed to.
    Revoke {
        /// Environment to revoke (default: all of them, and the hosts).
        #[arg(value_name = "ENV")]
        env: Option<String>,
    },
    /// Keep every agent from the values until you turn them on again. Only works in your own
    /// terminal.
    Pause,
    /// Let agents work again after `agent pause`. Only works in your own terminal.
    Resume,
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
            Self::Status => "agent status",
            Self::Init { .. } => "agent init",
            Self::Run { .. } => "agent run",
            Self::Approve { .. } => "agent approve",
            Self::Grant { .. } => "agent grant",
            Self::Trust => "agent trust",
            Self::Revoke { .. } => "agent revoke",
            Self::Pause => "agent pause",
            Self::Resume => "agent resume",
            Self::Unattended { .. } => "agent unattended",
            Self::Log { .. } => "agent log",
        }
    }
}

/// Runs `envsift agent`.
pub fn run(ctx: &Context, args: &AgentArgs) -> CommandResult {
    use AgentCommand::{Approve, Log, Resume, Revoke};
    // They read EnvSift's own files. The lock shows none, which looks like nothing to tell.
    let is_hidden = matches!(
        args.command,
        Approve { .. } | Log { .. } | Resume | Revoke { .. }
    );
    if is_hidden && lock::is_inside() {
        let error = failed("locked_state", "the lock hides this from programs inside");
        let next = format!(
            "run `envsift {}` in a terminal outside",
            args.command.name()
        );
        return Err(error.next_step(next));
    }
    match &args.command {
        AgentCommand::Status => status::run(ctx),
        AgentCommand::Init { yes } => init(ctx, *yes),
        AgentCommand::Run { command } => lock::run(ctx, command),
        AgentCommand::Approve { id } => approve(ctx, id.as_deref()),
        AgentCommand::Grant { env, minutes } => grant(ctx, env, *minutes),
        AgentCommand::Trust => trust(ctx),
        AgentCommand::Revoke { env } => revoke(ctx, env.as_deref()),
        AgentCommand::Pause => pause(ctx),
        AgentCommand::Resume => resume(ctx),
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
            ctx.output.line(&wrap(preview.trim_end(), stdout_width()));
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
    let waiting = if let Some(id) = id {
        let found = queue.find(id);
        vec![found.ok_or_else(|| CliError::Usage(format!("no request `{id}` is waiting")))?]
    } else {
        let mut waiting = queue.list_pending();
        Request::sort(&mut waiting, &project_base(&ctx.root));
        if ctx.output.is_json() {
            ctx.output.json(&waiting)?;
            return Ok(ExitStatus::Success);
        }
        waiting
    };
    if waiting.is_empty() {
        ctx.output.line("Nothing is waiting for approval.");
        return Ok(ExitStatus::Success);
    }
    let person = Person::at_terminal()?;
    for mut request in waiting {
        while let Err(error) = answer(ctx, &queue, &person, &request) {
            let changed = queue.find(&request.id);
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
    let is_about_hosts = request.question.is_about_hosts();
    let choices = if is_about_hosts {
        "[y] yes, from now on  [N] no:".to_owned()
    } else {
        format!("[y] once  [t] yes, for {DEFAULT_MINUTES} minutes  [N] no:")
    };
    let text = request.question.text();
    let answer = person.ask(&format!("{text}\n\nAllow it? {choices}"))?;
    let decision = match answer.as_str() {
        "y" | "yes" => Decision::Once,
        "t" if !is_about_hosts => Decision::For {
            minutes: DEFAULT_MINUTES,
        },
        _ => Decision::Deny,
    };
    let answered = queue.answer(person, request, decision)?;
    if ctx.output.is_json() {
        return ctx.output.json(&answered);
    }
    match decision {
        Decision::Once if is_about_hosts => ctx.output.success(
            "Allowed from now on. Run the command again. `envsift agent revoke` takes it back.",
        ),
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
        ctx.output
            .success(&format!("Agents can use {env} for {minutes} minutes."));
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
            let mut parts = folder.file.doubts();
            parts.push("Trust it? [y/N]".to_owned());
            let answer = person.ask(&format!(
                "{path} gives agents more access:\n\n  {}\n\n{}",
                changes.join("\n  "),
                parts.join("\n\n")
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
    let project = project_base(&ctx.root).to_string_lossy().into_owned();
    let revoked = Grants::for_base(&ctx.paths.state, &project).revoke(env)?;
    let hosts = if env.is_none() {
        Agreed::for_base(&ctx.paths.state, &project).forget()?
    } else {
        Vec::new()
    };
    if ctx.output.is_json() {
        ctx.output
            .json(&json!({ "revoked": revoked, "hosts": hosts }))?;
        return Ok(ExitStatus::Success);
    }
    if revoked.is_empty() && hosts.is_empty() {
        ctx.output.line("No grants to revoke.");
    }
    if !revoked.is_empty() {
        ctx.output
            .success(&format!("Revoked: {}.", revoked.join(", ")));
    }
    for host in &hosts {
        ctx.output
            .success(&format!("Commands may no longer {}.", host.text()));
    }
    Ok(ExitStatus::Success)
}

fn pause(ctx: &Context) -> CommandResult {
    let person = Person::at_terminal()?;
    let since = pause::pause(&person, &ctx.paths.state)?;
    if ctx.output.is_json() {
        ctx.output.json(&json!({ "paused": since }))?;
        return Ok(ExitStatus::Success);
    }
    ctx.output
        .success("Agents are paused, in every project. They get no values.");
    hint(
        ctx.output,
        "Commands that run already go on. `envsift agent resume` lets agents work again.",
    );
    Ok(ExitStatus::Success)
}

fn resume(ctx: &Context) -> CommandResult {
    let state = &ctx.paths.state;
    let Some(since) = pause::since(state) else {
        if ctx.output.is_json() {
            ctx.output.json(&json!({ "paused": null }))?;
        } else {
            ctx.output.line("Agents are not paused.");
        }
        return Ok(ExitStatus::Success);
    };
    let person = Person::at_terminal()?;
    // A script that a person starts must not do this without them noticing.
    let question = pause::text(&since) + " Let them work again? [y/N]";
    let is_agreed = is_yes(&person.ask(&question)?);
    if is_agreed {
        pause::resume(&person, state)?;
    }
    if ctx.output.is_json() {
        ctx.output.json(&json!({ "paused": pause::since(state) }))?;
    } else if is_agreed {
        ctx.output.success("Agents can work again.");
    } else {
        ctx.output.line("Agents stay paused.");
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
    let now = now_unix();
    let detail = |text: &str| {
        let width = stderr_width().min(MAX_DETAIL);
        for line in wrap(text, width).lines() {
            ctx.output.detail(line);
        }
    };
    for entry in &entries {
        let result = entry.exit_code.map_or_else(
            || entry.outcome.as_str().to_owned(),
            |code| format!("exit {code}"),
        );
        let command = if entry.command_line.is_empty() {
            &entry.command
        } else {
            &entry.command_line
        };
        let mut notes = Vec::new();
        if !entry.fake.is_empty() {
            notes.push(plural(entry.fake.len(), "fake key"));
        }
        if entry.hidden > 0 {
            notes.push(format!("{} hidden", entry.hidden));
        }
        notes.extend(entry.caller.clone());
        if entry.locked {
            notes.push("locked in".to_owned());
        }
        let notes = if notes.is_empty() {
            String::new()
        } else {
            format!("  ({})", notes.join(", "))
        };
        ctx.output.line(&format!(
            "{:<10}  {result:<11}  {:<12}  {}{notes}",
            ago(&entry.time, now),
            entry.env,
            printable(&shorten(command, MAX_LOGGED)),
        ));
        detail(&format!(
            "    {}, {} in {}, {}",
            exact(&entry.time),
            entry.via,
            entry.project,
            plural(entry.variables.len(), "variable"),
        ));
        if !entry.variables.is_empty() {
            detail(&format!("    {}", entry.variables.join(" ")));
        }
        for used in &entry.uses {
            detail(&format!(
                "    {} {} at {}{}",
                printable(&used.keys.join(", ")),
                used.action,
                printable(&used.host),
                used.reason
                    .as_ref()
                    .map_or_else(String::new, |reason| format!(" ({reason})"))
            ));
        }
    }
    Ok(ExitStatus::Success)
}
