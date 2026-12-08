//! `envsift run`: run a command with decrypted team values in its environment.
//!
//! Values exist only in the child's environment: nothing is written to disk. The child's exit
//! code becomes envsift's exit code.

use std::path::PathBuf;
use std::process::Command;

use clap::Args;
use envsift_crypto::team::Team;

use super::team::resolve_env;
use super::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};
use crate::share::{child, identities};

/// Arguments for `envsift run`.
#[derive(Debug, Clone, Args)]
pub struct RunArgs {
    /// Team environment to load.
    #[arg(long, value_name = "NAME")]
    pub env: Option<String>,

    /// SSH key or envsift identity used to decrypt.
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,

    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Runs `envsift run`.
pub fn run(ctx: &Context, args: &RunArgs) -> CommandResult {
    let Some((program, rest)) = args.command.split_first() else {
        return Err(CliError::Usage("give a command after --".into()));
    };
    let team = Team::load(&ctx.root)?;
    let env = resolve_env(&team, args.env.as_deref())?;
    let file = team.read_env(&env)?;
    let identities = identities::load(ctx, args.identity.as_deref())?;
    let key = file.unlock(&identities)?;
    let values = file.decrypt_all(&key)?;
    ctx.output.detail(&format!(
        "Running {program} with {} variables from {env}",
        values.len()
    ));

    let mut command = Command::new(program);
    command.args(rest).current_dir(&ctx.root);
    for (name, value) in &values {
        command.env(name, value.as_str());
    }
    let code = child::run(&mut command, program)?;
    Ok(ExitStatus::Code(code))
}
