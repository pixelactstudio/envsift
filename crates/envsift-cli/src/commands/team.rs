//! What is left of team mode, which is gone since 0.5.0: the way out for its old files.

use std::fs::{self, File};
use std::io::Read;
use std::path::Path;

use clap::Args;

use super::{CommandResult, Context};
use crate::broker::policy::DIR;
use crate::error::CliError;

const WAY_OUT: &str = "`npx @envsift/cli@0.4.1 team pull` writes the values into `.env`. Then \
                       `team.toml`, `keys.lock` and the env files in `.envsift/` can go";

/// The first bytes of every env file that team mode wrote.
const HEADER: &[u8; 12] = b"# envsift:v1";

/// Arguments for `envsift team`.
#[derive(Debug, Args)]
pub struct TeamArgs {
    /// Anything, so that every old command gets the same answer.
    #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
    pub args: Vec<String>,
}

/// Runs `envsift team`.
pub fn run() -> CommandResult {
    Err(CliError::Usage("team mode is gone since 0.5.0".into())
        .why(WAY_OUT)
        .next_step("use `envsift send` to give values to somebody"))
}

/// Says that the values of team mode are not used any more, when its files are still there. For
/// the commands that took values from them.
pub fn warn_about_old_files(ctx: &Context) {
    let files = fs::read_dir(ctx.root.join(DIR));
    let mut files = files.into_iter().flatten().flatten();
    if files.any(|file| is_team_file(&file.path())) {
        ctx.output.warn(&format!(
            "The team files in `.envsift/` are not used: team mode is gone since 0.5.0. {WAY_OUT}."
        ));
    }
}

fn is_team_file(path: &Path) -> bool {
    let mut start = [0; HEADER.len()];
    path.extension().is_some_and(|extension| extension == "env")
        && File::open(path).is_ok_and(|mut file| file.read_exact(&mut start).is_ok())
        && start == *HEADER
}
