//! CLI errors and exit codes.

use std::io;

use serde_json::{Value, json};

/// Exit code for a successful run.
pub const EXIT_OK: u8 = 0;
/// Exit code when a check found problems (for example `envsift check`).
pub const EXIT_FINDINGS: u8 = 1;
/// Exit code for invalid usage.
pub const EXIT_USAGE: u8 = 2;
/// Exit code for runtime errors.
pub const EXIT_RUNTIME: u8 = 3;

/// How a command finished when it did not fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExitStatus {
    /// Everything is fine.
    Success,
    /// The command ran, but found problems the user should fix.
    Findings,
    /// Exit with this code, for example the exit code of a child process
    /// (`envsift run`, `envsift trace`).
    Code(u8),
}

impl ExitStatus {
    /// Process exit code for this status.
    pub fn code(self) -> u8 {
        match self {
            Self::Success => EXIT_OK,
            Self::Findings => EXIT_FINDINGS,
            Self::Code(code) => code,
        }
    }
}

/// An error that stops a command.
#[derive(Debug, thiserror::Error)]
pub enum CliError {
    /// The command exists in the command tree but has no implementation yet.
    #[error("`envsift {command}` is not implemented yet")]
    NotImplemented {
        /// Full command name, for example `team add`.
        command: &'static str,
    },
    /// The arguments are valid for clap but not for the command.
    #[error("{0}")]
    Usage(String),
    /// A file system or process error.
    #[error("{context}: {source}")]
    Io {
        /// What envsift was doing.
        context: String,
        /// The underlying error.
        #[source]
        source: io::Error,
    },
    /// JSON could not be written or read.
    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),
    /// A command failed for a reason that is not usage or I/O.
    #[error("{message}")]
    Failed {
        /// Stable error code for telemetry, never user data.
        kind: &'static str,
        /// Message for the user.
        message: String,
    },
    /// Another error with its cause and what to do about it. Built with [`CliError::why`] and
    /// [`CliError::next_step`].
    #[error("{error}")]
    Explained {
        /// What happened.
        error: Box<CliError>,
        /// Why it happened.
        why: Option<String>,
        /// What the user can do.
        next: Option<String>,
    },
}

impl CliError {
    /// Wraps an I/O error with a short description of what failed.
    pub fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// An error that is not usage or I/O. `kind` is a stable code for telemetry and `--json`,
    /// never user data.
    pub fn failed(kind: &'static str, message: impl Into<String>) -> Self {
        Self::Failed {
            kind,
            message: message.into(),
        }
    }

    /// Adds why it happened.
    #[must_use]
    pub fn why(self, reason: impl Into<String>) -> Self {
        let (error, _, next) = self.parts();
        Self::Explained {
            error,
            why: Some(reason.into()),
            next,
        }
    }

    /// Adds what the user can do, for example ``run `envsift key` first``.
    #[must_use]
    pub fn next_step(self, step: impl Into<String>) -> Self {
        let (error, why, _) = self.parts();
        Self::Explained {
            error,
            why,
            next: Some(step.into()),
        }
    }

    fn parts(self) -> (Box<Self>, Option<String>, Option<String>) {
        match self {
            Self::Explained { error, why, next } => (error, why, next),
            error => (Box::new(error), None, None),
        }
    }

    /// Why it happened and what to do, when known.
    pub fn advice(&self) -> (Option<&str>, Option<&str>) {
        match self {
            Self::Explained { why, next, .. } => (why.as_deref(), next.as_deref()),
            _ => (None, None),
        }
    }

    /// The error as `--json` prints it.
    pub fn to_json(&self) -> Value {
        let (why, next) = self.advice();
        json!({
            "error": {
                "kind": self.kind(),
                "message": self.to_string(),
                "why": why,
                "next": next,
                "exitCode": self.exit_code(),
            }
        })
    }

    /// Process exit code for this error.
    pub fn exit_code(&self) -> u8 {
        match self {
            Self::Explained { error, .. } => error.exit_code(),
            Self::Usage(_) => EXIT_USAGE,
            Self::NotImplemented { .. } | Self::Io { .. } | Self::Json(_) | Self::Failed { .. } => {
                EXIT_RUNTIME
            }
        }
    }

    /// Stable error code for telemetry. Never contains user data.
    pub fn kind(&self) -> &'static str {
        match self {
            Self::NotImplemented { .. } => "not_implemented",
            Self::Usage(_) => "usage",
            Self::Io { .. } => "io",
            Self::Json(_) => "json",
            Self::Failed { kind, .. } => kind,
            Self::Explained { error, .. } => error.kind(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_errors_to_exit_codes() {
        let stub = CliError::NotImplemented { command: "scan" };
        assert_eq!(stub.exit_code(), EXIT_RUNTIME);
        assert_eq!(stub.kind(), "not_implemented");
        assert_eq!(CliError::Usage("bad".into()).exit_code(), EXIT_USAGE);
        assert_eq!(ExitStatus::Findings.code(), EXIT_FINDINGS);
        assert_eq!(ExitStatus::Code(42).code(), 42);
        let failed = CliError::Failed {
            kind: "decrypt",
            message: "nope".into(),
        };
        assert_eq!(
            (failed.exit_code(), failed.kind()),
            (EXIT_RUNTIME, "decrypt")
        );
    }

    #[test]
    fn explains_errors_without_changing_them() {
        let error = CliError::Usage("no `.env` here".into())
            .next_step("run `envsift setup`")
            .why("the folder is empty");
        assert_eq!(error.to_string(), "no `.env` here");
        assert_eq!((error.exit_code(), error.kind()), (EXIT_USAGE, "usage"));
        let expected = json!({
            "error": {
                "kind": "usage",
                "message": "no `.env` here",
                "why": "the folder is empty",
                "next": "run `envsift setup`",
                "exitCode": 2,
            }
        });
        assert_eq!(error.to_json(), expected);
        let plain = CliError::failed("decrypt", "nope").to_json();
        assert_eq!(plain["error"]["next"], Value::Null);
    }
}
