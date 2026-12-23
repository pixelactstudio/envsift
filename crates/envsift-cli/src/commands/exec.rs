//! `envsift exec` (also `envsift run`): run a command with values from the secret broker.
//!
//! The gate decides whether the command may have the values (see `docs/agents.md`). The child gets
//! them in its environment and nothing is written to disk. Its output goes through the scrubber,
//! and every run is written to the audit log (names only). Commands of agents get fake keys where
//! that works, and a proxy that puts the real ones into requests to their hosts.

use std::path::PathBuf;

use clap::Args;

use super::{CommandResult, Context};
use crate::broker::caller::Person;
use crate::broker::process::Finished;
use crate::broker::{gate, lock, process, values};
use crate::error::{CliError, ExitStatus};
use crate::share::child;
use crate::ui::Page;

/// Arguments for `envsift exec`.
#[derive(Debug, Clone, Args)]
pub struct ExecArgs {
    /// Environment to load (default: development).
    #[arg(long, value_name = "NAME")]
    pub env: Option<String>,

    /// SSH key or envsift identity used to decrypt team values.
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,

    /// Do not hide secrets in the output, and connect the command to your terminal. Only for
    /// people: agents cannot use it.
    #[arg(long)]
    pub raw: bool,

    /// Give the command fake keys. The real ones are only put into its requests to the hosts they
    /// belong to. Always on for agents.
    #[arg(long)]
    pub fake_keys: bool,

    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Runs `envsift exec`.
pub fn run(ctx: &Context, args: &ExecArgs) -> CommandResult {
    let Some((program, rest)) = args.command.split_first() else {
        return Err(CliError::Usage("give a command after --".into()));
    };
    if args.raw {
        Person::at_terminal()?;
    }
    if args.identity.is_some() && lock::is_inside() {
        return Err(CliError::Usage("`-i` does not work inside a lock".into())
            .why("the lock hides your keys from every program inside")
            .next_step("set `ENVSIFT_IDENTITY` before you start `envsift agent run`"));
    }
    let outside = lock::exec_outside(ctx, args.env.as_deref(), &args.command);
    if let Some(result) = outside {
        return result;
    }
    let env = values::env_name(&ctx.root, args.env.as_deref())?;
    let request = gate::Request {
        via: "exec",
        env: &env,
        argv: &args.command,
        identity: args.identity.as_deref(),
        fake_keys: args.fake_keys,
    };
    let mut release = gate::release(ctx, &request, None)?;
    if let Some(workspace) = &release.values.workspace {
        for file in &workspace.not_read_env_files {
            ctx.output.warn(&format!(
                "{} was not read ({}), so its values are not used",
                file.file, file.reason
            ));
        }
    }
    if release.values.variables.is_empty() {
        ctx.output
            .warn(&format!("no values found for the {env} environment"));
    }
    ctx.output.detail(&format!(
        "Running {program} with {} variables from {env} ({})",
        release.values.variables.len(),
        release.values.source.as_str()
    ));
    let mut notes = Page::new();
    for note in release.notes(ctx.output.is_verbose()) {
        notes.line(note);
    }
    ctx.output.aside(&notes);
    let mut launch = lock::launch(program, rest, &ctx.root)?;
    release.apply(ctx, &mut launch)?;
    let finished = if args.raw {
        Finished {
            exit_code: child::run(&mut launch.command, program)?,
            hidden: 0,
            looks_refused: false,
        }
    } else {
        process::run_streaming(&mut launch, program, &release.scrubber)?
    };
    for note in release.finish(ctx, &finished) {
        ctx.output.warn(&note);
    }
    Ok(ExitStatus::Code(finished.exit_code))
}
