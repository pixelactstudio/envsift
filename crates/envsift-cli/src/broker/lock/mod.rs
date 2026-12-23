//! The lock around an AI agent: `envsift agent run -- <command>`.
//!
//! The operating system keeps the command, and everything it starts, away from env files and from
//! envsift's own files. The checks in [`super::caller`] and the rules of an agent only stop
//! programs that do not try hard; this also holds for the ones that do.
//!
//! - bubblewrap makes the lock ([`bubblewrap`]). It needs no rights and no setup of its own, and
//!   it covers detached processes. Landlock, the other choice, can only allow folders: it cannot
//!   leave out a file or a new file in one.
//! - `envsift agent run` stays outside as the [`broker`]. It covers the env files, also the ones
//!   that appear or get replaced while the lock runs ([`namespace`]). This works from outside
//!   only: some systems (Ubuntu) take every right from what bubblewrap starts.
//! - Inside, `envsift exec` and `envsift mcp` ask the broker over a socket to run outside
//!   ([`inside`], [`protocol`]). The commands that those start get a lock of their own, because
//!   the agent chose them. So values never enter the agent's lock.
//!
//! `docs/agents.md` says what the lock does not cover.

#[cfg(target_os = "linux")]
mod broker;
#[cfg(target_os = "linux")]
mod bubblewrap;
#[cfg(target_os = "linux")]
mod copy;
#[cfg(target_os = "linux")]
mod find;
#[cfg(target_os = "linux")]
mod folder;
#[cfg(target_os = "linux")]
mod hidden;
#[cfg(target_os = "linux")]
mod inside;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod namespace;
#[cfg(target_os = "linux")]
mod owner;
#[cfg(target_os = "linux")]
mod protocol;
#[cfg(target_os = "linux")]
mod terminal;
#[cfg(not(target_os = "linux"))]
mod unavailable;

use std::collections::BTreeMap;
use std::env;
use std::ffi::{OsStr, OsString};
use std::path::Path;
use std::process::Command;

#[cfg(target_os = "linux")]
pub use bubblewrap::check;
#[cfg(target_os = "linux")]
use linux::{HELPER, LOCK_ENV, Spec, own_program};
#[cfg(target_os = "linux")]
pub use linux::{
    change_env_file, command_in, exec_outside, helper, is_inside, locked, mcp_outside,
    read_env_file, run, start_work, works_for,
};
#[cfg(not(target_os = "linux"))]
pub use unavailable::{
    change_env_file, check, command_in, exec_outside, helper, is_inside, locked, mcp_outside,
    read_env_file, run, start_work, works_for,
};

use crate::config::process_env;
use crate::error::CliError;
use crate::share::child;

/// Prefix of the variables that are for the command in a lock, and not for the programs that set
/// the lock up.
const INSIDE_VARIABLE: &str = "ENVSIFT_INSIDE_";

/// A command that is ready to start, in a lock or without one.
#[derive(Debug)]
pub struct Launch {
    /// What to spawn.
    pub command: Command,
    /// Whether `command` is the lock, with the command inside it.
    pub is_locked: bool,
}

impl Launch {
    /// Sets a variable for the command.
    pub fn env(&mut self, name: impl AsRef<OsStr>, value: impl AsRef<OsStr>) {
        if self.is_locked {
            let mut inside = OsString::from(INSIDE_VARIABLE);
            inside.push(name);
            self.command.env(inside, value);
        } else {
            self.command.env(name, value);
        }
    }

    /// Every variable the command would get, by the name it knows. Leaves out what is not text.
    pub fn variables(&self) -> BTreeMap<String, String> {
        let inherited = (!self.is_locked).then(env::vars_os).into_iter().flatten();
        let set = self.command.get_envs();
        let set = set.filter_map(|(name, value)| Some((name.to_owned(), value?.to_owned())));
        inherited
            .chain(set)
            .filter_map(|(name, value)| {
                let name = name.into_string().ok()?;
                let name = if self.is_locked {
                    name.strip_prefix(INSIDE_VARIABLE)?.to_owned()
                } else {
                    name
                };
                Some((name, value.into_string().ok()?))
            })
            .collect()
    }
}

/// A command without a lock.
impl From<Command> for Launch {
    fn from(command: Command) -> Self {
        Self {
            command,
            is_locked: false,
        }
    }
}

/// Prepares a command for an agent or a person. When a locked agent asked for it, it gets a lock
/// of its own.
pub fn launch(program: &str, arguments: &[String], folder: &Path) -> Result<Launch, CliError> {
    if let Some(launch) = locked(program, arguments, folder)? {
        return Ok(launch);
    }
    let mut command = Command::new(child::program(program, folder));
    command.args(arguments).current_dir(folder);
    Ok(command.into())
}

/// Looks up variables of the shell that a command is for, such as one that an env file refers to.
/// For a locked agent that is what it has set itself. This process has the variables of the
/// person too, and the agent must not get at those.
pub fn shell() -> impl Fn(&str) -> Option<String> {
    let is_locked = works_for().is_some();
    move |name| process_env(&name_in_shell(name, is_locked))
}

fn name_in_shell(name: &str, is_locked: bool) -> String {
    let prefix = if is_locked { INSIDE_VARIABLE } else { "" };
    format!("{prefix}{name}")
}

/// The name of a variable of this process, as the command knows it.
pub fn name_inside(name: &str) -> &str {
    name.strip_prefix(INSIDE_VARIABLE).unwrap_or(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_locked_agent_can_only_refer_to_its_own_variables() {
        assert_eq!(name_in_shell("API_TOKEN", false), "API_TOKEN");
        for name in ["API_TOKEN", "ENVSIFT_INSIDE_API_TOKEN"] {
            let looked_up = name_in_shell(name, true);
            assert_eq!(looked_up, format!("ENVSIFT_INSIDE_{name}"));
            assert_eq!(name_inside(&looked_up), name);
        }
    }
}
