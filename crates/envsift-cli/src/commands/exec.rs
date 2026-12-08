//! `envsift exec`: run a command with values from the secret broker.
//!
//! The policy in `.envsift/agent.toml` decides whether the environment may be used (see
//! `envsift agent grant`). The child gets the values in its environment, its output goes
//! through the scrubber, and every run is written to the audit log (names only).

use std::path::PathBuf;
use std::process::Command;

use clap::Args;
use envsift_core::time::now_unix;

use super::{CommandResult, Context};
use crate::broker::audit::{Entry, Outcome};
use crate::broker::grants::Grants;
use crate::broker::policy::{Policy, Refusal, authorize};
use crate::broker::{log_run, process, values};
use crate::error::{CliError, ExitStatus};

/// Arguments for `envsift exec`.
#[derive(Debug, Clone, Args)]
pub struct ExecArgs {
    /// Environment to load (default: development).
    #[arg(long, value_name = "NAME")]
    pub env: Option<String>,

    /// SSH key or envsift identity used to decrypt team values.
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,

    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Runs `envsift exec`.
pub fn run(ctx: &Context, args: &ExecArgs) -> CommandResult {
    let Some((program, rest)) = args.command.split_first() else {
        return Err(CliError::Usage("give a command after --".into()));
    };
    let env = values::env_name(args.env.as_deref())?;
    let policy = Policy::load(&ctx.root)?;
    let grants = Grants::for_project(&ctx.paths.state, &ctx.root);
    if let Err(refusal) = authorize(&policy, &grants, &env, now_unix()) {
        let outcome = match refusal {
            Refusal::Denied => Outcome::Denied,
            Refusal::NeedsGrant => Outcome::NotGranted,
        };
        log_run(ctx, &Entry::new("exec", &ctx.root, &env, program, outcome));
        return Err(refusal.into_error(&env));
    }

    let loaded = values::load(ctx, &env, args.identity.as_deref())?;
    if loaded.variables.is_empty() {
        ctx.output
            .warn(&format!("no values found for the {env} environment"));
    }
    ctx.output.detail(&format!(
        "Running {program} with {} variables from {env} ({})",
        loaded.variables.len(),
        loaded.source.as_str()
    ));
    let scrubber = loaded.scrubber()?;
    let mut command = Command::new(program);
    command.args(rest).current_dir(&ctx.root);
    for variable in &loaded.variables {
        command.env(&variable.name, variable.value.as_str());
    }
    let code = process::run_streaming(&mut command, program, &scrubber)?;

    let mut entry = Entry::new("exec", &ctx.root, &env, program, Outcome::Ran);
    entry.variables = loaded.names();
    entry.exit_code = Some(code);
    log_run(ctx, &entry);
    Ok(ExitStatus::Code(code))
}
