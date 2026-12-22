//! Systems without a lock. Nothing here pretends to be one.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use zeroize::Zeroizing;

use super::Launch;
use crate::broker::GUIDE;
use crate::commands::{CommandResult, Context};
use crate::error::{CliError, ExitStatus};
use crate::share::failed;
use crate::share::files::{read_optional, write_private};

/// Refuses: this system has no lock yet.
pub fn run(_ctx: &Context, _command: &[String]) -> CommandResult {
    check().map(|()| ExitStatus::Success)
}

/// Says why there is no lock.
pub fn check() -> Result<(), CliError> {
    Err(failed(
        "lock_unavailable",
        "envsift cannot lock programs in on this system yet",
    )
    .next_step(format!(
        "run the agent in a Linux container or virtual machine; {GUIDE} says what protects your \
         values without the lock"
    )))
}

/// There are no helper processes without a lock.
pub fn helper(_arguments: &[OsString]) -> Option<ExitCode> {
    None
}

/// Whether this process runs in a lock.
pub fn is_inside() -> bool {
    false
}

/// The agent that this process works for from outside its lock.
pub fn works_for() -> Option<String> {
    None
}

/// Prepares a process that works for a locked agent.
pub fn start_work() -> Result<(), CliError> {
    Ok(())
}

/// The command in a lock, when this process works for a locked agent.
pub fn locked(
    _program: &str,
    _arguments: &[String],
    _folder: &Path,
) -> Result<Option<Launch>, CliError> {
    Ok(None)
}

/// Runs `envsift exec` outside, when this is inside a lock.
pub fn exec_outside(
    _ctx: &Context,
    _env: Option<&str>,
    _command: &[String],
) -> Option<CommandResult> {
    None
}

/// Runs `envsift mcp` outside, when this is inside a lock.
pub fn mcp_outside(_ctx: &Context) -> Option<CommandResult> {
    None
}

/// The command that runs in the lock with this process id.
pub fn command_in(_lock: u32) -> Option<u32> {
    None
}

/// Changes the text of an env file, or makes one.
pub fn change_env_file(
    path: &Path,
    change: impl FnOnce(&str) -> Result<Zeroizing<String>, CliError>,
) -> Result<(), CliError> {
    let text = read_optional(path)?.unwrap_or_default();
    write_private(path, change(&text)?.as_bytes())
}

/// Reads an env file whose values a locked agent wants to use.
pub fn read_env_file(_path: &Path) -> Result<Option<(PathBuf, Zeroizing<String>)>, CliError> {
    Ok(None)
}
