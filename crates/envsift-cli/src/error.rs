//! CLI errors and exit codes.

use std::io;

use envsift_core::writer::Unwritable;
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
        /// Full command name, for example `key publish`.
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
        /// What the user should know besides.
        advice: Advice,
    },
}

/// What goes with the message of an error.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Advice {
    /// Why it happened.
    pub why: Option<String>,
    /// What the user can do.
    pub next: Option<String>,
    /// How the command is written, for usage errors.
    pub usage: Option<String>,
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
        self.advise(|advice| advice.why = Some(reason.into()))
    }

    /// Adds what the user can do, for example ``run `envsift key` first``.
    #[must_use]
    pub fn next_step(self, step: impl Into<String>) -> Self {
        self.advise(|advice| advice.next = Some(step.into()))
    }

    /// Adds how the command is written.
    #[must_use]
    pub fn usage(self, usage: impl Into<String>) -> Self {
        self.advise(|advice| advice.usage = Some(usage.into()))
    }

    fn advise(self, change: impl FnOnce(&mut Advice)) -> Self {
        let (error, mut advice) = match self {
            Self::Explained { error, advice } => (error, advice),
            error => (Box::new(error), Advice::default()),
        };
        change(&mut advice);
        Self::Explained { error, advice }
    }

    /// What happened, without the cause: `could not read .env`.
    pub fn message(&self) -> String {
        match self {
            Self::Explained { error, .. } => error.message(),
            Self::Io { context, .. } => could_not(context),
            _ => self.to_string(),
        }
    }

    /// Why it happened and what to do, as far as it is known.
    pub fn advice(&self) -> Advice {
        match self {
            Self::Explained { error, advice } => Advice {
                why: advice.why.clone().or_else(|| error.advice().why),
                ..advice.clone()
            },
            Self::Io { source, .. } => {
                let reason = source.to_string();
                // The number says nothing to a person: `Permission denied (os error 13)`.
                let reason = reason.split(" (os error ").next().unwrap_or(&reason);
                Advice {
                    why: Some(reason.to_owned()),
                    ..Advice::default()
                }
            }
            _ => Advice::default(),
        }
    }

    /// The error as `--json` prints it.
    pub fn to_json(&self) -> Value {
        let Advice { why, next, usage } = self.advice();
        json!({
            "error": {
                "kind": self.kind(),
                "message": self.message(),
                "why": why,
                "next": next,
                "usage": usage,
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

impl From<Unwritable> for CliError {
    fn from(error: Unwritable) -> Self {
        Self::failed("unwritable_value", error.to_string())
    }
}

/// Contexts read `could not read x` or `reading x`. People see one form.
fn could_not(context: &str) -> String {
    let verbs = [
        ("reading ", "read "),
        ("writing ", "write "),
        ("creating ", "create "),
        ("starting ", "start "),
        ("stopping ", "stop "),
        ("waiting for ", "wait for "),
        ("watching for ", "watch for "),
    ];
    verbs
        .iter()
        .find_map(|(doing, verb)| Some((verb, context.strip_prefix(doing)?)))
        .map_or_else(
            || context.to_owned(),
            |(verb, what)| format!("could not {verb}{what}"),
        )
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
                "usage": null,
                "exitCode": 2,
            }
        });
        assert_eq!(error.to_json(), expected);
        let plain = CliError::failed("decrypt", "nope").to_json();
        assert_eq!(plain["error"]["next"], Value::Null);
    }

    #[test]
    fn splits_io_errors_into_what_and_why() {
        let denied = || io::Error::from_raw_os_error(13);
        let error = CliError::io("reading .env", denied());
        assert_eq!(error.message(), "could not read .env");
        let why = error.advice().why.unwrap();
        assert!(!why.contains("os error"), "{why}");
        let error = CliError::io("could not save it", denied()).next_step("try again");
        assert_eq!(error.message(), "could not save it");
        assert_eq!(error.advice().why, Some(why));
        assert_eq!(error.advice().next.as_deref(), Some("try again"));
    }
}
