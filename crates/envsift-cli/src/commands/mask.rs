//! `envsift mask`: run a command and replace secret values in its output.
//!
//! Hidden: the secrets in every env file of the repository and in envsift's own environment.
//! Configuration stays readable. The command runs with the environment it would get anyway;
//! only its output changes.

use clap::Args;

use super::{CommandResult, Context, team};
use crate::broker::{lock, process, values};
use crate::error::{CliError, ExitStatus};

/// Arguments for `envsift mask`.
#[derive(Debug, Clone, Args)]
pub struct MaskArgs {
    /// Command to run, after `--`.
    #[arg(last = true, required = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

/// Runs `envsift mask`.
pub fn run(ctx: &Context, args: &MaskArgs) -> CommandResult {
    let Some((program, rest)) = args.command.split_first() else {
        return Err(CliError::Usage("give a command after --".into()));
    };
    team::warn_about_old_files(ctx);
    let (scrubber, not_read) = values::scrub_set(ctx, None)?;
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
