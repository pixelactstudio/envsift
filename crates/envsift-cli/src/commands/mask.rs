//! `envsift mask`: run a command and replace secret values in its output.
//!
//! Hidden values: every value in the project's env files, every team environment the user can
//! decrypt, and the variables of envsift's own environment whose name or value looks secret.
//! The command runs with the environment it would get anyway; only its output changes.

use std::path::PathBuf;
use std::process::Command;

use clap::Args;

use super::{CommandResult, Context};
use crate::broker::{process, values};
use crate::error::{CliError, ExitStatus};

/// Arguments for `envsift mask`.
#[derive(Debug, Clone, Args)]
pub struct MaskArgs {
    /// SSH key or envsift identity used to decrypt team values.
    #[arg(short, long, value_name = "FILE")]
    pub identity: Option<PathBuf>,

    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Runs `envsift mask`.
pub fn run(ctx: &Context, args: &MaskArgs) -> CommandResult {
    let Some((program, rest)) = args.command.split_first() else {
        return Err(CliError::Usage("give a command after --".into()));
    };
    let pairs = values::mask_pairs(ctx, args.identity.as_deref())?;
    let scrubber = values::scrubber(
        pairs
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str())),
    )?;
    ctx.output.detail(&format!(
        "Hiding the values of {} variables",
        scrubber.names().len()
    ));
    let mut command = Command::new(program);
    command.args(rest).current_dir(&ctx.root);
    let code = process::run_streaming(&mut command, program, &scrubber)?;
    Ok(ExitStatus::Code(code))
}
