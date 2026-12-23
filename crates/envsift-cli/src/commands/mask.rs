//! `envsift mask`: run a command and replace secret values in its output.
//!
//! Hidden: the secrets in every env file of the repository, in every team environment the user can
//! decrypt, and in envsift's own environment. Configuration stays readable. The command runs with
//! the environment it would get anyway; only its output changes.

use std::path::PathBuf;

use clap::Args;

use super::{CommandResult, Context};
use crate::broker::{lock, process, values};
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
    let (scrubber, not_read) = values::scrub_set(ctx, args.identity.as_deref(), None, None)?;
    for file in &not_read {
        ctx.output.warn(&format!(
            "{} was not read ({}), so its values are not hidden",
            file.file, file.reason
        ));
    }
    ctx.output.detail(&format!(
        "Hiding the values of {} variables",
        scrubber.names().len()
    ));
    let mut launch = lock::launch(program, rest, &ctx.root)?;
    let finished = process::run_streaming(&mut launch, program, &scrubber)?;
    Ok(ExitStatus::Code(finished.exit_code))
}
