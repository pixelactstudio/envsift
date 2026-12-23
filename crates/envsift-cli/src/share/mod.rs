//! Helpers shared by `send`, `open`, `key`, `team`, `run` and the secret broker: prompts,
//! identities, choosing variables, merging into `.env` files, `.gitignore` upkeep, revoke hints,
//! decrypting team environments and running child processes.

pub mod child;
pub mod files;
pub mod gitignore;
pub mod hints;
pub mod identities;
pub mod line;
pub mod merge;
pub mod prompt;
pub mod select;
pub mod signer;
pub mod team_env;
pub mod tools;

use std::path::Path;

use envsift_core::git;
use envsift_core::rules::rules;
use envsift_core::shape::KeyMode;

use crate::config::process_env;
use crate::error::CliError;
use crate::output::Output;

/// Environment variable with the user's GitHub username (for `send --from` and `team init`).
pub const GITHUB_USER_ENV: &str = "ENVSIFT_GITHUB_USER";

impl From<envsift_crypto::Error> for CliError {
    fn from(error: envsift_crypto::Error) -> Self {
        match error {
            envsift_crypto::Error::Io { context, source } => CliError::Io { context, source },
            envsift_crypto::Error::Team(message) if message.contains("no team files") => {
                CliError::Usage(message)
            }
            other => CliError::Failed {
                kind: other.kind(),
                message: other.to_string(),
            },
        }
    }
}

/// Prints a progress or info line to stderr, unless `--quiet`.
pub fn note(output: Output, text: &str) {
    output.note(text);
}

/// Prints a dimmed hint line to stderr, unless `--quiet`.
pub fn hint(output: Output, text: &str) {
    output.hint(text);
}

/// The user's GitHub username from `ENVSIFT_GITHUB_USER` or `git config --global github.user`. The
/// config of the repository does not count, because whoever made it could name somebody else.
pub fn github_user() -> Option<String> {
    if let Some(user) = process_env(GITHUB_USER_ENV).filter(|user| !user.trim().is_empty()) {
        return Some(user.trim().to_owned());
    }
    ["--global", "--system"].iter().find_map(|scope| {
        let output = git::command(Path::new("."))
            .args(["config", "--includes", scope, "--get", "github.user"])
            .output()
            .ok()?;
        let user = String::from_utf8(output.stdout).ok()?;
        let user = user.trim();
        (output.status.success() && !user.is_empty()).then(|| user.to_owned())
    })
}

/// The same, else the account that the GitHub CLI is signed in to.
pub fn github_login() -> Option<String> {
    github_user().or_else(tools::gh_user)
}

/// The names of keys that work on live data, for example at a payment provider.
pub fn live_keys<'a>(values: impl Iterator<Item = (&'a str, &'a str)>) -> Vec<&'a str> {
    values
        .filter(|(name, value)| {
            rules()
                .provider_rule(name, value)
                .is_some_and(|rule| rule.mode == Some(KeyMode::Live))
        })
        .map(|(name, _)| name)
        .collect()
}

/// Whether a value is the beginning of a private key or certificate without its end. A file that
/// has a key over several lines without quotes gives every program only the first one.
pub fn is_cut_key(value: &str) -> bool {
    value.trim_start().starts_with("----") && value.contains("BEGIN ") && !value.contains("END ")
}

/// `2026-12-29 10:00 UTC` for `2026-12-29T10:00:00Z`.
pub fn moment(iso: &str) -> String {
    let parts = iso.strip_suffix('Z').and_then(|iso| iso.split_once('T'));
    match parts.and_then(|(day, time)| Some((day, time.get(..5)?))) {
        Some((day, minute)) => format!("{day} {minute} UTC"),
        None => iso.to_owned(),
    }
}

/// A [`CliError::Failed`] with a kind and message.
pub fn failed(kind: &'static str, message: impl Into<String>) -> CliError {
    CliError::Failed {
        kind,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_the_first_line_of_a_key() {
        let [begin, end] = ["BEGIN", "END"].map(|word| format!("-----{word} PRIVATE KEY-----"));
        assert!(is_cut_key(&begin));
        assert!(is_cut_key(&format!("{begin}\nMIIE\n")));
        assert!(!is_cut_key(&format!("{begin}\nMIIE\n{end}")));
        assert!(!is_cut_key(&format!("{begin}\\nMIIE\\n{end}\\n")));
        for other in ["", "----", "BEGIN here", "a -----BEGIN KEY-----"] {
            assert!(!is_cut_key(other), "{other}");
        }
    }

    #[test]
    fn shows_a_moment_to_the_minute() {
        assert_eq!(moment("2026-12-29T10:00:59Z"), "2026-12-29 10:00 UTC");
        assert_eq!(moment("2026-12-29T10:00:59.123Z"), "2026-12-29 10:00 UTC");
        for other in ["", "yesterday", "2026-12-29", "TZ", "T1234\u{e9}Z"] {
            assert_eq!(moment(other), other);
        }
    }
}
