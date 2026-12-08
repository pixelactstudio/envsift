//! Audit log of agent runs: `<state>/agent-log.jsonl`, one JSON object per line.
//!
//! Entries hold names only: the environment, the variable names, the program (argv[0]) and the
//! exit code. Never values, never the rest of the command line.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use envsift_core::time::{iso_from_unix, now_unix};
use serde::{Deserialize, Serialize};

use crate::error::CliError;

/// File name of the audit log inside the state directory.
pub const FILE: &str = "agent-log.jsonl";

/// What happened.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Outcome {
    /// The command ran with the values.
    Ran,
    /// The policy denied the environment.
    Denied,
    /// The environment needed a grant or an approval that was not given.
    NotGranted,
}

impl Outcome {
    /// Kebab-case name, as in the log.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Ran => "ran",
            Self::Denied => "denied",
            Self::NotGranted => "not-granted",
        }
    }
}

/// One line of the audit log.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Entry {
    /// When it happened (RFC 3339, UTC).
    pub time: String,
    /// `exec` or `mcp`.
    pub via: String,
    /// Absolute path of the project.
    pub project: String,
    /// Environment name.
    pub env: String,
    /// Names of the variables given to the command.
    pub variables: Vec<String>,
    /// The program (argv[0]).
    pub command: String,
    /// What happened.
    pub outcome: Outcome,
    /// Exit code of the command, when it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u8>,
}

impl Entry {
    /// An entry stamped with the current time, without variables or exit code.
    pub fn new(via: &str, root: &Path, env: &str, command: &str, outcome: Outcome) -> Self {
        let project = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        Self {
            time: iso_from_unix(now_unix()),
            via: via.to_owned(),
            project: project.to_string_lossy().into_owned(),
            env: env.to_owned(),
            variables: Vec::new(),
            command: command.to_owned(),
            outcome,
            exit_code: None,
        }
    }
}

/// Path of the audit log.
pub fn path(state: &Path) -> PathBuf {
    state.join(FILE)
}

/// Appends one entry (one `write` of one line, so concurrent runs do not interleave).
pub fn append(state: &Path, entry: &Entry) -> Result<(), CliError> {
    let path = path(state);
    let context = || format!("writing {}", path.display());
    fs::create_dir_all(state).map_err(|error| CliError::io(context(), error))?;
    let mut line = serde_json::to_string(entry)?;
    line.push('\n');
    let mut options = OpenOptions::new();
    options.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let mut file = options
        .open(&path)
        .map_err(|error| CliError::io(context(), error))?;
    file.write_all(line.as_bytes())
        .map_err(|error| CliError::io(context(), error))
}

/// Reads every entry, oldest first. Lines that are not valid entries are skipped.
pub fn read(state: &Path) -> Result<Vec<Entry>, CliError> {
    let path = path(state);
    let text = match fs::read_to_string(&path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(error) => return Err(CliError::io(format!("reading {}", path.display()), error)),
    };
    Ok(text
        .lines()
        .filter_map(|line| serde_json::from_str(line).ok())
        .collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entry(command: &str, outcome: Outcome, exit_code: Option<u8>) -> Entry {
        Entry {
            time: "2026-12-09T10:00:00Z".into(),
            via: "exec".into(),
            project: "/work/app".into(),
            env: "development".into(),
            variables: vec!["API_TOKEN".into()],
            command: command.into(),
            outcome,
            exit_code,
        }
    }

    #[test]
    fn appends_and_reads_entries() {
        let state = tempfile::tempdir().unwrap();
        let dir = state.path().join("nested");
        assert_eq!(read(&dir).unwrap(), Vec::<Entry>::new());
        let first = entry("npm", Outcome::Ran, Some(0));
        let second = entry("cargo", Outcome::NotGranted, None);
        append(&dir, &first).unwrap();
        append(&dir, &second).unwrap();
        let mut text = fs::read_to_string(path(&dir)).unwrap();
        text.push_str("not json\n");
        fs::write(path(&dir), &text).unwrap();
        assert_eq!(read(&dir).unwrap(), [first, second]);
        assert!(text.contains("\"outcome\":\"not-granted\""), "{text}");
        assert!(text.contains("\"exitCode\":0"), "{text}");
    }
}
