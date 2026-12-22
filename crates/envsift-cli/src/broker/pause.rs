//! A switch that keeps every agent from the values until a person turns it on again.
//!
//! It is a file in the state directory: agents are paused while it is there. Commands that run
//! already go on.

use std::fs;
use std::io::ErrorKind;
use std::path::Path;

use envsift_core::time::{iso_from_unix, now_unix};

use super::caller::{Caller, Person};
use super::display::{ago, printable};
use crate::error::CliError;
use crate::share::failed;
use crate::share::files::write_private;

/// File name inside the state directory.
const FILE: &str = "paused";

/// When a person paused the agents (RFC 3339, UTC). `None` when they may work.
pub fn since(state: &Path) -> Option<String> {
    match fs::read_to_string(state.join(FILE)) {
        Ok(since) => Some(printable(since.trim())),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        // A file that cannot be read is there.
        Err(_) => Some(String::new()),
    }
}

/// `A person paused all agents 3 min ago.` for what [`since`] returns.
pub fn text(since: &str) -> String {
    let text = format!("A person paused all agents {}", ago(since, now_unix()));
    text.trim_end().to_owned() + "."
}

/// Refuses everything from now on that is not started by a person or by a job without one. Only a
/// person can do this. Returns since when the agents are paused.
pub fn pause(_person: &Person, state: &Path) -> Result<String, CliError> {
    if let Some(since) = since(state) {
        return Ok(since);
    }
    let now = iso_from_unix(now_unix());
    write_private(&state.join(FILE), now.as_bytes())?;
    Ok(now)
}

/// Lets agents work again. Only a person can do this. Returns whether they were paused.
pub fn resume(_person: &Person, state: &Path) -> Result<bool, CliError> {
    let path = state.join(FILE);
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(CliError::io(format!("removing {}", path.display()), error)),
    }
}

/// An error when agents are paused and `caller` could be one.
pub fn check(caller: &Caller, state: &Path) -> Result<(), CliError> {
    if matches!(caller, Caller::Person | Caller::Unattended) || since(state).is_none() {
        return Ok(());
    }
    Err(failed("agent_paused", "a person has paused all agents")
        .why("no command gets values until they turn it on again")
        .next_step("ask them to run `envsift agent resume` in their own terminal"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn agents_wait_and_people_go_on() {
        let dir = tempfile::tempdir().unwrap();
        let state = dir.path().join("state");
        let person = Person::for_tests();
        let agent = Caller::Agent("Codex".into());
        assert_eq!(since(&state), None);
        assert!(check(&agent, &state).is_ok());

        let paused = pause(&person, &state).unwrap();
        assert_eq!(pause(&person, &state).unwrap(), paused);
        assert_eq!(since(&state), Some(paused));
        for caller in [agent.clone(), Caller::Unknown, Caller::Broker] {
            let error = check(&caller, &state).unwrap_err();
            assert_eq!(error.kind(), "agent_paused");
        }
        assert!(check(&Caller::Person, &state).is_ok());
        assert!(check(&Caller::Unattended, &state).is_ok());

        assert!(resume(&person, &state).unwrap());
        assert!(!resume(&person, &state).unwrap());
        assert!(check(&agent, &state).is_ok());
    }
}
