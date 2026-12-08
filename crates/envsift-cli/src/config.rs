//! Config and state directories.
//!
//! Defaults follow each platform's conventions (via the `directories` crate). Set
//! `ENVSIFT_CONFIG_DIR` or `ENVSIFT_STATE_DIR` to override them, for example in tests.

use std::path::PathBuf;

use directories::BaseDirs;

use crate::error::CliError;

/// Environment variable that overrides the config directory.
pub const CONFIG_DIR_ENV: &str = "ENVSIFT_CONFIG_DIR";
/// Environment variable that overrides the state directory.
pub const STATE_DIR_ENV: &str = "ENVSIFT_STATE_DIR";

const APP_DIR: &str = "envsift";
const NO_HOME: &str = "could not find the home directory; set ENVSIFT_CONFIG_DIR";

/// Directories envsift reads and writes outside the project.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// Settings, for example `telemetry.json`.
    pub config: PathBuf,
    /// Logs and runtime state, for example the agent audit log.
    pub state: PathBuf,
}

impl Paths {
    /// Resolves the directories from overrides in `lookup`, then the platform defaults.
    pub fn resolve<F>(lookup: &F) -> Result<Self, CliError>
    where
        F: Fn(&str) -> Option<String>,
    {
        let override_dir = |name: &str| lookup(name).filter(|value| !value.is_empty());
        let config = override_dir(CONFIG_DIR_ENV).map(PathBuf::from);
        let state = override_dir(STATE_DIR_ENV).map(PathBuf::from);
        if let (Some(config), Some(state)) = (config.clone(), state.clone()) {
            return Ok(Self { config, state });
        }

        let Some(base) = BaseDirs::new() else {
            return Err(CliError::Usage(NO_HOME.into()));
        };
        let default_state = base.state_dir().unwrap_or_else(|| base.data_local_dir());
        Ok(Self {
            config: config.unwrap_or_else(|| base.config_dir().join(APP_DIR)),
            state: state.unwrap_or_else(|| default_state.join(APP_DIR)),
        })
    }
}

/// Reads a variable from the process environment.
pub fn process_env(name: &str) -> Option<String> {
    std::env::var(name).ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uses_overrides_when_both_are_set() {
        let lookup = |name: &str| match name {
            CONFIG_DIR_ENV => Some("/tmp/envsift-config".to_owned()),
            STATE_DIR_ENV => Some("/tmp/envsift-state".to_owned()),
            _ => None,
        };
        let paths = Paths::resolve(&lookup).unwrap();
        assert_eq!(paths.config, PathBuf::from("/tmp/envsift-config"));
        assert_eq!(paths.state, PathBuf::from("/tmp/envsift-state"));
    }
}
