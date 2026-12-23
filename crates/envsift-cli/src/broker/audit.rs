//! Audit log of agent runs: `<state>/agent-log.jsonl`, one JSON object per line.
//!
//! Entries hold names only: the environment, the variable names, the command line with secrets
//! replaced, and the exit code. Never values. When the file gets large, it moves to
//! `agent-log.old.jsonl` and a new one starts.

use std::fs::{self, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};

use envsift_core::time::{iso_from_unix, now_unix};
use serde::{Deserialize, Serialize};

use super::display::shorten;
use crate::error::CliError;

/// File name of the audit log inside the state directory.
pub const FILE: &str = "agent-log.jsonl";
/// Where older entries go.
const OLD_FILE: &str = "agent-log.old.jsonl";
/// Size after which a new file starts.
const MAX_BYTES: u64 = 4 * 1024 * 1024;
/// Longest command line kept.
const MAX_COMMAND_LINE: usize = 500;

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

/// Why a command got the values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Approval {
    /// The policy allows it without asking.
    Policy,
    /// A grant was active.
    Grant,
    /// A person approved this run.
    Person,
    /// A person approved this run and everything else in the environment for some minutes.
    PersonForMinutes,
    /// The MCP client says that a person approved this run.
    Client,
    /// A CI job or server, where nobody is there to ask.
    Unattended,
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
    /// The ones among them that were fakes.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub fake: Vec<String>,
    /// The program (argv[0]).
    pub command: String,
    /// The whole command line, with secrets replaced.
    #[serde(default)]
    pub command_line: String,
    /// Who started it, for example `Claude Code`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub caller: Option<String>,
    /// Whether it came from inside a lock (`envsift agent run`).
    #[serde(default)]
    pub locked: bool,
    /// What happened.
    pub outcome: Outcome,
    /// Why it was allowed, when it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub approval: Option<Approval>,
    /// Exit code of the command, when it ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exit_code: Option<u8>,
    /// How many secrets were replaced in its output.
    #[serde(default)]
    pub hidden: usize,
    /// What became of its requests with keys.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub uses: Vec<KeyUse>,
}

/// Requests to one host that had the same outcome.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct KeyUse {
    /// Names of the keys. Empty when a request was refused before anybody looked for keys.
    pub keys: Vec<String>,
    /// The host, with the port unless it is 443.
    pub host: String,
    /// `swapped` (the real key went out), `kept-fake`, `hidden` (the answer had the real key in
    /// it) or `refused`.
    pub action: String,
    /// Why, for example `wrong-host`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    /// How many requests.
    pub requests: usize,
}

impl Entry {
    /// An entry stamped with the current time, without variables or exit code. `command_line` has
    /// its secrets replaced already (see [`super::display::command_line`]).
    pub fn new(via: &str, root: &Path, env: &str, program: &str, command_line: &str) -> Self {
        let project = fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        Self {
            time: iso_from_unix(now_unix()),
            via: via.to_owned(),
            project: project.to_string_lossy().into_owned(),
            env: env.to_owned(),
            variables: Vec::new(),
            fake: Vec::new(),
            command: program.to_owned(),
            command_line: shorten(command_line, MAX_COMMAND_LINE),
            caller: None,
            locked: false,
            outcome: Outcome::NotGranted,
            approval: None,
            exit_code: None,
            hidden: 0,
            uses: Vec::new(),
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
    if fs::metadata(&path).is_ok_and(|file| file.len() > MAX_BYTES) {
        fs::rename(&path, state.join(OLD_FILE)).map_err(|error| CliError::io(context(), error))?;
    }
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
            fake: vec!["API_TOKEN".into()],
            command: command.into(),
            command_line: format!("{command} --flag"),
            caller: Some("Codex".into()),
            locked: true,
            outcome,
            approval: exit_code.map(|_| Approval::Policy),
            exit_code,
            hidden: 2,
            uses: vec![KeyUse {
                keys: vec!["API_TOKEN".into()],
                host: "api.example.com".into(),
                action: "swapped".into(),
                reason: None,
                requests: 3,
            }],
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

    #[test]
    fn reads_entries_of_older_versions() {
        let state = tempfile::tempdir().unwrap();
        let line = r#"{"time":"2026-12-09T10:00:00Z","via":"exec","project":"/work/app","env":"development","variables":["A"],"command":"npm","outcome":"ran","exitCode":0}"#;
        fs::write(path(state.path()), format!("{line}\n")).unwrap();
        let entries = read(state.path()).unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!((entries[0].command.as_str(), entries[0].hidden), ("npm", 0));
    }

    #[test]
    fn starts_a_new_file_when_the_log_is_large() {
        let state = tempfile::tempdir().unwrap();
        let old = "x".repeat(usize::try_from(MAX_BYTES).unwrap() + 1);
        fs::write(path(state.path()), &old).unwrap();
        append(state.path(), &entry("npm", Outcome::Ran, Some(0))).unwrap();
        assert_eq!(read(state.path()).unwrap().len(), 1);
        assert_eq!(
            fs::read_to_string(state.path().join(OLD_FILE)).unwrap(),
            old
        );
    }
}
