//! CLI errors and exit codes.

use std::io;

use envsift_core::writer::Unwritable;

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
}

impl CliError {
    /// Wraps an I/O error with a short description of what failed.
    pub fn io(context: impl Into<String>, source: io::Error) -> Self {
        Self::Io {
            context: context.into(),
            source,
        }
    }

    /// Process exit code for this error.
    pub fn exit_code(&self) -> u8 {
        match self {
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
        }
    }
}

impl From<Unwritable> for CliError {
    fn from(error: Unwritable) -> Self {
        Self::Failed {
            kind: "unwritable_value",
            message: error.to_string(),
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
}
