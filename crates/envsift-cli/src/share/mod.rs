//! Helpers shared by `send`, `open`, `init`, `team`, `run` and the secret broker: prompts,
//! identities, merging into `.env` files, `.gitignore` upkeep, revoke hints, decrypting team
//! environments and running child processes.

pub mod child;
pub mod files;
pub mod gitignore;
pub mod hints;
pub mod identities;
pub mod merge;
pub mod prompt;
pub mod team_env;

use anstream::eprintln;
use owo_colors::OwoColorize;

use crate::config::process_env;
use crate::error::CliError;
use crate::output::Output;

/// Environment variable with the user's GitHub username (for `send --from` and `team init`).
pub const GITHUB_USER_ENV: &str = "ENVSIFT_GITHUB_USER";

impl From<envsift_crypto::Error> for CliError {
    fn from(error: envsift_crypto::Error) -> Self {
        match error {
            envsift_crypto::Error::Io { context, source } => CliError::Io { context, source },
            other => CliError::Failed {
                kind: other.kind(),
                message: other.to_string(),
            },
        }
    }
}

/// Prints a progress or info line to stderr, unless `--quiet`.
pub fn note(output: Output, text: &str) {
    if !output.is_quiet() {
        eprintln!("{text}");
    }
}

/// Prints a dimmed hint line to stderr, unless `--quiet`.
pub fn hint(output: Output, text: &str) {
    if !output.is_quiet() {
        eprintln!("{}", text.dimmed());
    }
}

/// The user's GitHub username from `ENVSIFT_GITHUB_USER` or `git config github.user`.
pub fn github_user() -> Option<String> {
    if let Some(user) = process_env(GITHUB_USER_ENV).filter(|user| !user.trim().is_empty()) {
        return Some(user.trim().to_owned());
    }
    let output = std::process::Command::new("git")
        .args(["config", "--get", "github.user"])
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let user = String::from_utf8(output.stdout).ok()?;
    let user = user.trim();
    (!user.is_empty()).then(|| user.to_owned())
}

/// A [`CliError::Failed`] with a kind and message.
pub fn failed(kind: &'static str, message: impl Into<String>) -> CliError {
    CliError::Failed {
        kind,
        message: message.into(),
    }
}
