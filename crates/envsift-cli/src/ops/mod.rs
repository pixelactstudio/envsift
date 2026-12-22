//! Protection for the machine and the repository: `envsift exposed`, `guard` and `panic`.
//!
//! Commands in `commands/` parse arguments and print; the logic lives here so it can be tested
//! without a terminal.

pub mod ai;
pub mod allow;
pub mod checklist;
pub mod detect;
pub mod exposed;
pub mod git;
pub mod history;
pub mod hooks;
pub mod ignored;
pub mod known;
pub mod redact;
pub mod sources;
pub mod sshkey;
pub mod staged;

use std::path::PathBuf;

use directories::BaseDirs;

use crate::config::process_env;

/// Environment variable that overrides the home directory `envsift exposed` scans.
pub const HOME_ENV: &str = "ENVSIFT_HOME";

/// The home directory: `explicit`, then `ENVSIFT_HOME`, then the platform's.
pub fn home_dir(explicit: Option<PathBuf>) -> Option<PathBuf> {
    if explicit.is_some() {
        return explicit;
    }
    if let Some(home) = process_env(HOME_ENV).filter(|home| !home.is_empty()) {
        return Some(PathBuf::from(home));
    }
    BaseDirs::new().map(|base| base.home_dir().to_path_buf())
}
